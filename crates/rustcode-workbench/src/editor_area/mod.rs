//! Editor group and tab model mirroring VS Code's editor grid, and GPUI EditorAreaView component.

pub mod session_plan;
pub mod tabs_ext;

pub use tabs_ext::{
    build_compare_with_clipboard_spec, build_compare_with_saved_spec, ClosedEditorState,
    CompareDiffSpec, PinnedTabSizing, SplitInGroupPane, TabSizingMode,
};

use parking_lot::RwLock;
use rustcode_editor::{
    DiffEditorView, EditorView, GrammarRegistry, LanguageConfigurationRegistry, Position, Range,
    RangeEdit, Selection, SnippetRegistry, TextDocument, WordWrapMode,
};
use rustcode_ext_host::manifest::CustomEditorContribution;
use rustcode_ext_host::webview::{ExtHostWebviewManager, WebviewOptions};
use rustcode_platform::fs::{FileMetadata, FileSystemError, FileSystemService};
use rustcode_platform::render::{
    FileIcons, FILE_ICON_ADVANCE,
    measure_label_width, push_label_glyph_runs, truncate_label_to_width, CursorShape, Edges,
    EventResult, FontMetrics, GlyphRun, InputEvent, MouseButton, Point, Quad, Rect, Scene,
    View, WorkbenchThemeStyles,
};
use rustcode_platform::theme::{ColorTheme, ThemeService};
use rustcode_protocols::lsp::{DocumentChange, WorkspaceEdit};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use crate::breadcrumbs::{BreadcrumbItem, BreadcrumbKind, BreadcrumbsAction, BreadcrumbsBar};
use crate::extensions_view::{ExtensionDetailAction, ExtensionDetailView};
use crate::markdown_preview::{
    is_markdown_preview_uri, MarkdownPreviewAction, MarkdownPreviewView,
};
use crate::merge_editor::{MergeEditorAction, MergeEditorView};
use crate::notebook::NotebookEditorView;
use crate::refactor_preview::{FileUndoSnapshot, WorkspaceEditUndoEntry};
use crate::settings_ui::SettingsUiView;
use crate::trust_ui::{TrustManagerAction, TrustManagerView};
use crate::keybindings_ui::{
    KeybindingRow, KeybindingsUiAction, KeybindingsView, KEYBINDINGS_URI,
};
use crate::welcome::{WelcomeAction, WelcomeView, WELCOME_URI};
use crate::webview::WebviewEditorView;
use crate::workspace::Workspace;
use rustcode_platform::configuration::ConfigurationService;
use rustcode_platform::trust::WorkspaceTrustService;


/// Display format for editor tab descriptions (`workbench.editor.labelFormat`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EditorLabelFormat {
    /// Show a minimal disambiguating shortened folder path only when two or more tabs in the
    /// same editor group share the same file name (VS Code `"default"`).
    #[default]
    Default,
    /// Always show the immediate parent folder name (VS Code `"short"`).
    Short,
    /// Always show the workspace-relative parent directory path, falling back to the full parent
    /// path outside the workspace (VS Code `"medium"`).
    Medium,
    /// Always show the full parent directory path (VS Code `"long"`).
    Long,
}

impl EditorLabelFormat {
    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "short" => Self::Short,
            "medium" => Self::Medium,
            "long" => Self::Long,
            _ => Self::Default,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditorTab {
    pub id: String,
    pub uri: String,
    pub title: String,
    pub is_dirty: bool,
    pub is_preview: bool,
    #[serde(default)]
    pub is_pinned: bool,
}

impl EditorTab {
    pub fn new(uri: &str, title: &str, is_preview: bool) -> Self {
        Self {
            id: uri.to_string(),
            uri: uri.to_string(),
            title: title.to_string(),
            is_dirty: false,
            is_preview,
            is_pinned: false,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct EditorGroup {
    pub id: usize,
    pub tabs: Vec<EditorTab>,
    pub active_tab_index: Option<usize>,
    pub is_locked: bool,
    pub selected_tabs: HashSet<usize>,
    pub selection_anchor: Option<usize>,
    /// Tab URIs ordered most-recently-used first (index `0` is most recent).
    mru_uris: Vec<String>,
}

impl EditorGroup {
    pub fn new() -> Self {
        Self::with_id(0)
    }

    pub fn with_id(id: usize) -> Self {
        Self {
            id,
            tabs: Vec::new(),
            active_tab_index: None,
            is_locked: false,
            selected_tabs: HashSet::new(),
            selection_anchor: None,
            mru_uris: Vec::new(),
        }
    }

    /// Record the current `active_tab_index` at the front of this group's MRU history and
    /// prune any URIs that are no longer open in this group.
    pub fn record_active_mru(&mut self) {
        let open: HashSet<&str> = self.tabs.iter().map(|t| t.uri.as_str()).collect();
        self.mru_uris.retain(|u| open.contains(u.as_str()));
        if let Some(uri) = self.active_tab().map(|t| t.uri.clone()) {
            self.mru_uris.retain(|u| u != &uri);
            self.mru_uris.insert(0, uri);
        }
    }

    /// Tab indices ordered most-recently-used first, placing the active tab at index `0` and
    /// appending any tabs not yet recorded in MRU history in tab-strip order.
    pub fn mru_tab_indices(&self) -> Vec<usize> {
        let mut out = Vec::with_capacity(self.tabs.len());
        if let Some(active) = self.active_tab_index {
            if active < self.tabs.len() {
                out.push(active);
            }
        }
        for uri in &self.mru_uris {
            if let Some(idx) = self.tabs.iter().position(|t| &t.uri == uri) {
                if !out.contains(&idx) {
                    out.push(idx);
                }
            }
        }
        for idx in 0..self.tabs.len() {
            if !out.contains(&idx) {
                out.push(idx);
            }
        }
        out
    }

    fn rename_mru_uri(&mut self, old_uri: &str, new_uri: &str) {
        for uri in &mut self.mru_uris {
            if uri == old_uri {
                *uri = new_uri.to_string();
            }
        }
    }

    /// Number of pinned tabs grouped on the left of this editor group's tab strip.
    pub fn pinned_count(&self) -> usize {
        self.tabs.iter().take_while(|t| t.is_pinned).count()
    }

    /// Pin a tab, promoting it out of preview and moving it to the right edge of the pinned zone.
    pub fn pin_tab(&mut self, index: usize) -> Option<usize> {
        if index >= self.tabs.len() {
            return None;
        }
        if self.tabs[index].is_pinned {
            return Some(index);
        }
        let target = self.pinned_count();
        let mut tab = self.tabs.remove(index);
        tab.is_pinned = true;
        tab.is_preview = false;
        let insert_idx = target.min(self.tabs.len());
        self.tabs.insert(insert_idx, tab);
        if let Some(active) = self.active_tab_index {
            self.active_tab_index = Some(if active == index {
                insert_idx
            } else if insert_idx <= active && active < index {
                active + 1
            } else {
                active
            });
        }
        self.clear_multi_selection();
        Some(insert_idx)
    }

    /// Unpin a tab, moving it to the start of the unpinned zone.
    pub fn unpin_tab(&mut self, index: usize) -> Option<usize> {
        if index >= self.tabs.len() {
            return None;
        }
        if !self.tabs[index].is_pinned {
            return Some(index);
        }
        let mut tab = self.tabs.remove(index);
        tab.is_pinned = false;
        let insert_idx = self.pinned_count().min(self.tabs.len());
        self.tabs.insert(insert_idx, tab);
        if let Some(active) = self.active_tab_index {
            self.active_tab_index = Some(if active == index {
                insert_idx
            } else if index < active && active <= insert_idx {
                active - 1
            } else {
                active
            });
        }
        self.clear_multi_selection();
        Some(insert_idx)
    }

    pub fn toggle_pin_tab(&mut self, index: usize) -> Option<usize> {
        let pinned = self.tabs.get(index)?.is_pinned;
        if pinned {
            self.unpin_tab(index)
        } else {
            self.pin_tab(index)
        }
    }

    /// Promote a preview tab to a permanent tab (e.g. on double-click or edit).
    pub fn promote_preview_tab(&mut self, index: usize) -> bool {
        if let Some(tab) = self.tabs.get_mut(index) {
            if tab.is_preview {
                tab.is_preview = false;
                return true;
            }
        }
        false
    }

    pub fn select_single_tab(&mut self, index: usize) {
        self.selected_tabs.clear();
        if index < self.tabs.len() {
            self.active_tab_index = Some(index);
            self.selected_tabs.insert(index);
            self.selection_anchor = Some(index);
            self.record_active_mru();
        }
    }

    /// Toggle inclusion of `index` in multi-tab selection (`Ctrl+Click` / `Cmd+Click`).
    pub fn toggle_tab_selection(&mut self, index: usize) {
        if index >= self.tabs.len() {
            return;
        }
        if self.selected_tabs.is_empty() {
            if let Some(active) = self.active_tab_index {
                self.selected_tabs.insert(active);
            }
        }
        if !self.selected_tabs.remove(&index) {
            self.selected_tabs.insert(index);
            self.active_tab_index = Some(index);
            self.selection_anchor = Some(index);
        } else if self.selected_tabs.is_empty() {
            self.selected_tabs.insert(index);
            self.active_tab_index = Some(index);
        } else if self.active_tab_index == Some(index) {
            self.active_tab_index = self.selected_tabs.iter().copied().min();
        }
        self.record_active_mru();
    }

    /// Select an inclusive range of tabs from `selection_anchor` (or `active_tab_index`) to `to_index` (`Shift+Click`).
    pub fn select_tab_range(&mut self, to_index: usize) {
        if to_index >= self.tabs.len() {
            return;
        }
        let anchor = self
            .selection_anchor
            .or(self.active_tab_index)
            .unwrap_or(to_index)
            .min(self.tabs.len().saturating_sub(1));
        self.selection_anchor = Some(anchor);
        self.selected_tabs.clear();
        let (lo, hi) = if anchor <= to_index {
            (anchor, to_index)
        } else {
            (to_index, anchor)
        };
        for i in lo..=hi {
            self.selected_tabs.insert(i);
        }
        self.active_tab_index = Some(to_index);
        self.record_active_mru();
    }

    pub fn is_tab_selected(&self, index: usize) -> bool {
        self.selected_tabs.contains(&index) || self.active_tab_index == Some(index)
    }

    pub fn selected_tab_indices(&self) -> Vec<usize> {
        let mut indices: Vec<usize> = if self.selected_tabs.is_empty() {
            self.active_tab_index.into_iter().collect()
        } else {
            self.selected_tabs
                .iter()
                .copied()
                .filter(|&i| i < self.tabs.len())
                .collect()
        };
        indices.sort_unstable();
        indices.dedup();
        indices
    }

    pub fn clear_multi_selection(&mut self) {
        self.selected_tabs.clear();
        if let Some(active) = self.active_tab_index {
            if active < self.tabs.len() {
                self.selected_tabs.insert(active);
                self.selection_anchor = Some(active);
            } else {
                self.selection_anchor = None;
            }
        } else {
            self.selection_anchor = None;
        }
    }

    /// Open or activate a tab. Replaces current preview tab if not dirty and not pinned.
    pub fn open_tab(&mut self, uri: &str, title: &str, is_preview: bool) -> usize {
        // Check if already open
        if let Some(idx) = self.tabs.iter().position(|t| t.uri == uri) {
            self.active_tab_index = Some(idx);
            if !is_preview && self.tabs[idx].is_preview {
                self.tabs[idx].is_preview = false;
            }
            self.clear_multi_selection();
            self.record_active_mru();
            return idx;
        }

        // If current active tab is preview and not dirty and not pinned, replace it
        if let Some(idx) = self.active_tab_index {
            if let Some(tab) = self.tabs.get_mut(idx) {
                if tab.is_preview && !tab.is_dirty && !tab.is_pinned {
                    *tab = EditorTab::new(uri, title, is_preview);
                    self.clear_multi_selection();
                    self.record_active_mru();
                    return idx;
                }
            }
        }

        let new_tab = EditorTab::new(uri, title, is_preview);
        self.tabs.push(new_tab);
        let new_idx = self.tabs.len() - 1;
        self.active_tab_index = Some(new_idx);
        self.clear_multi_selection();
        self.record_active_mru();
        new_idx
    }

    /// Close tab by index. Returns false if index was out of bounds.
    pub fn close_tab(&mut self, index: usize) -> bool {
        if index >= self.tabs.len() {
            return false;
        }

        self.tabs.remove(index);

        if self.tabs.is_empty() {
            self.active_tab_index = None;
            self.selected_tabs.clear();
            self.selection_anchor = None;
            self.mru_uris.clear();
        } else {
            if let Some(active) = self.active_tab_index {
                if active >= self.tabs.len() {
                    self.active_tab_index = Some(self.tabs.len() - 1);
                } else if active > index {
                    self.active_tab_index = Some(active - 1);
                }
            }
            let updated: HashSet<usize> = self
                .selected_tabs
                .drain()
                .filter_map(|i| {
                    if i == index {
                        None
                    } else if i > index {
                        Some(i - 1)
                    } else {
                        Some(i)
                    }
                })
                .filter(|&i| i < self.tabs.len())
                .collect();
            self.selected_tabs = updated;
            self.selection_anchor = self.selection_anchor.and_then(|a| {
                if a == index {
                    self.active_tab_index
                } else if a > index {
                    Some(a - 1)
                } else {
                    Some(a)
                }
            });
            self.record_active_mru();
        }
        true
    }

    pub fn set_dirty(&mut self, index: usize, dirty: bool) {
        if let Some(tab) = self.tabs.get_mut(index) {
            tab.is_dirty = dirty;
            if dirty {
                tab.is_preview = false;
            }
        }
    }

    pub fn active_tab(&self) -> Option<&EditorTab> {
        self.active_tab_index.and_then(|idx| self.tabs.get(idx))
    }
}

/// URI of the Settings editor tab.
pub const SETTINGS_EDITOR_URI: &str = "rustcode://settings";

/// Width of the invisible drag area over the line between split editor groups.
pub const SASH_THICKNESS: f32 = 4.0;
/// Width of the `editorGroup.border` line that separates split editor groups.
pub const GROUP_BORDER_WIDTH: f32 = 1.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SplitDirection {
    Horizontal,
    Vertical,
}

/// Spatial navigation or split placement direction relative to an editor group.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum GroupDirection {
    Left,
    Right,
    Up,
    Down,
}

/// Target group for moving an editor across groups (`Ctrl+Alt+Left/Right`, `Shift+Alt+1/9`, etc.).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MoveEditorTarget {
    Left,
    Right,
    Up,
    Down,
    Previous,
    Next,
    First,
    Last,
}

/// A `(group_id, uri)` pair identifying an open editor tab for batch close operations.
pub type TabUriTarget = (usize, String);

/// `(tabs_to_close, keep_active)` plan passed to `WorkbenchWindow::close_editors`.
pub type CloseTabsPlan = (Vec<TabUriTarget>, Option<TabUriTarget>);

/// Built-in editor grid layouts matching VS Code's `View > Editor Layout` commands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum EditorLayoutPreset {
    Single,
    TwoColumns,
    ThreeColumns,
    TwoRows,
    TwoByTwoGrid,
}

/// Codicon label rendered in a tab's trailing close/pin button slot.
///
/// Matches VS Code tab behavior:
/// - Unpinned clean tabs show `$(close)` only when active or hovered (`""` otherwise).
/// - Unpinned dirty tabs show `$(circle-filled)` until hovered, then `$(close)`.
/// - Pinned clean tabs show `$(pinned)` at rest and `$(unpin)` when hovering the pin button.
/// - Pinned dirty tabs show `$(pinned-dirty)` at rest and when hovering the tab body, and
///   `$(unpin)` when hovering the pin button directly (dirty state remains accented in the tab).
pub fn tab_trailing_icon(
    is_active: bool,
    is_dirty: bool,
    is_pinned: bool,
    is_hovered: bool,
    is_close_hovered: bool,
) -> &'static str {
    let hovered = is_hovered || is_close_hovered;
    if is_pinned {
        if is_close_hovered {
            "$(unpin)"
        } else if is_dirty {
            "$(pinned-dirty)"
        } else {
            "$(pinned)"
        }
    } else if is_dirty && !hovered {
        "$(circle-filled)"
    } else if is_active || hovered {
        "$(close)"
    } else {
        ""
    }
}

fn uri_to_local_path(uri: &str) -> Option<PathBuf> {
    if rustcode_platform::is_file_uri(uri) {
        return Some(rustcode_platform::file_uri_to_path(uri));
    }
    if uri.is_empty() || uri.contains("://") || uri.starts_with("untitled:") {
        return None;
    }
    Some(rustcode_platform::file_uri_to_path(uri))
}

const LABEL_ELLIPSIS: char = '\u{2026}';

/// Resolve a file-system path for tab label formatting, supporting regular local files as well
/// as file-backed `diff://` and `merge://` tabs while returning `None` for untitled/virtual tabs.
fn tab_label_path(uri: &str) -> Option<PathBuf> {
    if let Some(path) = uri_to_local_path(uri) {
        return Some(path);
    }
    if let Some(rest) = uri.strip_prefix("diff://") {
        let inner = if let Some(after) = rest
            .strip_prefix("saved/")
            .or_else(|| rest.strip_prefix("clipboard/"))
        {
            if rustcode_platform::is_file_uri(after)
                || after.starts_with("untitled:")
                || after.contains("://")
            {
                after
            } else {
                rest
            }
        } else if let Some(after) = rest.strip_prefix("staged/") {
            after
        } else {
            rest
        };
        if !inner.is_empty() {
            return uri_to_local_path(inner);
        }
    }
    if let Some(rest) = uri.strip_prefix("merge://").filter(|s| !s.is_empty()) {
        return uri_to_local_path(rest);
    }
    None
}

#[derive(Debug, Clone)]
struct LabelPathParts {
    prefix: String,
    segments: Vec<String>,
}

impl LabelPathParts {
    fn is_empty_relative(&self) -> bool {
        self.prefix.is_empty() && self.segments.is_empty()
    }

    fn format_full(&self, sep: char) -> String {
        if self.segments.is_empty() {
            return self.prefix.clone();
        }
        let mut out = self.prefix.clone();
        for (i, seg) in self.segments.iter().enumerate() {
            if i > 0 {
                out.push(sep);
            }
            out.push_str(seg);
        }
        out
    }
}

fn split_path_for_label(path: &Path, sep: char) -> LabelPathParts {
    let cleaned = rustcode_platform::strip_windows_verbatim_prefix(path.to_path_buf());
    let mut prefix = String::new();
    let mut has_root = false;
    let mut segments = Vec::new();
    for comp in cleaned.components() {
        match comp {
            Component::Prefix(p) => {
                prefix.push_str(&p.as_os_str().to_string_lossy());
            }
            Component::RootDir => {
                has_root = true;
            }
            Component::CurDir => {}
            Component::ParentDir => {
                segments.push("..".to_string());
            }
            Component::Normal(s) => {
                segments.push(s.to_string_lossy().into_owned());
            }
        }
    }
    if has_root {
        prefix.push(sep);
    }
    LabelPathParts { prefix, segments }
}

fn path_segment_eq(a: &str, b: &str) -> bool {
    #[cfg(windows)]
    {
        a.eq_ignore_ascii_case(b)
    }
    #[cfg(not(windows))]
    {
        a == b
    }
}

fn label_segments_eq(a: &[String], b: &[String]) -> bool {
    a.len() == b.len() && a.iter().zip(b.iter()).all(|(x, y)| path_segment_eq(x, y))
}

fn label_subpath_matches_other(
    candidate: &[String],
    cand_prefix: &str,
    is_start: bool,
    is_end: bool,
    other: &LabelPathParts,
) -> bool {
    let clen = candidate.len();
    let olen = other.segments.len();
    if clen > olen {
        return false;
    }
    match (is_start, is_end) {
        (true, true) => {
            path_segment_eq(cand_prefix, &other.prefix)
                && label_segments_eq(candidate, &other.segments)
        }
        (true, false) => {
            path_segment_eq(cand_prefix, &other.prefix)
                && label_segments_eq(candidate, &other.segments[..clen])
        }
        (false, true) => label_segments_eq(candidate, &other.segments[olen - clen..]),
        (false, false) => other
            .segments
            .windows(clen)
            .any(|win| label_segments_eq(candidate, win)),
    }
}

/// Shorten a set of parent directory paths to the minimal unique contiguous segment slices
/// that disambiguate each path from all others (matching VS Code `base/common/labels.ts` `shorten`).
fn shorten_label_paths(entries: &[LabelPathParts], sep: char) -> Vec<String> {
    let mut out = Vec::with_capacity(entries.len());

    for (idx, entry) in entries.iter().enumerate() {
        if entry.is_empty_relative() {
            out.push(format!(".{sep}"));
            continue;
        }
        if entry.segments.is_empty() {
            out.push(entry.prefix.clone());
            continue;
        }

        let len = entry.segments.len();
        let mut chosen: Option<String> = None;

        'search: for subpath_len in 1..=len {
            for start in (0..=(len - subpath_len)).rev() {
                let end = start + subpath_len;
                let candidate = &entry.segments[start..end];
                let is_start = start == 0;
                let is_end = end == len;

                let collides = entries.iter().enumerate().any(|(other_idx, other)| {
                    other_idx != idx
                        && label_subpath_matches_other(
                            candidate,
                            &entry.prefix,
                            is_start,
                            is_end,
                            other,
                        )
                });

                if !collides {
                    let mut formatted = String::new();
                    if is_start {
                        formatted.push_str(&entry.prefix);
                    } else {
                        formatted.push(LABEL_ELLIPSIS);
                        formatted.push(sep);
                    }
                    for (i, seg) in candidate.iter().enumerate() {
                        if i > 0 {
                            formatted.push(sep);
                        }
                        formatted.push_str(seg);
                    }
                    if !is_end {
                        formatted.push(sep);
                        formatted.push(LABEL_ELLIPSIS);
                    }
                    chosen = Some(formatted);
                    break 'search;
                }
            }
        }

        out.push(chosen.unwrap_or_else(|| entry.format_full(sep)));
    }

    out
}

/// Truncate plain text (such as a folder description) with `…` to fit strictly within
/// `max_width` pixels, returning an empty string when not even one meaningful character fits.
pub(crate) fn truncate_plain_text_to_width(
    text: &str,
    max_width: f32,
    font: &FontMetrics,
    font_size: f32,
) -> String {
    if text.is_empty() || !max_width.is_finite() || max_width <= 0.0 || !font.is_finite() {
        return String::new();
    }
    if font.text_width_sized(text, font_size) <= max_width {
        return text.to_string();
    }
    let ellipsis = "\u{2026}";
    let ellipsis_w = font.text_width_sized(ellipsis, font_size);
    if max_width < ellipsis_w {
        return String::new();
    }
    let budget = max_width - ellipsis_w;
    let mut out = String::new();
    let mut cur_w = 0.0_f32;
    let mut ch_buf = [0u8; 4];
    for ch in text.chars() {
        let s = ch.encode_utf8(&mut ch_buf);
        let w = font.text_width_sized(s, font_size);
        if cur_w + w <= budget {
            out.push(ch);
            cur_w += w;
        } else {
            break;
        }
    }
    if out
        .chars()
        .all(|c| matches!(c, LABEL_ELLIPSIS | '/' | '\\'))
    {
        return String::new();
    }
    if !out.ends_with(LABEL_ELLIPSIS) {
        out.push(LABEL_ELLIPSIS);
    }
    out
}

fn normalized_grid_bounds() -> Rect {
    Rect::from_xywh(0.0, 0.0, 1000.0, 1000.0)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum EditorGridNode {
    Leaf(usize),
    Split {
        direction: SplitDirection,
        ratio: f32,
        first: Box<EditorGridNode>,
        second: Box<EditorGridNode>,
    },
}

impl Default for EditorGridNode {
    fn default() -> Self {
        Self::Leaf(0)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct EditorSash {
    pub split_path: Vec<bool>,
    pub direction: SplitDirection,
    /// Invisible 4 px drag area, coloured with `sash.hoverBorder` only while hovered or dragged.
    pub rect: Rect,
    /// The 1 px `editorGroup.border` line between the two groups.
    pub border: Rect,
    pub parent_bounds: Rect,
}

pub struct EditorArea {
    pub groups: Vec<EditorGroup>,
    pub active_group: usize,
    pub grid: EditorGridNode,
    next_group_id: usize,
    maximized_group: Option<usize>,
}

impl Default for EditorArea {
    fn default() -> Self {
        Self::new()
    }
}

impl EditorArea {
    pub fn new() -> Self {
        Self {
            groups: vec![EditorGroup::with_id(0)],
            active_group: 0,
            grid: EditorGridNode::Leaf(0),
            next_group_id: 1,
            maximized_group: None,
        }
    }

    pub fn current_group(&mut self) -> &mut EditorGroup {
        &mut self.groups[self.active_group]
    }

    pub fn current_group_ref(&self) -> &EditorGroup {
        &self.groups[self.active_group]
    }

    pub fn active_group_id(&self) -> usize {
        self.groups.get(self.active_group).map_or(0, |g| g.id)
    }

    pub fn group_index_by_id(&self, group_id: usize) -> Option<usize> {
        self.groups.iter().position(|g| g.id == group_id)
    }

    pub fn group_by_id(&self, group_id: usize) -> Option<&EditorGroup> {
        self.groups.iter().find(|g| g.id == group_id)
    }

    pub fn group_by_id_mut(&mut self, group_id: usize) -> Option<&mut EditorGroup> {
        self.groups.iter_mut().find(|g| g.id == group_id)
    }

    pub fn split_active_group(&mut self, direction: SplitDirection) -> usize {
        self.split_active_group_with_order(direction, false)
    }

    pub fn split_active_group_with_order(
        &mut self,
        direction: SplitDirection,
        insert_before: bool,
    ) -> usize {
        let active_id = self.active_group_id();
        let new_id = self.next_group_id;
        self.next_group_id += 1;

        let mut new_group = EditorGroup::with_id(new_id);
        if let Some(mut cloned_tab) = self.current_group_ref().active_tab().cloned() {
            cloned_tab.is_preview = false;
            new_group.tabs.push(cloned_tab);
            new_group.active_tab_index = Some(0);
            new_group.record_active_mru();
        }

        self.maximized_group = None;
        Self::split_leaf_with_order(&mut self.grid, active_id, new_id, direction, insert_before);
        self.groups.push(new_group);
        self.active_group = self.groups.len() - 1;
        new_id
    }

    pub fn split_up(&mut self) -> usize {
        self.split_active_group_with_order(SplitDirection::Vertical, true)
    }

    pub fn split_down(&mut self) -> usize {
        self.split_active_group_with_order(SplitDirection::Vertical, false)
    }

    pub fn split_left(&mut self) -> usize {
        self.split_active_group_with_order(SplitDirection::Horizontal, true)
    }

    pub fn split_right(&mut self) -> usize {
        self.split_active_group_with_order(SplitDirection::Horizontal, false)
    }

    /// Close the active group when it has no tabs and at least one other group exists.
    pub fn close_active_empty_group(&mut self) -> bool {
        if self.groups.len() <= 1 || !self.current_group_ref().tabs.is_empty() {
            return false;
        }
        let active_id = self.active_group_id();
        self.close_group(active_id)
    }

    pub fn close_group(&mut self, group_id: usize) -> bool {
        if self.groups.len() <= 1 || self.group_index_by_id(group_id).is_none() {
            return false;
        }
        let (next_grid, surviving_id) = Self::remove_leaf(&self.grid, group_id);
        self.grid = next_grid;
        self.groups.retain(|g| g.id != group_id);
        if self.groups.len() <= 1 || self.maximized_group == Some(group_id) {
            self.maximized_group = None;
        }

        if let Some(target_id) = surviving_id {
            if let Some(idx) = self.group_index_by_id(target_id) {
                self.active_group = idx;
                return true;
            }
        }
        self.active_group = self.active_group.min(self.groups.len().saturating_sub(1));
        true
    }

    pub fn reorder_tab_in_group(&mut self, group_id: usize, from_idx: usize, to_idx: usize) -> bool {
        let Some(group) = self.group_by_id_mut(group_id) else {
            return false;
        };
        if from_idx >= group.tabs.len() {
            return false;
        }
        let pinned_count = group.pinned_count();
        let is_pinned = group.tabs[from_idx].is_pinned;
        let clamped_target = if is_pinned {
            to_idx.min(pinned_count.saturating_sub(1))
        } else {
            to_idx.clamp(pinned_count.min(group.tabs.len() - 1), group.tabs.len() - 1)
        };
        if from_idx == clamped_target {
            group.active_tab_index = Some(from_idx);
            return false;
        }
        let tab = group.tabs.remove(from_idx);
        group.tabs.insert(clamped_target, tab);
        group.active_tab_index = Some(clamped_target);
        group.clear_multi_selection();
        true
    }

    pub fn lock_group(&mut self, group_id: usize) -> bool {
        if let Some(group) = self.group_by_id_mut(group_id) {
            group.is_locked = true;
            true
        } else {
            false
        }
    }

    pub fn unlock_group(&mut self, group_id: usize) -> bool {
        if let Some(group) = self.group_by_id_mut(group_id) {
            group.is_locked = false;
            true
        } else {
            false
        }
    }

    pub fn toggle_group_lock(&mut self, group_id: usize) -> Option<bool> {
        let group = self.group_by_id_mut(group_id)?;
        group.is_locked = !group.is_locked;
        Some(group.is_locked)
    }

    pub fn is_group_locked(&self, group_id: usize) -> bool {
        self.group_by_id(group_id).is_some_and(|g| g.is_locked)
    }

    /// Resolve which group should receive a newly opened `uri`, honoring locked groups:
    /// - If the active group is unlocked or already has `uri` open, uses the active group.
    /// - Otherwise, activates an unlocked group (or splits a fresh unlocked group if all are locked).
    pub fn resolve_open_target_group(&mut self, uri: &str) -> usize {
        let active_gid = self.active_group_id();
        let active_locked = self.current_group_ref().is_locked;
        let already_in_active = self
            .current_group_ref()
            .tabs
            .iter()
            .any(|t| t.uri == uri);
        if !active_locked || already_in_active {
            return active_gid;
        }
        if let Some(unlocked_gid) = self
            .groups
            .iter()
            .find(|g| !g.is_locked)
            .map(|g| g.id)
        {
            self.focus_group(unlocked_gid);
            return unlocked_gid;
        }
        if let Some(new_gid) =
            self.split_group_empty(active_gid, SplitDirection::Horizontal, false)
        {
            self.focus_group(new_gid);
            return new_gid;
        }
        active_gid
    }

    pub fn split_group_empty(
        &mut self,
        target_group_id: usize,
        direction: SplitDirection,
        insert_before: bool,
    ) -> Option<usize> {
        self.group_by_id(target_group_id)?;
        let new_id = self.next_group_id;
        self.next_group_id += 1;
        let new_group = EditorGroup::with_id(new_id);
        if !Self::split_leaf_with_order(
            &mut self.grid,
            target_group_id,
            new_id,
            direction,
            insert_before,
        ) {
            return None;
        }
        self.maximized_group = None;
        self.groups.push(new_group);
        Some(new_id)
    }

    pub fn focus_group(&mut self, group_id: usize) -> bool {
        if let Some(idx) = self.group_index_by_id(group_id) {
            if self.maximized_group.is_some_and(|m| m != group_id) {
                self.maximized_group = None;
            }
            self.active_group = idx;
            true
        } else {
            false
        }
    }

    pub fn focus_group_index(&mut self, idx: usize) -> bool {
        if let Some(group_id) = self.groups.get(idx).map(|g| g.id) {
            if self.maximized_group.is_some_and(|m| m != group_id) {
                self.maximized_group = None;
            }
            self.active_group = idx;
            true
        } else {
            false
        }
    }

    pub fn focus_next_group(&mut self) {
        let order = self.group_ids_in_grid_order();
        if order.is_empty() {
            return;
        }
        let active_id = self.active_group_id();
        let pos = order.iter().position(|&id| id == active_id).unwrap_or(0);
        let next_id = order[(pos + 1) % order.len()];
        let _ = self.focus_group(next_id);
    }

    pub fn focus_previous_group(&mut self) {
        let order = self.group_ids_in_grid_order();
        if order.is_empty() {
            return;
        }
        let active_id = self.active_group_id();
        let pos = order.iter().position(|&id| id == active_id).unwrap_or(0);
        let prev_id = order[(pos + order.len() - 1) % order.len()];
        let _ = self.focus_group(prev_id);
    }

    /// Focus the editor group at 0-based `index` in grid appearance order (`0` = first group /
    /// `Ctrl+1`, `1` = second group / `Ctrl+2`, ..., `7` = eighth group / `Ctrl+8`).
    ///
    /// Matches VS Code's `registerFocusEditorGroupAtIndexCommands`: if `index == group_count`,
    /// splits a new empty group to the right of the last group and focuses it. Indices beyond
    /// `group_count` return `false` without creating extra empty groups.
    pub fn focus_editor_group_at_index(&mut self, index: usize) -> bool {
        let order = self.group_ids_in_grid_order();
        if let Some(&group_id) = order.get(index) {
            return self.focus_group(group_id);
        }
        if index == order.len() {
            if let Some(&last_id) = order.last() {
                if let Some(new_id) =
                    self.split_group_empty(last_id, SplitDirection::Horizontal, false)
                {
                    return self.focus_group(new_id);
                }
            }
        }
        false
    }

    pub fn focus_first_editor_group(&mut self) -> bool {
        self.focus_editor_group_at_index(0)
    }

    pub fn focus_second_editor_group(&mut self) -> bool {
        self.focus_editor_group_at_index(1)
    }

    /// Focus the last editor group in grid appearance order (`Ctrl+9` / `focusLastEditorGroup`).
    pub fn focus_last_editor_group(&mut self) -> bool {
        let Some(last_id) = self.group_ids_in_grid_order().last().copied() else {
            return false;
        };
        self.focus_group(last_id)
    }

    /// Group IDs in visual grid appearance order (VS Code's `GroupsOrder.GRID_APPEARANCE`).
    pub fn group_ids_in_grid_order(&self) -> Vec<usize> {
        fn walk(node: &EditorGridNode, out: &mut Vec<usize>) {
            match node {
                EditorGridNode::Leaf(id) => out.push(*id),
                EditorGridNode::Split { first, second, .. } => {
                    walk(first, out);
                    walk(second, out);
                }
            }
        }
        let mut out = Vec::with_capacity(self.groups.len());
        walk(&self.grid, &mut out);
        out.retain(|id| self.group_by_id(*id).is_some());
        for group in &self.groups {
            if !out.contains(&group.id) {
                out.push(group.id);
            }
        }
        out
    }

    /// Swap where two groups sit in the layout grid while keeping their tabs and IDs intact.
    pub fn swap_group_positions(&mut self, a: usize, b: usize) {
        fn walk(node: &mut EditorGridNode, a: usize, b: usize) {
            match node {
                EditorGridNode::Leaf(id) if *id == a => *id = b,
                EditorGridNode::Leaf(id) if *id == b => *id = a,
                EditorGridNode::Leaf(_) => {}
                EditorGridNode::Split { first, second, .. } => {
                    walk(first, a, b);
                    walk(second, a, b);
                }
            }
        }
        if a != b {
            walk(&mut self.grid, a, b);
        }
    }

    /// Find the nearest spatially overlapping group in `direction` using layout geometry within
    /// `bounds` (falling back to a normalized `1000x1000` rect when `bounds` is empty).
    pub fn neighbor_group_in_direction(
        &self,
        direction: GroupDirection,
        bounds: Rect,
    ) -> Option<usize> {
        self.neighbor_group_for_source(self.active_group_id(), direction, bounds)
    }

    pub fn neighbor_group(&self, direction: GroupDirection) -> Option<usize> {
        self.neighbor_group_in_direction(direction, normalized_grid_bounds())
    }

    pub fn focus_group_in_direction_with_bounds(
        &mut self,
        direction: GroupDirection,
        bounds: Rect,
    ) -> bool {
        let Some(target_id) = self.neighbor_group_in_direction(direction, bounds) else {
            return false;
        };
        self.focus_group(target_id)
    }

    pub fn focus_group_in_direction(&mut self, direction: GroupDirection) -> bool {
        self.focus_group_in_direction_with_bounds(direction, normalized_grid_bounds())
    }

    pub fn focus_left_group(&mut self) -> bool {
        self.focus_group_in_direction(GroupDirection::Left)
    }

    pub fn focus_right_group(&mut self) -> bool {
        self.focus_group_in_direction(GroupDirection::Right)
    }

    pub fn focus_up_group(&mut self) -> bool {
        self.focus_group_in_direction(GroupDirection::Up)
    }

    pub fn focus_down_group(&mut self) -> bool {
        self.focus_group_in_direction(GroupDirection::Down)
    }

    /// Merge all tabs into the first group (deduplicating by URI) and rebuild `preset`.
    /// Note: callers owning an [`EditorAreaView`] should prefer
    /// `EditorAreaView::apply_editor_layout` so split editor/webview views stay synchronized.
    pub fn apply_editor_layout(&mut self, preset: EditorLayoutPreset) -> bool {
        let order = self.group_ids_in_grid_order();
        let Some(&first) = order.first() else {
            return false;
        };
        for group_id in order.into_iter().skip(1) {
            let drained: Vec<EditorTab> = self
                .group_by_id_mut(group_id)
                .map(|g| std::mem::take(&mut g.tabs))
                .unwrap_or_default();
            if let Some(dst) = self.group_by_id_mut(first) {
                for tab in drained {
                    if let Some(existing) = dst.tabs.iter().position(|t| t.uri == tab.uri) {
                        dst.tabs[existing].is_preview = false;
                        if tab.is_pinned && !dst.tabs[existing].is_pinned {
                            dst.pin_tab(existing);
                        }
                    } else if tab.is_pinned {
                        let insert_at = dst.pinned_count();
                        dst.tabs.insert(insert_at, tab);
                        if let Some(active) = dst.active_tab_index {
                            if active >= insert_at {
                                dst.active_tab_index = Some(active + 1);
                            }
                        } else {
                            dst.active_tab_index = Some(insert_at);
                        }
                    } else {
                        dst.tabs.push(tab);
                        if dst.active_tab_index.is_none() {
                            dst.active_tab_index = Some(dst.tabs.len() - 1);
                        }
                    }
                }
                dst.record_active_mru();
            }
            self.close_group(group_id);
        }
        let _ = self.build_empty_layout_from_single(first, preset);
        self.maximized_group = None;
        self.focus_group(first)
    }

    /// ID of the currently maximized editor group, when multiple groups exist.
    pub fn maximized_group_id(&self) -> Option<usize> {
        let id = self.maximized_group?;
        (self.groups.len() > 1 && self.group_by_id(id).is_some()).then_some(id)
    }

    /// Whether an editor group is currently maximized over its sibling groups.
    pub fn is_group_maximized(&self) -> bool {
        self.maximized_group_id().is_some()
    }

    /// Toggle maximize on the active editor group (`workbench.action.toggleMaximizeEditorGroup`).
    /// Preserves the exact underlying split tree and ratios for restoration.
    /// Returns `true` when the active group is now maximized, `false` when restored or single-group.
    pub fn toggle_maximize_editor_group(&mut self) -> bool {
        if self.groups.len() <= 1 {
            self.maximized_group = None;
            return false;
        }
        let active_id = self.active_group_id();
        if self.maximized_group == Some(active_id) {
            self.maximized_group = None;
            false
        } else {
            self.maximized_group = Some(active_id);
            true
        }
    }

    /// Restore the split layout if a group is currently maximized.
    pub fn unmaximize_editor_group(&mut self) -> bool {
        self.maximized_group.take().is_some()
    }

    /// Equalize split sizes/weights across every contiguous horizontal and vertical split chain
    /// (`workbench.action.evenEditorWidths`). Unmaximizes first if maximized.
    pub fn even_editor_widths(&mut self) -> bool {
        fn track_count(node: &EditorGridNode, dir: SplitDirection) -> usize {
            match node {
                EditorGridNode::Leaf(_) => 1,
                EditorGridNode::Split {
                    direction,
                    first,
                    second,
                    ..
                } if *direction == dir => track_count(first, dir) + track_count(second, dir),
                EditorGridNode::Split { .. } => 1,
            }
        }
        fn equalize(node: &mut EditorGridNode) -> bool {
            match node {
                EditorGridNode::Leaf(_) => false,
                EditorGridNode::Split {
                    direction,
                    ratio,
                    first,
                    second,
                } => {
                    let first_tracks = track_count(first, *direction);
                    let second_tracks = track_count(second, *direction);
                    let target = first_tracks as f32 / (first_tracks + second_tracks) as f32;
                    let mut changed = (*ratio - target).abs() > 1e-5;
                    *ratio = target;
                    changed |= equalize(first);
                    changed |= equalize(second);
                    changed
                }
            }
        }
        let was_max = self.maximized_group.take().is_some();
        let changed = equalize(&mut self.grid);
        was_max || changed
    }

    /// Flip horizontal and vertical split orientations across the editor grid
    /// (`workbench.action.toggleEditorGroupLayout`). Unmaximizes first if maximized.
    pub fn toggle_editor_group_layout(&mut self) -> bool {
        fn flip(node: &mut EditorGridNode) -> bool {
            match node {
                EditorGridNode::Leaf(_) => false,
                EditorGridNode::Split {
                    direction,
                    first,
                    second,
                    ..
                } => {
                    *direction = match *direction {
                        SplitDirection::Horizontal => SplitDirection::Vertical,
                        SplitDirection::Vertical => SplitDirection::Horizontal,
                    };
                    flip(first);
                    flip(second);
                    true
                }
            }
        }
        if self.groups.len() <= 1 {
            self.maximized_group = None;
            return false;
        }
        self.maximized_group = None;
        flip(&mut self.grid)
    }

    /// Swap the active editor group with its immediate spatial neighbor in `direction`
    /// (`workbench.action.moveActiveEditorGroupLeft/Right/Up/Down`), keeping it focused.
    pub fn move_active_editor_group_with_bounds(
        &mut self,
        direction: GroupDirection,
        bounds: Rect,
    ) -> bool {
        if self.groups.len() <= 1 {
            return false;
        }
        let active_id = self.active_group_id();
        let Some(target_id) = self.neighbor_group_for_source(active_id, direction, bounds) else {
            return false;
        };
        self.maximized_group = None;
        self.swap_group_positions(active_id, target_id);
        true
    }

    pub fn move_active_editor_group(&mut self, direction: GroupDirection) -> bool {
        self.move_active_editor_group_with_bounds(direction, normalized_grid_bounds())
    }

    /// Close all empty editor groups while keeping at least one group open.
    /// Returns the number of groups closed.
    pub fn collapse_extra_empty_groups(&mut self) -> usize {
        let mut closed = 0;
        loop {
            if self.groups.len() <= 1 {
                self.maximized_group = None;
                break;
            }
            let active_id = self.active_group_id();
            let candidate = self
                .groups
                .iter()
                .find(|g| g.id != active_id && g.tabs.is_empty())
                .or_else(|| self.groups.iter().find(|g| g.tabs.is_empty()))
                .map(|g| g.id);
            let Some(gid) = candidate else {
                break;
            };
            if !self.close_group(gid) {
                break;
            }
            closed += 1;
        }
        closed
    }

    fn build_empty_layout_from_single(
        &mut self,
        first: usize,
        preset: EditorLayoutPreset,
    ) -> Vec<usize> {
        let mut created = Vec::new();
        match preset {
            EditorLayoutPreset::Single => {}
            EditorLayoutPreset::TwoColumns => {
                if let Some(second) =
                    self.split_group_empty(first, SplitDirection::Horizontal, false)
                {
                    created.push(second);
                }
            }
            EditorLayoutPreset::ThreeColumns => {
                if let Some(second) =
                    self.split_group_empty(first, SplitDirection::Horizontal, false)
                {
                    created.push(second);
                    if let Some(third) =
                        self.split_group_empty(second, SplitDirection::Horizontal, false)
                    {
                        created.push(third);
                        if let EditorGridNode::Split { ratio, .. } = &mut self.grid {
                            *ratio = 1.0 / 3.0;
                        }
                    }
                }
            }
            EditorLayoutPreset::TwoRows => {
                if let Some(bottom) =
                    self.split_group_empty(first, SplitDirection::Vertical, false)
                {
                    created.push(bottom);
                }
            }
            EditorLayoutPreset::TwoByTwoGrid => {
                // Split vertically first so pre-order grid order is row-major [TL, TR, BL, BR].
                if let Some(bottom) =
                    self.split_group_empty(first, SplitDirection::Vertical, false)
                {
                    created.push(bottom);
                    if let Some(top_right) =
                        self.split_group_empty(first, SplitDirection::Horizontal, false)
                    {
                        created.push(top_right);
                    }
                    if let Some(bottom_right) =
                        self.split_group_empty(bottom, SplitDirection::Horizontal, false)
                    {
                        created.push(bottom_right);
                    }
                }
            }
        }
        created
    }

    /// Activate the tab at 0-based `index` in the active group (`Alt+1` = `0` .. `Alt+9` = `8`).
    pub fn open_editor_at_index(&mut self, index: usize) -> bool {
        let group = self.current_group();
        if index < group.tabs.len() {
            group.select_single_tab(index);
            true
        } else {
            false
        }
    }

    pub fn open_first_editor_in_group(&mut self) -> bool {
        self.open_editor_at_index(0)
    }

    /// Activate the last tab in the active group (`Alt+0` / `lastEditorInGroup`).
    pub fn open_last_editor_in_group(&mut self) -> bool {
        let len = self.current_group_ref().tabs.len();
        if len == 0 {
            false
        } else {
            self.open_editor_at_index(len - 1)
        }
    }

    /// Move the active tab one slot left within its group (`Ctrl+Shift+PageUp`).
    /// Respects the pinned/unpinned tab boundary.
    pub fn move_active_tab_left(&mut self) -> bool {
        let gid = self.active_group_id();
        let Some(index) = self.current_group_ref().active_tab_index else {
            return false;
        };
        if index == 0 {
            return false;
        }
        self.reorder_tab_in_group(gid, index, index - 1)
    }

    /// Move the active tab one slot right within its group (`Ctrl+Shift+PageDown`).
    /// Respects the pinned/unpinned tab boundary.
    pub fn move_active_tab_right(&mut self) -> bool {
        let gid = self.active_group_id();
        let group = self.current_group_ref();
        let Some(index) = group.active_tab_index else {
            return false;
        };
        if index + 1 >= group.tabs.len() {
            return false;
        }
        self.reorder_tab_in_group(gid, index, index + 1)
    }

    /// Focus the next tab in the active group, wrapping around (`Ctrl+K Ctrl+PageDown`).
    pub fn next_editor_in_group(&mut self) -> bool {
        let group = self.current_group();
        let count = group.tabs.len();
        if count <= 1 {
            return false;
        }
        let current = group.active_tab_index.unwrap_or(0).min(count - 1);
        let next = (current + 1) % count;
        group.select_single_tab(next);
        true
    }

    /// Focus the previous tab in the active group, wrapping around (`Ctrl+K Ctrl+PageUp`).
    pub fn previous_editor_in_group(&mut self) -> bool {
        let group = self.current_group();
        let count = group.tabs.len();
        if count <= 1 {
            return false;
        }
        let current = group.active_tab_index.unwrap_or(0).min(count - 1);
        let prev = (current + count - 1) % count;
        group.select_single_tab(prev);
        true
    }

    /// Switch to the previously active (next-most-recently-used) tab in the active group.
    pub fn next_mru_editor_in_group(&mut self) -> bool {
        let group = self.current_group();
        let mru = group.mru_tab_indices();
        let Some(&target) = mru.get(1) else {
            return false;
        };
        group.select_single_tab(target);
        true
    }

    /// Switch to the least-recently-used tab in the active group (`Ctrl+Shift+Tab`).
    pub fn previous_mru_editor_in_group(&mut self) -> bool {
        let group = self.current_group();
        let mru = group.mru_tab_indices();
        if mru.len() <= 1 {
            return false;
        }
        let target = mru[mru.len() - 1];
        group.select_single_tab(target);
        true
    }

    /// Tabs in the active group ordered most-recently-used first.
    pub fn mru_tabs_in_active_group(&self) -> Vec<(usize, &EditorTab)> {
        let group = self.current_group_ref();
        group
            .mru_tab_indices()
            .into_iter()
            .filter_map(|idx| group.tabs.get(idx).map(|tab| (idx, tab)))
            .collect()
    }

    /// Resolve (or lazily split) the destination group ID for moving a tab from `source_group`.
    /// Returns `(target_group_id, created_new)`.
    ///
    /// For directional and `Previous`/`Next` targets without an existing neighbor, a new empty
    /// split group is created only when `source_group` contains more than one tab (splitting a
    /// single-tab group would immediately collapse the source group back into one group).
    pub fn resolve_move_target_group(
        &mut self,
        source_group: usize,
        target: MoveEditorTarget,
        bounds: Rect,
    ) -> Option<(usize, bool)> {
        let tab_count = self.group_by_id(source_group)?.tabs.len();
        if tab_count == 0 {
            return None;
        }
        let order = self.group_ids_in_grid_order();
        let pos = order.iter().position(|&id| id == source_group)?;
        let (existing, fallback_split) = match target {
            MoveEditorTarget::Left => (
                self.neighbor_group_for_source(source_group, GroupDirection::Left, bounds),
                Some((SplitDirection::Horizontal, true)),
            ),
            MoveEditorTarget::Right => (
                self.neighbor_group_for_source(source_group, GroupDirection::Right, bounds),
                Some((SplitDirection::Horizontal, false)),
            ),
            MoveEditorTarget::Up => (
                self.neighbor_group_for_source(source_group, GroupDirection::Up, bounds),
                Some((SplitDirection::Vertical, true)),
            ),
            MoveEditorTarget::Down => (
                self.neighbor_group_for_source(source_group, GroupDirection::Down, bounds),
                Some((SplitDirection::Vertical, false)),
            ),
            MoveEditorTarget::Previous => (
                pos.checked_sub(1).and_then(|p| order.get(p).copied()),
                Some((SplitDirection::Horizontal, true)),
            ),
            MoveEditorTarget::Next => (
                order.get(pos + 1).copied(),
                Some((SplitDirection::Horizontal, false)),
            ),
            MoveEditorTarget::First => (order.first().copied(), None),
            MoveEditorTarget::Last => (order.last().copied(), None),
        };
        if let Some(target_id) = existing {
            return (target_id != source_group).then_some((target_id, false));
        }
        let (dir, insert_before) = fallback_split?;
        if tab_count <= 1 {
            return None;
        }
        let created = self.split_group_empty(source_group, dir, insert_before)?;
        Some((created, true))
    }

    fn neighbor_group_for_source(
        &self,
        source_group: usize,
        direction: GroupDirection,
        bounds: Rect,
    ) -> Option<usize> {
        let eff_bounds = if bounds.is_finite_positive() {
            bounds
        } else {
            normalized_grid_bounds()
        };
        let rects = self.compute_unmaximized_group_rects(eff_bounds);
        let source = rects.iter().find(|(id, _)| *id == source_group)?.1;
        let overlap = |a0: f32, a1: f32, b0: f32, b1: f32| (a1.min(b1) - a0.max(b0)).max(0.0);
        rects
            .iter()
            .filter(|(id, _)| *id != source_group)
            .filter_map(|&(id, r)| {
                let (gap, shared, cross_origin) = match direction {
                    GroupDirection::Left => (
                        source.min_x() - r.max_x(),
                        overlap(source.min_y(), source.max_y(), r.min_y(), r.max_y()),
                        r.min_y(),
                    ),
                    GroupDirection::Right => (
                        r.min_x() - source.max_x(),
                        overlap(source.min_y(), source.max_y(), r.min_y(), r.max_y()),
                        r.min_y(),
                    ),
                    GroupDirection::Up => (
                        source.min_y() - r.max_y(),
                        overlap(source.min_x(), source.max_x(), r.min_x(), r.max_x()),
                        r.min_x(),
                    ),
                    GroupDirection::Down => (
                        r.min_y() - source.max_y(),
                        overlap(source.min_x(), source.max_x(), r.min_x(), r.max_x()),
                        r.min_x(),
                    ),
                };
                (gap >= -1.0 && shared > 0.0).then_some((id, gap, shared, cross_origin))
            })
            .min_by(|a, b| {
                let gap_cmp = if (a.1 - b.1).abs() <= 1.0 {
                    std::cmp::Ordering::Equal
                } else {
                    a.1.total_cmp(&b.1)
                };
                let overlap_cmp = if (a.2 - b.2).abs() <= 0.5 {
                    std::cmp::Ordering::Equal
                } else {
                    b.2.total_cmp(&a.2)
                };
                gap_cmp
                    .then(overlap_cmp)
                    .then_with(|| a.3.total_cmp(&b.3))
                    .then_with(|| a.0.cmp(&b.0))
            })
            .map(|(id, _, _, _)| id)
    }

    /// Move the active tab to `target` group in the model.
    /// Callers owning an [`EditorAreaView`] should prefer
    /// `EditorAreaView::move_active_editor_to_group` to keep editor/webview instances in sync.
    pub fn move_active_editor_to_group(&mut self, target: MoveEditorTarget) -> bool {
        let source = self.active_group_id();
        let Some(index) = self.current_group_ref().active_tab_index else {
            return false;
        };
        let Some((dest, _)) =
            self.resolve_move_target_group(source, target, normalized_grid_bounds())
        else {
            return false;
        };
        let Some(tab) = self.group_by_id_mut(source).and_then(|g| {
            let removed = g.tabs.get(index).cloned()?;
            g.close_tab(index);
            Some(removed)
        }) else {
            return false;
        };
        if let Some(dst) = self.group_by_id_mut(dest) {
            if let Some(existing) = dst.tabs.iter().position(|t| t.uri == tab.uri) {
                dst.tabs[existing].is_preview = false;
                let final_idx = if tab.is_pinned && !dst.tabs[existing].is_pinned {
                    dst.pin_tab(existing).unwrap_or(existing)
                } else {
                    existing
                };
                dst.select_single_tab(final_idx);
            } else if tab.is_pinned {
                let insert_at = dst.pinned_count();
                dst.tabs.insert(insert_at, tab);
                dst.select_single_tab(insert_at);
            } else {
                dst.tabs.push(tab);
                let new_idx = dst.tabs.len() - 1;
                dst.select_single_tab(new_idx);
            }
        }
        if self.group_by_id(source).is_some_and(|g| g.tabs.is_empty()) && self.groups.len() > 1 {
            self.close_group(source);
        }
        self.focus_group(dest)
    }

    pub fn move_active_editor_to_left_group(&mut self) -> bool {
        self.move_active_editor_to_group(MoveEditorTarget::Left)
    }

    pub fn move_active_editor_to_right_group(&mut self) -> bool {
        self.move_active_editor_to_group(MoveEditorTarget::Right)
    }

    pub fn move_active_editor_to_up_group(&mut self) -> bool {
        self.move_active_editor_to_group(MoveEditorTarget::Up)
    }

    pub fn move_active_editor_to_down_group(&mut self) -> bool {
        self.move_active_editor_to_group(MoveEditorTarget::Down)
    }

    pub fn move_active_editor_to_previous_group(&mut self) -> bool {
        self.move_active_editor_to_group(MoveEditorTarget::Previous)
    }

    pub fn move_active_editor_to_next_group(&mut self) -> bool {
        self.move_active_editor_to_group(MoveEditorTarget::Next)
    }

    pub fn move_active_editor_to_first_group(&mut self) -> bool {
        self.move_active_editor_to_group(MoveEditorTarget::First)
    }

    pub fn move_active_editor_to_last_group(&mut self) -> bool {
        self.move_active_editor_to_group(MoveEditorTarget::Last)
    }

    /// Resolve an explicit `(group_id, tab_index)` target or fall back to the active tab.
    pub fn resolve_target_tab(&self, target: Option<(usize, usize)>) -> Option<(usize, usize)> {
        if let Some((gid, idx)) = target {
            let group = self.group_by_id(gid)?;
            return (idx < group.tabs.len()).then_some((gid, idx));
        }
        let group = self.current_group_ref();
        let idx = group.active_tab_index?;
        (idx < group.tabs.len()).then_some((group.id, idx))
    }

    pub fn active_or_target_tab(
        &self,
        target: Option<(usize, usize)>,
    ) -> Option<(usize, usize, &EditorTab)> {
        let (gid, idx) = self.resolve_target_tab(target)?;
        let tab = self.group_by_id(gid)?.tabs.get(idx)?;
        Some((gid, idx, tab))
    }

    /// File system path for the targeted `(group_id, tab_index)` tab, or the active tab when
    /// `target` is `None`. Returns `None` for untitled and virtual (`rustcode://`, `diff://`) tabs.
    pub fn active_or_target_tab_path(&self, target: Option<(usize, usize)>) -> Option<PathBuf> {
        let (_, _, tab) = self.active_or_target_tab(target)?;
        uri_to_local_path(&tab.uri)
    }

    /// Close all unpinned tabs strictly to the right of `target` (or active tab) in the model.
    pub fn close_editors_to_the_right(&mut self, target: Option<(usize, usize)>) -> usize {
        let Some((gid, anchor)) = self.resolve_target_tab(target) else {
            return 0;
        };
        let Some(group) = self.group_by_id_mut(gid) else {
            return 0;
        };
        let indices: Vec<usize> = group
            .tabs
            .iter()
            .enumerate()
            .filter(|(i, t)| *i > anchor && !t.is_pinned)
            .map(|(i, _)| i)
            .collect();
        let mut closed = 0;
        for idx in indices.into_iter().rev() {
            if group.close_tab(idx) {
                closed += 1;
            }
        }
        closed
    }

    /// Close all unpinned clean tabs in `group_id` (or the active group) in the model.
    pub fn close_saved_editors(&mut self, group_id: Option<usize>) -> usize {
        let gid = group_id.unwrap_or_else(|| self.active_group_id());
        let indices: Vec<usize> = self
            .group_by_id(gid)
            .map(|g| {
                g.tabs
                    .iter()
                    .enumerate()
                    .filter(|(_, t)| !t.is_pinned && !t.is_dirty)
                    .map(|(i, _)| i)
                    .collect()
            })
            .unwrap_or_default();
        let mut closed = 0;
        if let Some(group) = self.group_by_id_mut(gid) {
            for idx in indices.into_iter().rev() {
                if group.close_tab(idx) {
                    closed += 1;
                }
            }
        }
        if self.group_by_id(gid).is_some_and(|g| g.tabs.is_empty()) && self.groups.len() > 1 {
            self.close_group(gid);
        }
        closed
    }

    /// Clear all tabs in `group_id` (or the active group) and collapse it when `groups.len() > 1`.
    pub fn close_all_editors_in_group(&mut self, group_id: Option<usize>) -> bool {
        let gid = group_id.unwrap_or_else(|| self.active_group_id());
        let had_tabs = self
            .group_by_id(gid)
            .is_some_and(|g| !g.tabs.is_empty());
        if let Some(group) = self.group_by_id_mut(gid) {
            group.tabs.clear();
            group.active_tab_index = None;
            group.selected_tabs.clear();
            group.selection_anchor = None;
            group.mru_uris.clear();
        } else {
            return false;
        }
        let collapsed = if self.groups.len() > 1 {
            self.close_group(gid)
        } else {
            false
        };
        had_tabs || collapsed
    }

    /// Promote a preview tab (`target`, or active tab) to a permanent tab (`keepEditor`).
    pub fn keep_editor_open(&mut self, target: Option<(usize, usize)>) -> bool {
        let Some((gid, idx)) = self.resolve_target_tab(target) else {
            return false;
        };
        self.group_by_id_mut(gid)
            .is_some_and(|g| g.promote_preview_tab(idx))
    }

    pub fn pin_editor(&mut self, target: Option<(usize, usize)>) -> Option<usize> {
        let (gid, idx) = self.resolve_target_tab(target)?;
        self.group_by_id_mut(gid)?.pin_tab(idx)
    }

    pub fn unpin_editor(&mut self, target: Option<(usize, usize)>) -> Option<usize> {
        let (gid, idx) = self.resolve_target_tab(target)?;
        self.group_by_id_mut(gid)?.unpin_tab(idx)
    }

    pub fn toggle_pin_editor(&mut self, target: Option<(usize, usize)>) -> Option<usize> {
        let (gid, idx) = self.resolve_target_tab(target)?;
        self.group_by_id_mut(gid)?.toggle_pin_tab(idx)
    }

    pub fn compute_group_rects(&self, bounds: Rect) -> Vec<(usize, Rect)> {
        if !bounds.is_finite_positive() {
            return Vec::new();
        }
        if let Some(max_id) = self.maximized_group_id() {
            return vec![(max_id, bounds)];
        }
        self.compute_unmaximized_group_rects(bounds)
    }

    /// Compute group rectangles from the underlying split tree, ignoring any active maximize state.
    pub fn compute_unmaximized_group_rects(&self, bounds: Rect) -> Vec<(usize, Rect)> {
        if !bounds.is_finite_positive() {
            return Vec::new();
        }
        let mut rects = Vec::new();
        Self::collect_group_rects(&self.grid, bounds, &mut rects);
        rects
    }

    pub fn compute_sashes(&self, bounds: Rect) -> Vec<EditorSash> {
        if !bounds.is_finite_positive() || self.maximized_group_id().is_some() {
            return Vec::new();
        }
        let mut sashes = Vec::new();
        let mut path = Vec::new();
        Self::collect_sashes(&self.grid, bounds, &mut path, &mut sashes);
        sashes
    }

    pub fn update_sash_ratio(
        &mut self,
        split_path: &[bool],
        pointer: Point,
        parent_bounds: Rect,
    ) -> bool {
        if !pointer.x.is_finite()
            || !pointer.y.is_finite()
            || !parent_bounds.is_finite_positive()
        {
            return false;
        }
        Self::set_sash_ratio(&mut self.grid, split_path, pointer, parent_bounds)
    }

    fn split_leaf_with_order(
        node: &mut EditorGridNode,
        target_id: usize,
        new_id: usize,
        direction: SplitDirection,
        insert_before: bool,
    ) -> bool {
        match node {
            EditorGridNode::Leaf(id) if *id == target_id => {
                let (first_id, second_id) = if insert_before {
                    (new_id, target_id)
                } else {
                    (target_id, new_id)
                };
                *node = EditorGridNode::Split {
                    direction,
                    ratio: 0.5,
                    first: Box::new(EditorGridNode::Leaf(first_id)),
                    second: Box::new(EditorGridNode::Leaf(second_id)),
                };
                true
            }
            EditorGridNode::Leaf(_) => false,
            EditorGridNode::Split { first, second, .. } => {
                Self::split_leaf_with_order(first, target_id, new_id, direction, insert_before)
                    || Self::split_leaf_with_order(second, target_id, new_id, direction, insert_before)
            }
        }
    }

    fn first_leaf_id(node: &EditorGridNode) -> usize {
        match node {
            EditorGridNode::Leaf(id) => *id,
            EditorGridNode::Split { first, .. } => Self::first_leaf_id(first),
        }
    }

    fn contains_leaf(node: &EditorGridNode, target_id: usize) -> bool {
        match node {
            EditorGridNode::Leaf(id) => *id == target_id,
            EditorGridNode::Split { first, second, .. } => {
                Self::contains_leaf(first, target_id) || Self::contains_leaf(second, target_id)
            }
        }
    }

    fn remove_leaf(node: &EditorGridNode, target_id: usize) -> (EditorGridNode, Option<usize>) {
        match node {
            EditorGridNode::Leaf(id) => (EditorGridNode::Leaf(*id), None),
            EditorGridNode::Split {
                direction,
                ratio,
                first,
                second,
            } => {
                if matches!(first.as_ref(), EditorGridNode::Leaf(id) if *id == target_id) {
                    let surviving = second.as_ref().clone();
                    let next_focus = Some(Self::first_leaf_id(&surviving));
                    return (surviving, next_focus);
                }
                if matches!(second.as_ref(), EditorGridNode::Leaf(id) if *id == target_id) {
                    let surviving = first.as_ref().clone();
                    let next_focus = Some(Self::first_leaf_id(&surviving));
                    return (surviving, next_focus);
                }
                if Self::contains_leaf(first, target_id) {
                    let (new_first, focus) = Self::remove_leaf(first, target_id);
                    (
                        EditorGridNode::Split {
                            direction: *direction,
                            ratio: *ratio,
                            first: Box::new(new_first),
                            second: second.clone(),
                        },
                        focus,
                    )
                } else if Self::contains_leaf(second, target_id) {
                    let (new_second, focus) = Self::remove_leaf(second, target_id);
                    (
                        EditorGridNode::Split {
                            direction: *direction,
                            ratio: *ratio,
                            first: first.clone(),
                            second: Box::new(new_second),
                        },
                        focus,
                    )
                } else {
                    (node.clone(), None)
                }
            }
        }
    }

    fn split_child_rects(
        direction: SplitDirection,
        ratio: f32,
        bounds: Rect,
    ) -> (Rect, Rect, Rect) {
        let r = if ratio.is_finite() {
            ratio.clamp(0.15, 0.85)
        } else {
            0.5
        };
        match direction {
            SplitDirection::Horizontal => {
                let sash = GROUP_BORDER_WIDTH.min(bounds.width());
                let avail_w = (bounds.width() - sash).max(0.0);
                let first_w = avail_w * r;
                let second_w = (avail_w - first_w).max(0.0);
                let first_rect =
                    Rect::from_xywh(bounds.min_x(), bounds.min_y(), first_w, bounds.height());
                let sash_rect = Rect::from_xywh(
                    bounds.min_x() + first_w,
                    bounds.min_y(),
                    sash,
                    bounds.height(),
                );
                let second_rect = Rect::from_xywh(
                    bounds.min_x() + first_w + sash,
                    bounds.min_y(),
                    second_w,
                    bounds.height(),
                );
                (first_rect, sash_rect, second_rect)
            }
            SplitDirection::Vertical => {
                let sash = GROUP_BORDER_WIDTH.min(bounds.height());
                let avail_h = (bounds.height() - sash).max(0.0);
                let first_h = avail_h * r;
                let second_h = (avail_h - first_h).max(0.0);
                let first_rect =
                    Rect::from_xywh(bounds.min_x(), bounds.min_y(), bounds.width(), first_h);
                let sash_rect = Rect::from_xywh(
                    bounds.min_x(),
                    bounds.min_y() + first_h,
                    bounds.width(),
                    sash,
                );
                let second_rect = Rect::from_xywh(
                    bounds.min_x(),
                    bounds.min_y() + first_h + sash,
                    bounds.width(),
                    second_h,
                );
                (first_rect, sash_rect, second_rect)
            }
        }
    }

    fn collect_group_rects(
        node: &EditorGridNode,
        bounds: Rect,
        out: &mut Vec<(usize, Rect)>,
    ) {
        match node {
            EditorGridNode::Leaf(id) => out.push((*id, bounds)),
            EditorGridNode::Split {
                direction,
                ratio,
                first,
                second,
            } => {
                let (first_rect, _, second_rect) =
                    Self::split_child_rects(*direction, *ratio, bounds);
                Self::collect_group_rects(first, first_rect, out);
                Self::collect_group_rects(second, second_rect, out);
            }
        }
    }

    fn collect_sashes(
        node: &EditorGridNode,
        bounds: Rect,
        path: &mut Vec<bool>,
        out: &mut Vec<EditorSash>,
    ) {
        if let EditorGridNode::Split {
            direction,
            ratio,
            first,
            second,
        } = node
        {
            let (first_rect, border_rect, second_rect) =
                Self::split_child_rects(*direction, *ratio, bounds);
            // The drag area is a 4 px band centred on the 1 px group border.
            let grow = (SASH_THICKNESS - border_rect.width().min(border_rect.height())) * 0.5;
            let rect = match direction {
                SplitDirection::Horizontal => Rect::from_xywh(
                    border_rect.min_x() - grow,
                    border_rect.min_y(),
                    SASH_THICKNESS,
                    border_rect.height(),
                ),
                SplitDirection::Vertical => Rect::from_xywh(
                    border_rect.min_x(),
                    border_rect.min_y() - grow,
                    border_rect.width(),
                    SASH_THICKNESS,
                ),
            };
            out.push(EditorSash {
                split_path: path.clone(),
                direction: *direction,
                rect,
                border: border_rect,
                parent_bounds: bounds,
            });
            path.push(false);
            Self::collect_sashes(first, first_rect, path, out);
            path.pop();
            path.push(true);
            Self::collect_sashes(second, second_rect, path, out);
            path.pop();
        }
    }

    fn set_sash_ratio(
        node: &mut EditorGridNode,
        split_path: &[bool],
        pointer: Point,
        parent_bounds: Rect,
    ) -> bool {
        let EditorGridNode::Split {
            direction,
            ratio,
            first,
            second,
        } = node
        else {
            return false;
        };

        if split_path.is_empty() {
            let raw = match direction {
                SplitDirection::Horizontal => {
                    let sash = GROUP_BORDER_WIDTH.min(parent_bounds.width());
                    let avail_w = parent_bounds.width() - sash;
                    if avail_w > 0.0 {
                        (pointer.x - parent_bounds.min_x() - sash * 0.5) / avail_w
                    } else {
                        (pointer.x - parent_bounds.min_x()) / parent_bounds.width()
                    }
                }
                SplitDirection::Vertical => {
                    let sash = GROUP_BORDER_WIDTH.min(parent_bounds.height());
                    let avail_h = parent_bounds.height() - sash;
                    if avail_h > 0.0 {
                        (pointer.y - parent_bounds.min_y() - sash * 0.5) / avail_h
                    } else {
                        (pointer.y - parent_bounds.min_y()) / parent_bounds.height()
                    }
                }
            };
            if raw.is_finite() {
                *ratio = raw.clamp(0.15, 0.85);
                return true;
            }
            return false;
        }

        if split_path[0] {
            Self::set_sash_ratio(second, &split_path[1..], pointer, parent_bounds)
        } else {
            Self::set_sash_ratio(first, &split_path[1..], pointer, parent_bounds)
        }
    }
}

/// Width kept at the right of a tab bar for the split and `...` buttons.
const TITLE_ACTIONS_W: f32 = 58.0;
/// Additional width reserved left of `split` when a group is locked (`$(lock)` badge).
const LOCK_BADGE_W: f32 = 22.0;

/// The split and `...` buttons of a group's tab bar.
fn title_action_rects(group: Rect, row_height: f32) -> (Rect, Rect) {
    let button = |from_right: f32| {
        Rect::from_xywh(group.max_x() - from_right, group.min_y() + (row_height - 23.0) * 0.5, 24.0, 23.0)
            .clamp_to_bounds(group)
    };
    (button(56.0), button(28.0))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditorAreaAction {
    /// A button of the editor title ran a command.
    TitleCommand(String),
    /// The `...` button of the editor title; the menu opens at `title_menu_anchor`.
    TitleMenu,
    TabSelected(usize),
    TabClosed(usize),
    TabPromoted(usize),
    TabPinChanged {
        group_id: usize,
        index: usize,
        pinned: bool,
    },
    GroupLockChanged {
        group_id: usize,
        locked: bool,
    },
    SplitInGroupToggled {
        group_id: usize,
        active: bool,
    },
    BreadcrumbSelected(BreadcrumbItem),
    GroupFocused(usize),
    GroupSplit {
        group_id: usize,
        direction: SplitDirection,
    },
    GroupClosed(usize),
    MergeEditor(MergeEditorAction),
    Trust(TrustManagerAction),
    Welcome(WelcomeAction),
    Keybindings(KeybindingsUiAction),
    ExtensionDetail(ExtensionDetailAction),
    MarkdownPreview(MarkdownPreviewAction),
}

#[derive(Debug, Clone, PartialEq)]
pub struct TabDragState {
    pub source_group_id: usize,
    pub source_tab_index: usize,
    pub uri: String,
    pub start_pos: Point,
    pub current_pos: Point,
    pub active: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TabDropZone {
    ReorderTab {
        group_id: usize,
        target_index: usize,
    },
    MoveToGroup(usize),
    SplitGroup {
        group_id: usize,
        direction: SplitDirection,
        insert_before: bool,
    },
}

pub struct EditorAreaView {
    pub model: EditorArea,
    pub editors: HashMap<String, EditorView>,
    pub split_editors: HashMap<(usize, String), EditorView>,
    primary_editor_group: HashMap<String, usize>,
    pub diff_editors: HashMap<String, DiffEditorView>,
    pub merge_editors: HashMap<String, MergeEditorView>,
    pub webviews: HashMap<String, WebviewEditorView>,
    pub split_webviews: HashMap<(usize, String), WebviewEditorView>,
    primary_webview_group: HashMap<String, usize>,
    pub closed_webview_panels: Vec<String>,
    pub settings_views: HashMap<String, SettingsUiView>,
    pub trust_views: HashMap<String, TrustManagerView>,
    pub welcome_views: HashMap<String, WelcomeView>,
    pub keybindings_views: HashMap<String, KeybindingsView>,
    pub extension_detail_views: HashMap<String, ExtensionDetailView>,
    pub markdown_previews: HashMap<String, MarkdownPreviewView>,
    /// Picture previews (PNG and friends) keyed by their `file://` URI.
    pub image_previews: HashMap<String, crate::image_preview::ImagePreview>,
    pub title_menu_anchor: Point,
    /// `(group_id, tab_index)` currently under the pointer.
    pub hovered_tab: Option<(usize, usize)>,
    /// `(group_id, tab_index)` whose trailing close/unpin button is under the pointer.
    pub hovered_close_button: Option<(usize, usize)>,
    /// `(group_id, tab_index)` captured on tab right-click without switching the active tab.
    pub context_menu_tab: Option<(usize, usize)>,
    /// `workbench.editor.enablePreview`.
    pub preview_enabled: bool,
    /// `workbench.editor.wrapTabs` multi-row tab strip.
    pub wrap_tabs: bool,
    /// The active colour theme, which editors opened from now on are highlighted with.
    pub color_theme: ColorTheme,
    /// Height of one row of tabs: 35 px, or 32 px in the Modern UI.
    pub tab_row_height: f32,
    /// `workbench.editor.tabSizing` (`Fit` / `Shrink` / `Fixed`).
    pub tab_sizing: TabSizingMode,
    /// Tab width in pixels when `tab_sizing == TabSizingMode::Fixed`.
    pub fixed_tab_width: f32,
    /// Minimum tab width in pixels when `tab_sizing == TabSizingMode::Shrink`.
    pub min_shrink_tab_width: f32,
    /// `workbench.editor.pinnedTabSizing` (`Normal` / `Compact` / `Shrink`).
    pub pinned_tab_sizing: PinnedTabSizing,
    /// `workbench.editor.labelFormat` (`Default` / `Short` / `Medium` / `Long`).
    pub editor_label_format: EditorLabelFormat,
    /// Primary workspace root used for workspace-relative tab descriptions (synced by
    /// [`Self::set_workspace`] / [`Self::sync_breadcrumbs`] or set directly).
    pub workspace_root: Option<PathBuf>,
    /// Manual horizontal tab-bar scroll offsets per group ID.
    pub group_tab_scroll: HashMap<usize, f32>,
    /// Active tab index when a group's tab strip was last scrolled by hand: once another tab
    /// becomes active, the strip scrolls just enough to show it whole.
    group_tab_scroll_anchor: HashMap<usize, Option<usize>>,
    /// Group whose tab strip is under the pointer: its thin scrollbar shows.
    pub hovered_tab_bar: Option<usize>,
    /// Tab strip scrollbar drag: group, pointer x and scroll offset when it started.
    tab_scrollbar_drag: Option<(usize, f32, f32)>,
    /// Stack of closed editors for `Reopen Closed Editor` (`Ctrl+Shift+T`).
    pub closed_editors_stack: Vec<ClosedEditorState>,
    /// Active side-by-side Split-in-Group panes keyed by group ID.
    pub split_in_group: HashMap<usize, SplitInGroupPane>,
    pub notebooks: HashMap<String, NotebookEditorView>,
    pub grammar_registry: Arc<GrammarRegistry>,
    pub language_configs: LanguageConfigurationRegistry,
    pub snippet_registry: SnippetRegistry,
    pub last_action: Option<EditorAreaAction>,
    pub breadcrumbs_enabled: bool,
    pub minimap_enabled: bool,
    pub word_wrap_mode: WordWrapMode,
    pub word_wrap_column: usize,
    pub breadcrumbs: BreadcrumbsBar,
    pub group_breadcrumbs: HashMap<usize, BreadcrumbsBar>,
    pub custom_editor_panels: HashMap<String, String>,
    pub custom_editor_contributions: Vec<CustomEditorContribution>,
    pub active_sash_drag: Option<(Vec<bool>, Rect)>,
    /// Split path of the group sash under the pointer (set by the workbench hover tracking).
    pub hovered_sash: Option<Vec<bool>>,
    pub active_tab_drag: Option<TabDragState>,
    /// Tab placement of the session being restored, applied again once backups are open.
    pub pending_session_tab_plan: Option<session_plan::SessionTabPlan>,
    known_workspace: Option<Workspace>,
    last_ui_font: RwLock<FontMetrics>,
    last_bounds: RwLock<Rect>,
    pub file_icons: FileIcons,
    /// The view (group, uri) that may show suggestion, parameter-hint and hover popups; `None`
    /// while the editor area doesn't have focus.
    popup_owner: Option<(usize, String)>,
}

impl Default for EditorAreaView {
    fn default() -> Self {
        Self::new(EditorArea::new())
    }
}

impl EditorAreaView {
    pub fn new(model: EditorArea) -> Self {
        let mut group_breadcrumbs = HashMap::new();
        for g in &model.groups {
            group_breadcrumbs.insert(g.id, BreadcrumbsBar::new());
        }
        Self {
            model,
            editors: HashMap::new(),
            split_editors: HashMap::new(),
            primary_editor_group: HashMap::new(),
            diff_editors: HashMap::new(),
            merge_editors: HashMap::new(),
            webviews: HashMap::new(),
            split_webviews: HashMap::new(),
            primary_webview_group: HashMap::new(),
            closed_webview_panels: Vec::new(),
            settings_views: HashMap::new(),
            trust_views: HashMap::new(),
            welcome_views: HashMap::new(),
            keybindings_views: HashMap::new(),
            extension_detail_views: HashMap::new(),
            markdown_previews: HashMap::new(),
            image_previews: HashMap::new(),
            title_menu_anchor: Point::zero(),
            hovered_tab: None,
            hovered_close_button: None,
            context_menu_tab: None,
            preview_enabled: true,
            wrap_tabs: false,
            color_theme: ThemeService::default_dark_theme(),
            tab_row_height: 35.0,
            tab_sizing: TabSizingMode::Fit,
            fixed_tab_width: 140.0,
            min_shrink_tab_width: 64.0,
            pinned_tab_sizing: PinnedTabSizing::Normal,
            editor_label_format: EditorLabelFormat::Default,
            workspace_root: None,
            group_tab_scroll: HashMap::new(),
            group_tab_scroll_anchor: HashMap::new(),
            hovered_tab_bar: None,
            tab_scrollbar_drag: None,
            closed_editors_stack: Vec::new(),
            split_in_group: HashMap::new(),
            notebooks: HashMap::new(),
            grammar_registry: Arc::new(GrammarRegistry::new()),
            language_configs: LanguageConfigurationRegistry::new(),
            snippet_registry: SnippetRegistry::new(),
            last_action: None,
            breadcrumbs_enabled: true,
            minimap_enabled: true,
            word_wrap_mode: WordWrapMode::Off,
            word_wrap_column: 80,
            breadcrumbs: BreadcrumbsBar::new(),
            group_breadcrumbs,
            custom_editor_panels: HashMap::new(),
            custom_editor_contributions: Vec::new(),
            active_sash_drag: None,
            hovered_sash: None,
            active_tab_drag: None,
            pending_session_tab_plan: None,
            known_workspace: None,
            last_ui_font: RwLock::new(FontMetrics::default_monospace()),
            last_bounds: RwLock::new(Rect::zero()),
            file_icons: FileIcons::default(),
            popup_owner: None,
        }
    }

    /// Drop the text and image views of `uri` in every group, keeping its tabs, so the file can
    /// be shown again in another editor (Open With).
    pub fn drop_views_for_uri(&mut self, uri: &str) {
        self.image_previews.remove(uri);
        self.editors.remove(uri);
        self.primary_editor_group.remove(uri);
        self.split_editors.retain(|(_, u), _| u != uri);
    }

    pub fn editor_for_group(&self, group_id: usize, uri: &str) -> Option<&EditorView> {
        if let Some(&primary_gid) = self.primary_editor_group.get(uri) {
            if primary_gid == group_id {
                self.editors.get(uri)
            } else {
                self.split_editors.get(&(group_id, uri.to_string()))
            }
        } else {
            self.split_editors
                .get(&(group_id, uri.to_string()))
                .or_else(|| self.editors.get(uri))
        }
    }

    /// Tell every editor whether the pointer is over it, so only the hovered editor shows its
    /// scrollbar sliders (the others fade them out). Returns `true` when any editor changed.
    pub fn update_editor_pointer(&mut self, pos: Option<Point>, bounds: Rect) -> bool {
        let hovered: Option<*const EditorView> = pos.and_then(|p| {
            let (gid, rect) = self
                .model
                .compute_group_rects(bounds)
                .into_iter()
                .find(|(_, r)| r.contains(p))?;
            if !self.content_rect_for_group(gid, rect).contains(p) {
                return None;
            }
            let uri = self.model.group_by_id(gid)?.active_tab()?.uri.clone();
            self.editor_for_group(gid, &uri).map(|e| e as *const EditorView)
        });
        let font = self.last_ui_font.read().clone();
        let tab_bar = pos.and_then(|p| {
            self.model
                .compute_group_rects(bounds)
                .into_iter()
                .find(|(gid, r)| {
                    r.contains(p)
                        && p.y < r.min_y() + self.tab_bar_height_for_group(*gid, r.width(), &font)
                })
                .map(|(gid, _)| gid)
        });
        let mut changed = self.hovered_tab_bar != tab_bar;
        self.hovered_tab_bar = tab_bar;
        for editor in self.editors.values_mut().chain(self.split_editors.values_mut()) {
            let inside = hovered.is_some_and(|h| std::ptr::eq(h, &*editor));
            changed |= editor.set_pointer_inside(inside);
        }
        changed
    }

    /// `true` while an editor's scrollbar sliders are fading out after the pointer left it.
    pub fn is_scrollbar_fading(&self, now: std::time::Instant) -> bool {
        self.editors
            .values()
            .chain(self.split_editors.values())
            .any(|e| e.is_scrollbar_fading(now))
    }

    pub fn editor_for_group_mut(&mut self, group_id: usize, uri: &str) -> Option<&mut EditorView> {
        if let Some(&primary_gid) = self.primary_editor_group.get(uri) {
            if primary_gid == group_id {
                self.editors.get_mut(uri)
            } else {
                self.split_editors.get_mut(&(group_id, uri.to_string()))
            }
        } else if self.split_editors.contains_key(&(group_id, uri.to_string())) {
            self.split_editors.get_mut(&(group_id, uri.to_string()))
        } else {
            self.editors.get_mut(uri)
        }
    }

    pub fn any_editor_for_uri(&self, uri: &str) -> Option<&EditorView> {
        self.editors.get(uri).or_else(|| {
            self.split_editors
                .iter()
                .find(|((_, u), _)| u == uri)
                .map(|(_, ed)| ed)
        })
    }

    pub fn find_open_tab_uri_for_path(&self, target_path: &std::path::Path) -> Option<String> {
        let active_gid = self.model.active_group_id();
        let matches_target = |uri: &str| -> bool {
            if rustcode_platform::is_file_uri(uri) || !uri.contains("://") {
                let open_path = rustcode_platform::file_uri_to_path(uri);
                rustcode_platform::paths_equivalent(&open_path, target_path)
            } else {
                false
            }
        };
        if let Some(active_group) = self.model.group_by_id(active_gid) {
            if let Some(tab) = active_group.tabs.iter().find(|t| matches_target(&t.uri)) {
                return Some(tab.uri.clone());
            }
        }
        for group in &self.model.groups {
            if let Some(tab) = group.tabs.iter().find(|t| matches_target(&t.uri)) {
                return Some(tab.uri.clone());
            }
        }
        None
    }

    pub fn rename_tab(
        &mut self,
        old_path: &std::path::Path,
        new_path: &std::path::Path,
    ) -> bool {
        let mut renamed_entries: Vec<(String, String, PathBuf)> = Vec::new();
        for group in &mut self.model.groups {
            for tab in &mut group.tabs {
                if !(rustcode_platform::is_file_uri(&tab.uri) || !tab.uri.contains("://")) {
                    continue;
                }
                let open_path = rustcode_platform::file_uri_to_path(&tab.uri);
                let updated_path = if rustcode_platform::paths_equivalent(&open_path, old_path) {
                    Some(new_path.to_path_buf())
                } else {
                    rustcode_platform::path_strip_prefix(&open_path, old_path)
                        .filter(|rel| !rel.as_os_str().is_empty())
                        .map(|rel| new_path.join(rel))
                };
                let Some(updated_path) = updated_path else {
                    continue;
                };
                let old_uri = tab.uri.clone();
                let new_uri = if rustcode_platform::is_file_uri(&old_uri) {
                    rustcode_platform::path_to_file_uri(&updated_path)
                } else {
                    updated_path.to_string_lossy().into_owned()
                };
                let new_title = updated_path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or("untitled")
                    .to_string();

                tab.id = new_uri.clone();
                tab.uri = new_uri.clone();
                tab.title = new_title;
                if !renamed_entries.iter().any(|(o, _, _)| o == &old_uri) {
                    renamed_entries.push((old_uri, new_uri, updated_path));
                }
            }
        }

        if renamed_entries.is_empty() {
            return false;
        }

        self.apply_renames(renamed_entries);
        true
    }

    /// Point the tabs showing `old_uri`, an editor without a file, at `path`.
    pub fn retarget_tab(&mut self, old_uri: &str, path: &std::path::Path) -> bool {
        let new_uri = rustcode_platform::path_to_file_uri(path);
        let title = path.file_name().and_then(|n| n.to_str()).unwrap_or("untitled");
        let mut found = false;
        for group in &mut self.model.groups {
            for tab in &mut group.tabs {
                if tab.uri == old_uri {
                    tab.id = new_uri.clone();
                    tab.uri = new_uri.clone();
                    tab.title = title.to_string();
                    tab.is_dirty = false;
                    found = true;
                }
            }
        }
        if found {
            self.apply_renames(vec![(old_uri.to_string(), new_uri, path.to_path_buf())]);
        }
        found
    }

    /// Move what is keyed by URI after tabs were renamed: `(old URI, new URI, new path)`.
    fn apply_renames(&mut self, renamed_entries: Vec<(String, String, PathBuf)>) {
        for (old_uri, new_uri, updated_path) in renamed_entries {
            for group in &mut self.model.groups {
                group.rename_mru_uri(&old_uri, &new_uri);
            }
            let new_lang = self.grammar_registry.get_for_path(&updated_path).language_id();

            if let Some(mut editor) = self.editors.remove(&old_uri) {
                if let Some(doc) = &editor.document {
                    let mut d = doc.write();
                    d.path = Some(updated_path.clone());
                    d.language_id = new_lang.to_string();
                }
                let theme = self.color_theme.clone();
                editor.set_language(new_lang, theme, &self.grammar_registry);
                self.editors.insert(new_uri.clone(), editor);
            }

            let split_keys: Vec<(usize, String)> = self
                .split_editors
                .keys()
                .filter(|(_, u)| u == &old_uri)
                .cloned()
                .collect();
            for (gid, u) in split_keys {
                if let Some(mut editor) = self.split_editors.remove(&(gid, u)) {
                    if let Some(doc) = &editor.document {
                        let mut d = doc.write();
                        d.path = Some(updated_path.clone());
                        d.language_id = new_lang.to_string();
                    }
                    let theme = self.color_theme.clone();
                    editor.set_language(new_lang, theme, &self.grammar_registry);
                    self.split_editors.insert((gid, new_uri.clone()), editor);
                }
            }

            if let Some(gid) = self.primary_editor_group.remove(&old_uri) {
                self.primary_editor_group.insert(new_uri.clone(), gid);
            }
            if let Some(diff) = self.diff_editors.remove(&old_uri) {
                self.diff_editors.insert(new_uri.clone(), diff);
            }
            if let Some(merge) = self.merge_editors.remove(&old_uri) {
                self.merge_editors.insert(new_uri.clone(), merge);
            }
            if let Some(wv) = self.webviews.remove(&old_uri) {
                self.webviews.insert(new_uri.clone(), wv);
            }
            let wv_split_keys: Vec<(usize, String)> = self
                .split_webviews
                .keys()
                .filter(|(_, u)| u == &old_uri)
                .cloned()
                .collect();
            for (gid, u) in wv_split_keys {
                if let Some(wv) = self.split_webviews.remove(&(gid, u)) {
                    self.split_webviews.insert((gid, new_uri.clone()), wv);
                }
            }
            if let Some(gid) = self.primary_webview_group.remove(&old_uri) {
                self.primary_webview_group.insert(new_uri.clone(), gid);
            }
            if let Some(mut nb) = self.notebooks.remove(&old_uri) {
                nb.document.uri = new_uri.clone();
                nb.document.path = Some(updated_path.clone());
                self.notebooks.insert(new_uri.clone(), nb);
            }
            for uri_val in self.custom_editor_panels.values_mut() {
                if *uri_val == old_uri {
                    *uri_val = new_uri.clone();
                }
            }
        }

        self.sync_editor_focus();
        self.sync_breadcrumbs(None);
    }

    pub fn close_tabs_for_path(&mut self, target_path: &std::path::Path) -> usize {
        let mut to_close: Vec<(usize, usize)> = Vec::new();
        for group in &self.model.groups {
            for (idx, tab) in group.tabs.iter().enumerate() {
                if !(rustcode_platform::is_file_uri(&tab.uri) || !tab.uri.contains("://")) {
                    continue;
                }
                let open_path = rustcode_platform::file_uri_to_path(&tab.uri);
                if rustcode_platform::paths_equivalent(&open_path, target_path)
                    || rustcode_platform::path_starts_with(&open_path, target_path)
                {
                    to_close.push((group.id, idx));
                }
            }
        }

        let mut closed_count = 0;
        for (gid, idx) in to_close.into_iter().rev() {
            if self.close_tab_in_group(gid, idx) {
                closed_count += 1;
            }
        }
        closed_count
    }

    pub fn for_each_editor_mut(&mut self, mut f: impl FnMut(&str, &mut EditorView)) {
        for (uri, ed) in &mut self.editors {
            f(uri, ed);
        }
        for ((_, uri), ed) in &mut self.split_editors {
            f(uri, ed);
        }
    }

    pub fn for_each_editor_for_uri_mut(&mut self, uri: &str, mut f: impl FnMut(&mut EditorView)) {
        if let Some(ed) = self.editors.get_mut(uri) {
            f(ed);
        }
        for ((_, u), ed) in &mut self.split_editors {
            if u == uri {
                f(ed);
            }
        }
    }

    /// Run `f` on the focused editor view only, and only when it shows `uri`. Answers to a request
    /// that opens a popup (suggestions, parameter hints, hover, rename, peek) belong to the view
    /// that asked, not to every view of the same file. Returns whether `f` ran.
    pub fn for_active_editor_for_uri_mut(
        &mut self,
        uri: &str,
        f: impl FnOnce(&mut EditorView),
    ) -> bool {
        let gid = self.model.active_group_id();
        let shows_uri = self
            .model
            .current_group_ref()
            .active_tab()
            .is_some_and(|t| t.uri == uri);
        match self.editor_for_group_mut(gid, uri) {
            Some(ed) if shows_uri => {
                f(ed);
                true
            }
            _ => false,
        }
    }

    /// Keep suggestion, parameter-hint and hover popups to the focused editor view, as VS Code
    /// does: when focus moves to another view, group or tab, or leaves the editor area, close
    /// those popups everywhere but in the view that now has focus.
    pub fn sync_editor_popup_owner(&mut self, editor_focused: bool) {
        let owner = if editor_focused {
            let gid = self.model.active_group_id();
            self.model
                .current_group_ref()
                .active_tab()
                .map(|t| (gid, t.uri.clone()))
        } else {
            None
        };
        if owner == self.popup_owner {
            return;
        }
        let keep = owner
            .as_ref()
            .and_then(|(gid, uri)| self.editor_for_group(*gid, uri))
            .map(|ed| ed as *const EditorView);
        self.popup_owner = owner;
        self.for_each_editor_mut(|_, ed| {
            if keep.is_none_or(|k| !std::ptr::eq(k, ed)) {
                ed.dismiss_popups();
            }
        });
    }

    pub fn is_minimap_or_sash_dragging(&self) -> bool {
        self.active_sash_drag.is_some()
            || self.active_tab_drag.is_some()
            || self.editors.values().any(|e| e.minimap_dragging)
            || self.split_editors.values().any(|e| e.minimap_dragging)
    }

    pub fn clear_all_minimap_dragging(&mut self) {
        self.active_sash_drag = None;
        self.for_each_editor_mut(|_, ed| {
            ed.minimap_dragging = false;
        });
    }

    pub fn clear_all_drag_state(&mut self) {
        self.active_tab_drag = None;
        self.clear_all_minimap_dragging();
    }

    /// Whether the resource in `tab` has unsaved changes.
    pub fn is_tab_dirty(&self, tab: &EditorTab) -> bool {
        tab.is_dirty
            || self
                .any_editor_for_uri(&tab.uri)
                .is_some_and(|e| e.is_dirty())
            || self
                .notebooks
                .get(&tab.uri)
                .is_some_and(|n| n.document.is_dirty)
    }

    /// Whether closing `uri` in `group_id` would drop unsaved changes: it is dirty and no
    /// other group shows it.
    pub fn close_loses_changes(&self, group_id: usize, uri: &str) -> bool {
        let open_elsewhere = self
            .model
            .groups
            .iter()
            .any(|g| g.id != group_id && g.tabs.iter().any(|t| t.uri == uri));
        !open_elsewhere
            && self
                .model
                .group_by_id(group_id)
                .and_then(|g| g.tabs.iter().find(|t| t.uri == uri))
                .is_some_and(|tab| self.is_tab_dirty(tab))
    }

    pub fn group_id_at_point(&self, bounds: Rect, pos: Point) -> Option<usize> {
        self.model
            .compute_group_rects(bounds)
            .into_iter()
            .find(|(_, rect)| rect.contains(pos))
            .map(|(gid, _)| gid)
    }

    const COMPACT_PINNED_TAB_W: f32 = 38.0;
    const TAB_DESCRIPTION_GAP: f32 = 6.0;
    const TAB_DESCRIPTION_FONT_SCALE: f32 = 0.9;
    const MAX_CLOSED_EDITORS_STACK: usize = 50;

    /// Update the active workspace reference used for breadcrumbs and tab path disambiguation.
    pub fn set_workspace(&mut self, workspace: Option<&Workspace>) {
        self.known_workspace = workspace.cloned();
        self.workspace_root = workspace
            .and_then(|ws| ws.folders().first())
            .map(|f| f.path.clone());
    }

    fn tab_description_font_size(font: &FontMetrics) -> f32 {
        (font.font_size * Self::TAB_DESCRIPTION_FONT_SCALE)
            .min(font.font_size)
            .max(8.0)
    }

    fn workspace_relative_parent_parts(
        &self,
        file_path: &Path,
        parent: &Path,
        sep: char,
    ) -> LabelPathParts {
        if let Some((folder, rel_parent)) = self
            .known_workspace
            .as_ref()
            .filter(|ws| ws.is_multi_root())
            .and_then(|ws| ws.get_folder_for_path(file_path))
            .and_then(|folder| folder.relative_path(parent).map(|rel| (folder, rel)))
        {
            let mut rel_parts = split_path_for_label(&rel_parent, sep);
            let mut segments = Vec::with_capacity(1 + rel_parts.segments.len());
            segments.push(folder.name.clone());
            segments.append(&mut rel_parts.segments);
            return LabelPathParts {
                prefix: String::new(),
                segments,
            };
        }

        let single_root = self.workspace_root.as_deref().or_else(|| {
            self.known_workspace
                .as_ref()
                .and_then(|ws| ws.folders().first().map(|f| f.path.as_path()))
        });
        if let Some(rel_parent) =
            single_root.and_then(|root| rustcode_platform::path_strip_prefix(parent, root))
        {
            let rel_parts = split_path_for_label(&rel_parent, sep);
            return LabelPathParts {
                prefix: String::new(),
                segments: rel_parts.segments,
            };
        }

        split_path_for_label(parent, sep)
    }

    /// Compute the optional folder description for each tab in `group` according to
    /// `self.editor_label_format` and the active workspace.
    pub fn compute_group_tab_descriptions(&self, group: &EditorGroup) -> Vec<Option<String>> {
        let count = group.tabs.len();
        if count == 0 {
            return Vec::new();
        }
        let sep = std::path::MAIN_SEPARATOR;
        let mut results: Vec<Option<String>> = vec![None; count];

        match self.editor_label_format {
            EditorLabelFormat::Short => {
                for (idx, tab) in group.tabs.iter().enumerate() {
                    let Some(file_path) = tab_label_path(&tab.uri) else {
                        continue;
                    };
                    let cleaned = rustcode_platform::strip_windows_verbatim_prefix(file_path);
                    let Some(parent) = cleaned.parent() else {
                        continue;
                    };
                    if let Some(name) = parent.file_name().filter(|n| !n.is_empty()) {
                        results[idx] = Some(name.to_string_lossy().into_owned());
                    } else {
                        let parts = split_path_for_label(parent, sep);
                        if !parts.prefix.is_empty() {
                            results[idx] = Some(parts.prefix);
                        }
                    }
                }
            }
            EditorLabelFormat::Medium => {
                for (idx, tab) in group.tabs.iter().enumerate() {
                    let Some(file_path) = tab_label_path(&tab.uri) else {
                        continue;
                    };
                    let cleaned = rustcode_platform::strip_windows_verbatim_prefix(file_path);
                    let Some(parent) = cleaned.parent() else {
                        continue;
                    };
                    let parts = self.workspace_relative_parent_parts(&cleaned, parent, sep);
                    if !parts.is_empty_relative() {
                        results[idx] = Some(parts.format_full(sep));
                    }
                }
            }
            EditorLabelFormat::Long => {
                for (idx, tab) in group.tabs.iter().enumerate() {
                    let Some(file_path) = tab_label_path(&tab.uri) else {
                        continue;
                    };
                    let cleaned = rustcode_platform::strip_windows_verbatim_prefix(file_path);
                    let Some(parent) = cleaned.parent() else {
                        continue;
                    };
                    let parts = split_path_for_label(parent, sep);
                    if !parts.is_empty_relative() {
                        results[idx] = Some(parts.format_full(sep));
                    }
                }
            }
            EditorLabelFormat::Default => {
                let mut by_title: HashMap<&str, Vec<usize>> = HashMap::new();
                for (idx, tab) in group.tabs.iter().enumerate() {
                    if !tab.title.is_empty() {
                        by_title.entry(tab.title.as_str()).or_default().push(idx);
                    }
                }
                for indices in by_title.values() {
                    if indices.len() < 2 {
                        continue;
                    }
                    let mut path_indices: Vec<usize> = Vec::with_capacity(indices.len());
                    let mut path_parts: Vec<LabelPathParts> = Vec::with_capacity(indices.len());
                    for &idx in indices {
                        let Some(file_path) = tab_label_path(&group.tabs[idx].uri) else {
                            continue;
                        };
                        let cleaned = rustcode_platform::strip_windows_verbatim_prefix(file_path);
                        let Some(parent) = cleaned.parent() else {
                            continue;
                        };
                        let parts = self.workspace_relative_parent_parts(&cleaned, parent, sep);
                        path_indices.push(idx);
                        path_parts.push(parts);
                    }
                    if path_parts.is_empty() {
                        continue;
                    }
                    let shortened = shorten_label_paths(&path_parts, sep);
                    for (tab_idx, desc) in path_indices.into_iter().zip(shortened) {
                        if !desc.is_empty() {
                            results[tab_idx] = Some(desc);
                        }
                    }
                }
            }
        }

        results
    }

    /// Compute the optional folder description for a specific tab `(group_id, tab_index)`.
    pub fn tab_description(&self, group_id: usize, tab_index: usize) -> Option<String> {
        let group = self.model.group_by_id(group_id)?;
        let descriptions = self.compute_group_tab_descriptions(group);
        descriptions.into_iter().nth(tab_index).flatten()
    }

    fn compute_tab_width(&self, title: &str, description: Option<&str>, font: &FontMetrics) -> f32 {
        let title_w = measure_label_width(title, font, font.font_size);
        let desc_extra = match description.filter(|d| !d.is_empty()) {
            Some(desc) => {
                let desc_size = Self::tab_description_font_size(font);
                Self::TAB_DESCRIPTION_GAP + font.text_width_sized(desc, desc_size)
            }
            None => 0.0,
        };
        let max_w = if desc_extra > 0.0 { 320.0 } else { 220.0 };
        (title_w + desc_extra + 40.0 + self.tab_icon_width()).clamp(80.0, max_w)
    }

    fn compute_tab_width_for_group(
        &self,
        group: &EditorGroup,
        tab_index: usize,
        descriptions: &[Option<String>],
        available_w: f32,
        font: &FontMetrics,
    ) -> f32 {
        let Some(tab) = group.tabs.get(tab_index) else {
            return 80.0;
        };
        let desc = descriptions.get(tab_index).and_then(Option::as_deref);
        if tab.is_pinned {
            match self.pinned_tab_sizing {
                PinnedTabSizing::Compact => return Self::COMPACT_PINNED_TAB_W,
                PinnedTabSizing::Shrink => {
                    return (self.compute_tab_width(&tab.title, desc, font) * 0.65)
                        .clamp(56.0, 110.0);
                }
                PinnedTabSizing::Normal => {}
            }
        }
        match self.tab_sizing {
            TabSizingMode::Fit => self.compute_tab_width(&tab.title, desc, font),
            TabSizingMode::Fixed => self.fixed_tab_width.clamp(60.0, 320.0),
            TabSizingMode::Shrink => {
                let fit_w = self.compute_tab_width(&tab.title, desc, font);
                if self.wrap_tabs || group.tabs.is_empty() {
                    return fit_w;
                }
                let pinned_compact_w: f32 = group
                    .tabs
                    .iter()
                    .enumerate()
                    .filter(|(_, t)| {
                        t.is_pinned && self.pinned_tab_sizing != PinnedTabSizing::Normal
                    })
                    .map(|(i, t)| {
                        let d = descriptions.get(i).and_then(Option::as_deref);
                        match self.pinned_tab_sizing {
                            PinnedTabSizing::Compact => Self::COMPACT_PINNED_TAB_W,
                            PinnedTabSizing::Shrink => {
                                (self.compute_tab_width(&t.title, d, font) * 0.65)
                                    .clamp(56.0, 110.0)
                            }
                            PinnedTabSizing::Normal => self.compute_tab_width(&t.title, d, font),
                        }
                    })
                    .sum();
                let normal_count = group
                    .tabs
                    .iter()
                    .filter(|t| !t.is_pinned || self.pinned_tab_sizing == PinnedTabSizing::Normal)
                    .count()
                    .max(1);
                let total_fit: f32 = group
                    .tabs
                    .iter()
                    .enumerate()
                    .filter(|(_, t)| {
                        !t.is_pinned || self.pinned_tab_sizing == PinnedTabSizing::Normal
                    })
                    .map(|(i, t)| {
                        let d = descriptions.get(i).and_then(Option::as_deref);
                        self.compute_tab_width(&t.title, d, font)
                    })
                    .sum();
                let avail_for_normal = (available_w - pinned_compact_w).max(0.0);
                if total_fit <= avail_for_normal || avail_for_normal <= 0.0 {
                    fit_w
                } else {
                    let per_tab = (avail_for_normal / normal_count as f32)
                        .max(self.min_shrink_tab_width.clamp(44.0, 160.0));
                    fit_w.min(per_tab)
                }
            }
        }
    }

    fn tab_icon_width(&self) -> f32 {
        if self.file_icons.enabled() {
            FILE_ICON_ADVANCE
        } else {
            0.0
        }
    }

    fn total_tabs_width_for_group(
        &self,
        group: &EditorGroup,
        available_w: f32,
        font: &FontMetrics,
    ) -> f32 {
        let descriptions = self.compute_group_tab_descriptions(group);
        (0..group.tabs.len())
            .map(|idx| self.compute_tab_width_for_group(group, idx, &descriptions, available_w, font))
            .sum()
    }

    fn title_actions_width_for_group(&self, group: &EditorGroup) -> f32 {
        if group.is_locked {
            TITLE_ACTIONS_W + LOCK_BADGE_W
        } else {
            TITLE_ACTIONS_W
        }
    }

    /// Rect of the locked-group indicator badge in the tab header, if locked and non-empty.
    pub fn lock_badge_rect_for_group(&self, group_id: usize, group_rect: Rect) -> Option<Rect> {
        let group = self.model.group_by_id(group_id)?;
        if !group.is_locked || group.tabs.is_empty() || !group_rect.is_finite_positive() {
            return None;
        }
        let (split, _) = title_action_rects(group_rect, self.tab_row_height);
        Some(
            Rect::from_xywh(
                split.min_x() - LOCK_BADGE_W,
                split.min_y(),
                20.0,
                split.height(),
            )
            .clamp_to_bounds(group_rect),
        )
    }

    /// Height of the thin scrollbar under an overflowing tab strip
    /// (`workbench.editor.titleScrollbarSizing: default`).
    const TAB_SCROLLBAR_H: f32 = 3.0;

    /// Returns `Some((track, thumb))` for the thin scrollbar along the bottom of a tab strip
    /// when `!wrap_tabs` and the tabs overflow horizontally.
    pub fn tab_scrollbar_rects(
        &self,
        group_id: usize,
        group_rect: Rect,
        font: &FontMetrics,
    ) -> Option<(Rect, Rect)> {
        if self.wrap_tabs || !group_rect.is_finite_positive() {
            return None;
        }
        let group = self.model.group_by_id(group_id)?;
        let reserved_w = self.title_actions_width_for_group(group);
        let avail_w = (group_rect.width() - reserved_w).max(0.0);
        let total_w = self.total_tabs_width_for_group(group, avail_w, font);
        if total_w <= avail_w + 1.0 || avail_w < 40.0 {
            return None;
        }
        let track = Rect::from_xywh(
            group_rect.min_x(),
            group_rect.min_y() + self.tab_row_height - Self::TAB_SCROLLBAR_H,
            avail_w,
            Self::TAB_SCROLLBAR_H,
        );
        let thumb_w = (avail_w * avail_w / total_w).clamp(20.0_f32.min(avail_w), avail_w);
        let max_scroll = (total_w - avail_w).max(1.0);
        let offset = self.tab_scroll_offset(group_id, avail_w, font);
        let thumb_x = track.min_x() + (offset / max_scroll).clamp(0.0, 1.0) * (avail_w - thumb_w);
        let thumb = Rect::from_xywh(thumb_x, track.min_y(), thumb_w, track.height());
        Some((track, thumb))
    }

    /// Drag the tab strip scrollbar of `group_id` so the thumb follows the pointer.
    fn drag_tab_scrollbar(&mut self, group_id: usize, start_x: f32, start_offset: f32, x: f32, bounds: Rect) {
        let font = self.last_ui_font.read().clone();
        let Some((_, group_rect)) = self
            .model
            .compute_group_rects(bounds)
            .into_iter()
            .find(|(gid, _)| *gid == group_id)
        else {
            return;
        };
        let Some(group) = self.model.group_by_id(group_id) else {
            return;
        };
        let avail_w = (group_rect.width() - self.title_actions_width_for_group(group)).max(0.0);
        let total_w = self.total_tabs_width_for_group(group, avail_w, &font);
        let max_scroll = (total_w - avail_w).max(0.0);
        let Some((track, thumb)) = self.tab_scrollbar_rects(group_id, group_rect, &font) else {
            return;
        };
        let travel = (track.width() - thumb.width()).max(1.0);
        let next = (start_offset + (x - start_x) * max_scroll / travel).clamp(0.0, max_scroll);
        let active = group.active_tab_index;
        self.group_tab_scroll.insert(group_id, next);
        self.group_tab_scroll_anchor.insert(group_id, active);
    }

    /// Horizontal scroll of a group's tab strip, honoring manual scroll offset when set
    /// and otherwise keeping the active tab visible.
    fn tab_scroll_offset(&self, group_id: usize, group_width: f32, font: &FontMetrics) -> f32 {
        if self.wrap_tabs {
            return 0.0;
        }
        let Some(group) = self.model.group_by_id(group_id) else {
            return 0.0;
        };
        let descriptions = self.compute_group_tab_descriptions(group);
        let total_w: f32 = (0..group.tabs.len())
            .map(|idx| {
                self.compute_tab_width_for_group(group, idx, &descriptions, group_width, font)
            })
            .sum();
        let max_scroll = (total_w - group_width).max(0.0);
        let manual = self.group_tab_scroll.get(&group_id).copied();
        if let Some(manual) = manual {
            // A hand scroll holds until another tab becomes active.
            if self.group_tab_scroll_anchor.get(&group_id).copied().flatten()
                == group.active_tab_index
            {
                return manual.clamp(0.0, max_scroll);
            }
        }
        let Some(active) = group.active_tab_index else {
            return manual.unwrap_or(0.0).clamp(0.0, max_scroll);
        };
        let active_start: f32 = (0..active.min(group.tabs.len()))
            .map(|idx| {
                self.compute_tab_width_for_group(group, idx, &descriptions, group_width, font)
            })
            .sum();
        let active_end = active_start
            + if active < group.tabs.len() {
                self.compute_tab_width_for_group(group, active, &descriptions, group_width, font)
            } else {
                0.0
            };
        // Scroll just enough to show the whole active tab.
        let mut offset = manual.unwrap_or(0.0);
        if active_end > offset + group_width {
            offset = active_end - group_width;
        }
        if active_start < offset {
            offset = active_start;
        }
        offset.clamp(0.0, max_scroll)
    }

    /// Manually scroll a group's tab bar horizontally by `delta_px` (positive scrolls right).
    pub fn scroll_tab_bar(
        &mut self,
        group_id: usize,
        delta_px: f32,
        group_width: f32,
        font: &FontMetrics,
    ) -> bool {
        if self.wrap_tabs || !delta_px.is_finite() {
            return false;
        }
        let Some(group) = self.model.group_by_id(group_id) else {
            return false;
        };
        let avail_w = (group_width - self.title_actions_width_for_group(group)).max(0.0);
        let total_w = self.total_tabs_width_for_group(group, avail_w, font);
        let max_scroll = (total_w - avail_w).max(0.0);
        if max_scroll <= 0.0 {
            self.group_tab_scroll.remove(&group_id);
            return false;
        }
        let current = self.tab_scroll_offset(group_id, avail_w, font);
        let next = (current + delta_px).clamp(0.0, max_scroll);
        let active = group.active_tab_index;
        self.group_tab_scroll.insert(group_id, next);
        self.group_tab_scroll_anchor.insert(group_id, active);
        (next - current).abs() > 0.01
    }

    /// Compute the total tab-bar height for a group (single row = 35px; multi-row when `wrap_tabs`).
    pub fn tab_bar_height_for_group(
        &self,
        group_id: usize,
        group_width: f32,
        font: &FontMetrics,
    ) -> f32 {
        if !self.wrap_tabs || !group_width.is_finite() || group_width <= 0.0 {
            return self.tab_row_height;
        }
        let Some(group) = self.model.group_by_id(group_id) else {
            return self.tab_row_height;
        };
        if group.tabs.is_empty() {
            return self.tab_row_height;
        }
        let descriptions = self.compute_group_tab_descriptions(group);
        let row0_limit = (group_width - self.title_actions_width_for_group(group)).max(60.0);
        let other_limit = group_width.max(60.0);
        let mut row = 0usize;
        let mut row_x = 0.0f32;
        for idx in 0..group.tabs.len() {
            let tab_w =
                self.compute_tab_width_for_group(group, idx, &descriptions, row0_limit, font);
            let limit = if row == 0 { row0_limit } else { other_limit };
            if row_x > 0.0 && row_x + tab_w > limit {
                row += 1;
                row_x = tab_w;
            } else {
                row_x += tab_w;
            }
        }
        ((row + 1) as f32) * self.tab_row_height
    }

    pub fn tab_rects_for_group(
        &self,
        group_id: usize,
        group_rect: Rect,
        font: &FontMetrics,
    ) -> Vec<(usize, Rect, f32)> {
        let row_h = self.tab_row_height;
        let Some(group) = self.model.group_by_id(group_id) else {
            return Vec::new();
        };
        let descriptions = self.compute_group_tab_descriptions(group);
        let reserved_w = self.title_actions_width_for_group(group);
        if self.wrap_tabs {
            let row0_limit = (group_rect.width() - reserved_w).max(60.0);
            let other_limit = group_rect.width().max(60.0);
            let mut list = Vec::with_capacity(group.tabs.len());
            let mut row = 0usize;
            let mut row_x = 0.0f32;
            for (idx, tab) in group.tabs.iter().enumerate() {
                let tab_w =
                    self.compute_tab_width_for_group(group, idx, &descriptions, row0_limit, font);
                let limit = if row == 0 { row0_limit } else { other_limit };
                if row_x > 0.0 && row_x + tab_w > limit {
                    row += 1;
                    row_x = 0.0;
                }
                let x = group_rect.min_x() + row_x;
                let y = group_rect.min_y() + (row as f32) * row_h;
                let tab_rect = Rect::from_xywh(x, y, tab_w, row_h);
                let close_x = if tab.is_pinned && self.pinned_tab_sizing == PinnedTabSizing::Compact {
                    x + tab_w - 16.0
                } else {
                    x + tab_w - 22.0
                };
                list.push((idx, tab_rect, close_x));
                row_x += tab_w;
            }
            return list;
        }

        let avail_w = (group_rect.width() - reserved_w).max(0.0);
        let mut cur_x = group_rect.min_x() - self.tab_scroll_offset(group_id, avail_w, font);
        let mut list = Vec::with_capacity(group.tabs.len());
        for (idx, tab) in group.tabs.iter().enumerate() {
            let tab_w = self.compute_tab_width_for_group(group, idx, &descriptions, avail_w, font);
            let tab_rect = Rect::from_xywh(cur_x, group_rect.min_y(), tab_w, row_h);
            let close_x = if tab.is_pinned && self.pinned_tab_sizing == PinnedTabSizing::Compact {
                cur_x + tab_w - 16.0
            } else {
                cur_x + tab_w - 22.0
            };
            list.push((idx, tab_rect, close_x));
            cur_x += tab_w;
        }
        list
    }

    pub fn tab_bar_contains(&self, bounds: Rect, pos: Point) -> bool {
        let font = self.last_ui_font.read().clone();
        self.model
            .compute_group_rects(bounds)
            .into_iter()
            .any(|(gid, rect)| {
                let h = self.tab_bar_height_for_group(gid, rect.width(), &font);
                rect.contains(pos) && pos.y < rect.min_y() + h
            })
    }

    fn tab_hit_test(&self, bounds: Rect, pos: Point) -> Option<(usize, usize, bool)> {
        if !bounds.is_finite_positive() || !bounds.contains(pos) {
            return None;
        }
        let font = self.last_ui_font.read().clone();
        let (group_id, group_rect) = self
            .model
            .compute_group_rects(bounds)
            .into_iter()
            .find(|(_, rect)| rect.contains(pos))?;
        let tab_bar_h = self.tab_bar_height_for_group(group_id, group_rect.width(), &font);
        if pos.y >= group_rect.min_y() + tab_bar_h {
            return None;
        }
        let group = self.model.group_by_id(group_id)?;
        if group.tabs.is_empty() {
            return None;
        }
        let (split, more) = title_action_rects(group_rect, self.tab_row_height);
        if split.contains(pos) || more.contains(pos) {
            return None;
        }
        if self
            .lock_badge_rect_for_group(group_id, group_rect)
            .is_some_and(|r| r.contains(pos))
        {
            return None;
        }
        if !self.wrap_tabs {
            let reserved_w = self.title_actions_width_for_group(group);
            let strip_max_x = (group_rect.max_x() - reserved_w).max(group_rect.min_x());
            if pos.x >= strip_max_x {
                return None;
            }
        }
        self.tab_rects_for_group(group_id, group_rect, &font)
            .into_iter()
            .find(|(_, rect, _)| rect.contains(pos))
            .map(|(index, _, close_min_x)| (group_id, index, pos.x >= close_min_x))
    }

    /// Returns `(group_id, tab_index)` for the visible tab at `pos`, excluding title action,
    /// lock badge, and tab-scroll buttons.
    pub fn tab_at_point(&self, bounds: Rect, pos: Point) -> Option<(usize, usize)> {
        self.tab_hit_test(bounds, pos).map(|(gid, idx, _)| (gid, idx))
    }

    /// Returns `(group_id, tab_index)` when `pos` lies inside a visible tab's trailing close/pin button.
    pub fn tab_close_at_point(&self, bounds: Rect, pos: Point) -> Option<(usize, usize)> {
        self.tab_hit_test(bounds, pos)
            .and_then(|(gid, idx, over_close)| over_close.then_some((gid, idx)))
    }

    /// Whether any tab or tab close/unpin button is currently hovered.
    pub fn has_hover(&self) -> bool {
        self.hovered_tab.is_some() || self.hovered_close_button.is_some()
    }

    /// Clear tab and close-button hover state (call when the pointer leaves `editor_area`).
    /// Returns `true` if hover state changed.
    pub fn clear_hover(&mut self) -> bool {
        let changed = self.hovered_tab.is_some() || self.hovered_close_button.is_some();
        self.hovered_tab = None;
        self.hovered_close_button = None;
        changed
    }

    /// Update `hovered_tab` and `hovered_close_button` for pointer position `pos` within `bounds`.
    /// Returns `true` if either hover target changed.
    pub fn update_tab_hover(&mut self, bounds: Rect, pos: Point) -> bool {
        let (next_tab, next_close) = match self.tab_hit_test(bounds, pos) {
            Some((gid, idx, true)) => (Some((gid, idx)), Some((gid, idx))),
            Some((gid, idx, false)) => (Some((gid, idx)), None),
            None => (None, None),
        };
        let changed = self.hovered_tab != next_tab || self.hovered_close_button != next_close;
        self.hovered_tab = next_tab;
        self.hovered_close_button = next_close;
        changed
    }

    /// Consume and return the tab targeted by the most recent tab right-click, if still valid.
    pub fn take_context_menu_tab(&mut self) -> Option<(usize, usize)> {
        let target = self.context_menu_tab.take()?;
        self.model.resolve_target_tab(Some(target))
    }

    /// Clear any recorded tab context-menu target (call when dismissing `editor/title/context`).
    pub fn clear_context_menu_tab(&mut self) {
        self.context_menu_tab = None;
    }

    /// Resolve an explicit `(group_id, tab_index)` target, or fall back to the active tab.
    /// Does not implicitly read `context_menu_tab` so keyboard shortcuts cannot pick up a
    /// target left behind by an Escape-dismissed menu; pass `take_context_menu_tab()` when
    /// dispatching from `editor/title/context`.
    pub fn resolve_target_tab(&self, target: Option<(usize, usize)>) -> Option<(usize, usize)> {
        self.model.resolve_target_tab(target)
    }

    pub fn tab_ref(&self, group_id: usize, index: usize) -> Option<&EditorTab> {
        self.model.group_by_id(group_id)?.tabs.get(index)
    }

    pub fn tab_is_pinned(&self, target: Option<(usize, usize)>) -> bool {
        self.resolve_target_tab(target)
            .and_then(|(gid, idx)| self.tab_ref(gid, idx))
            .is_some_and(|t| t.is_pinned)
    }

    pub fn tab_is_preview(&self, target: Option<(usize, usize)>) -> bool {
        self.resolve_target_tab(target)
            .and_then(|(gid, idx)| self.tab_ref(gid, idx))
            .is_some_and(|t| t.is_preview)
    }

    /// Resolve the local file system path for `(group_id, index)`, checking URI first and falling
    /// back to live editor or notebook document paths.
    pub fn tab_path(&self, group_id: usize, index: usize) -> Option<PathBuf> {
        let uri = &self.tab_ref(group_id, index)?.uri;
        if let Some(path) = uri_to_local_path(uri) {
            return Some(path);
        }
        self.editor_for_group(group_id, uri)
            .or_else(|| self.any_editor_for_uri(uri))
            .and_then(|e| e.document.as_ref())
            .and_then(|d| d.read().path.clone())
            .or_else(|| self.notebooks.get(uri).and_then(|n| n.document.path.clone()))
    }

    /// File system path for `target`, or the active tab when `target` is `None`.
    pub fn active_or_target_tab_path(&self, target: Option<(usize, usize)>) -> Option<PathBuf> {
        let (gid, idx) = self.resolve_target_tab(target)?;
        self.tab_path(gid, idx)
    }

    fn invalidate_tab_pointers_for_group(&mut self, group_id: usize) {
        if self.hovered_tab.is_some_and(|(g, _)| g == group_id) {
            self.hovered_tab = None;
        }
        if self.hovered_close_button.is_some_and(|(g, _)| g == group_id) {
            self.hovered_close_button = None;
        }
        if self.context_menu_tab.is_some_and(|(g, _)| g == group_id) {
            self.context_menu_tab = None;
        }
    }

    fn effective_grid_bounds(&self) -> Rect {
        let cached = *self.last_bounds.read();
        if cached.is_finite_positive() {
            cached
        } else {
            normalized_grid_bounds()
        }
    }

    fn ensure_group_breadcrumbs(&mut self, group_id: usize) {
        let icons = self.file_icons.clone();
        self.group_breadcrumbs.entry(group_id).or_insert_with(|| {
            let mut bar = BreadcrumbsBar::new();
            bar.file_icons = icons;
            bar
        });
    }

    pub fn cursor_shape_at(&self, pos: Point, bounds: Rect) -> CursorShape {
        if !bounds.is_finite_positive() {
            return CursorShape::Default;
        }
        if self.active_tab_drag.as_ref().is_some_and(|d| d.active) {
            return CursorShape::Grab;
        }
        let sashes = self.model.compute_sashes(bounds);
        if let Some((path, _)) = &self.active_sash_drag {
            if let Some(sash) = sashes.iter().find(|s| &s.split_path == path) {
                return match sash.direction {
                    SplitDirection::Horizontal => CursorShape::ColResize,
                    SplitDirection::Vertical => CursorShape::RowResize,
                };
            }
        }
        for sash in &sashes {
            if sash.rect.contains(pos) {
                return match sash.direction {
                    SplitDirection::Horizontal => CursorShape::ColResize,
                    SplitDirection::Vertical => CursorShape::RowResize,
                };
            }
        }
        if !bounds.contains(pos) {
            return CursorShape::Default;
        }
        let font = self.last_ui_font.read().clone();
        if let Some((gid, _, bc_rect)) = self.active_breadcrumb_picker_group(bounds) {
            let bc_bar = self
                .group_breadcrumbs
                .get(&gid)
                .unwrap_or(&self.breadcrumbs);
            if bc_bar.cursor_shape_at_with_overlay(pos, bc_rect, bounds) == CursorShape::Pointer {
                return CursorShape::Pointer;
            }
        }
        for (group_id, group_rect) in self.model.compute_group_rects(bounds) {
            if !group_rect.contains(pos) {
                continue;
            }
            let tab_bar_h = self.tab_bar_height_for_group(group_id, group_rect.width(), &font);
            if pos.y < group_rect.min_y() + tab_bar_h {
                let tab_rects = self.tab_rects_for_group(group_id, group_rect, &font);
                if tab_rects.iter().any(|(_, r, _)| r.contains(pos)) {
                    return CursorShape::Pointer;
                }
                return CursorShape::Default;
            }
            if self
                .breadcrumbs_rect_for_group(group_id, group_rect)
                .is_some_and(|r| r.contains(pos))
            {
                return CursorShape::Pointer;
            }
            let content_rect = self.content_rect_for_group(group_id, group_rect);
            if content_rect.contains(pos) {
                if let Some(tab) = self
                    .model
                    .group_by_id(group_id)
                    .and_then(|g| g.active_tab())
                {
                    if let Some(split) = self
                        .split_in_group
                        .get(&group_id)
                        .filter(|s| s.uri == tab.uri)
                    {
                        let (left_r, div_r, right_r) =
                            SplitInGroupPane::pane_rects(content_rect, split.ratio);
                        if div_r.contains(pos) {
                            return CursorShape::ColResize;
                        }
                        if right_r.contains(pos) {
                            return split.secondary_editor.cursor_shape_at_point(pos, right_r);
                        }
                        if left_r.contains(pos) {
                            if let Some(editor) = self.editor_for_group(group_id, &tab.uri) {
                                return editor.cursor_shape_at_point(pos, left_r);
                            }
                        }
                    }
                    if self.diff_editors.contains_key(&tab.uri)
                        || self.merge_editors.contains_key(&tab.uri)
                    {
                        return CursorShape::Text;
                    }
                    if let Some(sv) = self.settings_views.get(&tab.uri) {
                        return sv.cursor_shape_at(pos, content_rect);
                    }
                    if let Some(detail) = self.extension_detail_views.get(&tab.uri) {
                        return detail.cursor_shape_at(pos);
                    }
                    if let Some(preview) = self.markdown_previews.get(&tab.uri) {
                        return preview.cursor_shape_at(pos);
                    }
                    if let Some(welcome) = self.welcome_views.get(&tab.uri) {
                        return welcome.cursor_shape_at(pos);
                    }
                    if let Some(editor) = self.editor_for_group(group_id, &tab.uri) {
                        return editor.cursor_shape_at_point(pos, content_rect);
                    }
                }
            }
            return CursorShape::Default;
        }
        CursorShape::Default
    }

    pub fn move_tab_to_group(
        &mut self,
        from_group: usize,
        from_index: usize,
        to_group: usize,
    ) -> bool {
        if from_group == to_group {
            return false;
        }
        if self.model.group_by_id(to_group).is_none() {
            return false;
        }
        let Some(tab) = (if let Some(src) = self.model.group_by_id_mut(from_group) {
            if from_index < src.tabs.len() {
                let removed = src.tabs.remove(from_index);
                if src.tabs.is_empty() {
                    src.active_tab_index = None;
                } else if let Some(active) = src.active_tab_index {
                    if active >= src.tabs.len() {
                        src.active_tab_index = Some(src.tabs.len() - 1);
                    } else if active > from_index {
                        src.active_tab_index = Some(active - 1);
                    }
                }
                src.record_active_mru();
                Some(removed)
            } else {
                None
            }
        } else {
            None
        }) else {
            return false;
        };

        let target_already_has_uri = self
            .model
            .group_by_id(to_group)
            .is_some_and(|g| g.tabs.iter().any(|t| t.uri == tab.uri));

        if !target_already_has_uri {
            if self.primary_editor_group.get(&tab.uri) == Some(&from_group) {
                self.primary_editor_group.insert(tab.uri.clone(), to_group);
            } else if let Some(ed) = self.split_editors.remove(&(from_group, tab.uri.clone())) {
                self.split_editors.entry((to_group, tab.uri.clone())).or_insert(ed);
            }
            if self.primary_webview_group.get(&tab.uri) == Some(&from_group) {
                self.primary_webview_group.insert(tab.uri.clone(), to_group);
            } else if let Some(wv) = self.split_webviews.remove(&(from_group, tab.uri.clone())) {
                self.split_webviews.entry((to_group, tab.uri.clone())).or_insert(wv);
            }
        }

        if let Some(dst) = self.model.group_by_id_mut(to_group) {
            if let Some(existing_idx) = dst.tabs.iter().position(|t| t.uri == tab.uri) {
                dst.tabs[existing_idx].is_preview = false;
                let final_idx = if tab.is_pinned && !dst.tabs[existing_idx].is_pinned {
                    dst.pin_tab(existing_idx).unwrap_or(existing_idx)
                } else {
                    existing_idx
                };
                dst.select_single_tab(final_idx);
            } else if tab.is_pinned {
                let insert_idx = dst.pinned_count();
                dst.tabs.insert(insert_idx, tab);
                dst.select_single_tab(insert_idx);
            } else {
                dst.tabs.push(tab);
                let new_idx = dst.tabs.len() - 1;
                dst.select_single_tab(new_idx);
            }
        }

        self.invalidate_tab_pointers_for_group(from_group);
        self.invalidate_tab_pointers_for_group(to_group);

        let src_empty = self
            .model
            .group_by_id(from_group)
            .is_some_and(|g| g.tabs.is_empty());
        if src_empty && self.model.groups.len() > 1 && self.model.close_group(from_group) {
            self.active_sash_drag = None;
            self.last_action = Some(EditorAreaAction::GroupClosed(from_group));
        }

        self.focus_group(to_group);
        self.retain_open_resources();
        self.sync_editor_focus();
        self.sync_breadcrumbs(None);
        true
    }

    pub fn resolve_tab_drop_target(&self, bounds: Rect, pos: Point) -> Option<TabDropZone> {
        let font = self.last_ui_font.read().clone();
        let src_gid = self.active_tab_drag.as_ref().map(|d| d.source_group_id);
        for (gid, rect) in self.model.compute_group_rects(bounds) {
            if !rect.contains(pos) {
                continue;
            }
            if pos.y < rect.min_y() + self.tab_row_height {
                let tabs_len = self.model.group_by_id(gid).map_or(0, |g| g.tabs.len());
                if tabs_len == 0 {
                    return Some(TabDropZone::MoveToGroup(gid));
                }
                let tab_rects = self.tab_rects_for_group(gid, rect, &font);
                for (idx, tr, _) in &tab_rects {
                    if pos.x < tr.min_x() + tr.width() * 0.5 || tr.contains(pos) {
                        return Some(TabDropZone::ReorderTab {
                            group_id: gid,
                            target_index: *idx,
                        });
                    }
                }
                if src_gid == Some(gid) {
                    return Some(TabDropZone::ReorderTab {
                        group_id: gid,
                        target_index: tabs_len.saturating_sub(1),
                    });
                }
                return Some(TabDropZone::MoveToGroup(gid));
            }
            let rel_x = (pos.x - rect.min_x()) / rect.width().max(1.0);
            let rel_y = (pos.y - rect.min_y()) / rect.height().max(1.0);
            let can_split = src_gid != Some(gid)
                || self.model.group_by_id(gid).is_some_and(|g| g.tabs.len() > 1);
            if can_split {
                if rel_x < 0.25 {
                    return Some(TabDropZone::SplitGroup {
                        group_id: gid,
                        direction: SplitDirection::Horizontal,
                        insert_before: true,
                    });
                } else if rel_x > 0.75 {
                    return Some(TabDropZone::SplitGroup {
                        group_id: gid,
                        direction: SplitDirection::Horizontal,
                        insert_before: false,
                    });
                } else if rel_y < 0.25 {
                    return Some(TabDropZone::SplitGroup {
                        group_id: gid,
                        direction: SplitDirection::Vertical,
                        insert_before: true,
                    });
                } else if rel_y > 0.75 {
                    return Some(TabDropZone::SplitGroup {
                        group_id: gid,
                        direction: SplitDirection::Vertical,
                        insert_before: false,
                    });
                }
            }
            return Some(TabDropZone::MoveToGroup(gid));
        }
        None
    }

    pub fn webview_for_group(&self, group_id: usize, uri: &str) -> Option<&WebviewEditorView> {
        if let Some(&primary_gid) = self.primary_webview_group.get(uri) {
            if primary_gid == group_id {
                self.webviews.get(uri)
            } else {
                self.split_webviews.get(&(group_id, uri.to_string()))
            }
        } else {
            self.split_webviews
                .get(&(group_id, uri.to_string()))
                .or_else(|| self.webviews.get(uri))
        }
    }

    pub fn webview_for_group_mut(
        &mut self,
        group_id: usize,
        uri: &str,
    ) -> Option<&mut WebviewEditorView> {
        if let Some(&primary_gid) = self.primary_webview_group.get(uri) {
            if primary_gid == group_id {
                self.webviews.get_mut(uri)
            } else {
                self.split_webviews.get_mut(&(group_id, uri.to_string()))
            }
        } else if self.split_webviews.contains_key(&(group_id, uri.to_string())) {
            self.split_webviews.get_mut(&(group_id, uri.to_string()))
        } else {
            self.webviews.get_mut(uri)
        }
    }

    pub fn any_webview_for_uri(&self, uri: &str) -> Option<&WebviewEditorView> {
        self.webviews.get(uri).or_else(|| {
            self.split_webviews
                .iter()
                .find(|((_, u), _)| u == uri)
                .map(|(_, wv)| wv)
        })
    }

    pub fn for_each_webview_for_uri_mut(
        &mut self,
        uri: &str,
        mut f: impl FnMut(&mut WebviewEditorView),
    ) {
        if let Some(wv) = self.webviews.get_mut(uri) {
            f(wv);
        }
        for ((_, u), wv) in &mut self.split_webviews {
            if u == uri {
                f(wv);
            }
        }
    }

    pub fn sync_editor_focus(&mut self) {
        let active_gid = self.model.active_group_id();
        let active_uri = self
            .model
            .current_group_ref()
            .active_tab()
            .map(|t| t.uri.clone());

        for (uri, ed) in &mut self.editors {
            let primary_gid = self.primary_editor_group.get(uri).copied().unwrap_or(active_gid);
            ed.is_focused = primary_gid == active_gid && active_uri.as_deref() == Some(uri.as_str());
        }
        for ((gid, uri), ed) in &mut self.split_editors {
            ed.is_focused = *gid == active_gid && active_uri.as_deref() == Some(uri.as_str());
        }
    }

    pub fn breadcrumbs_rect_for_group(&self, group_id: usize, bounds: Rect) -> Option<Rect> {
        let font = self.last_ui_font.read().clone();
        let tab_bar_h = self.tab_bar_height_for_group(group_id, bounds.width(), &font);
        // VS Code shows no breadcrumbs above the extension page or the Settings editor.
        let has_active_tab = self
            .model
            .group_by_id(group_id)
            .and_then(|g| g.active_tab())
            .is_some_and(|t| {
                !t.uri.starts_with("extension-detail:") && t.uri != SETTINGS_EDITOR_URI
            });
        if !bounds.is_finite_positive()
            || !(bounds.min_y() + tab_bar_h).is_finite()
            || !self.breadcrumbs_enabled
            || !has_active_tab
            || bounds.height() <= tab_bar_h
        {
            return None;
        }
        let bc_h = (bounds.height() - tab_bar_h).clamp(0.0, 22.0);
        if bc_h <= 0.0 {
            return None;
        }
        let rect = Rect::from_xywh(
            bounds.min_x(),
            bounds.min_y() + tab_bar_h,
            bounds.width(),
            bc_h,
        );
        if rect.is_finite_positive() {
            Some(rect)
        } else {
            None
        }
    }

    pub fn content_rect_for_group(&self, group_id: usize, bounds: Rect) -> Rect {
        if !bounds.is_finite() {
            return Rect::zero();
        }
        let font = self.last_ui_font.read().clone();
        let tab_bar_h = self.tab_bar_height_for_group(group_id, bounds.width(), &font);
        let bc_h = self
            .breadcrumbs_rect_for_group(group_id, bounds)
            .map_or(0.0, |r| r.height());
        let top_offset = tab_bar_h + bc_h;
        let rect = Rect::from_xywh(
            bounds.min_x(),
            bounds.min_y() + top_offset,
            bounds.width(),
            (bounds.height() - top_offset).max(0.0),
        );
        if rect.is_finite() {
            rect
        } else {
            Rect::zero()
        }
    }

    pub fn breadcrumbs_rect(&self, bounds: Rect) -> Option<Rect> {
        self.breadcrumbs_rect_for_group(self.model.active_group_id(), bounds)
    }

    pub fn content_rect(&self, bounds: Rect) -> Rect {
        self.content_rect_for_group(self.model.active_group_id(), bounds)
    }

    /// Synchronizes visibility, bounds, and OS focus of all editor-area WebViews against
    /// active group tabs, drag state, and modal overlays. Returns `true` if any webview took focus.
    pub fn sync_webview_presentation(
        &mut self,
        editor_bounds: Rect,
        allow_visible: bool,
        allow_focus: bool,
        force_bounds: bool,
    ) -> bool {
        let group_rects = if editor_bounds.is_finite_positive() {
            self.model.compute_group_rects(editor_bounds)
        } else {
            Vec::new()
        };
        let active_gid = self.model.active_group_id();
        let mut visible_primary: HashMap<String, (Rect, bool)> = HashMap::new();
        let mut visible_split: HashMap<(usize, String), (Rect, bool)> = HashMap::new();

        if allow_visible && !self.active_tab_drag.as_ref().is_some_and(|d| d.active) {
            for (gid, grect) in group_rects {
                let Some(uri) = self
                    .model
                    .group_by_id(gid)
                    .and_then(|g| g.active_tab())
                    .map(|t| t.uri.clone())
                else {
                    continue;
                };
                if self.webview_for_group(gid, &uri).is_none() {
                    continue;
                }
                let content_rect = self.content_rect_for_group(gid, grect);
                if !content_rect.is_finite_positive() {
                    continue;
                }
                let should_focus = allow_focus && gid == active_gid;
                let is_primary = self.primary_webview_group.get(&uri).map_or(
                    !self.split_webviews.contains_key(&(gid, uri.clone())),
                    |&pg| pg == gid,
                );
                if is_primary {
                    visible_primary.insert(uri, (content_rect, should_focus));
                } else {
                    visible_split.insert((gid, uri), (content_rect, should_focus));
                }
            }
        }

        let mut any_focused_webview = false;
        for (uri, wv) in &mut self.webviews {
            if let Some(&(rect, should_focus)) = visible_primary.get(uri) {
                if force_bounds {
                    wv.force_sync_backend_bounds(rect);
                } else {
                    wv.sync_backend_bounds(rect);
                }
                wv.set_visible(true);
                wv.set_focused(should_focus);
                if should_focus {
                    any_focused_webview = true;
                }
            } else {
                wv.set_focused(false);
                wv.set_visible(false);
            }
        }
        for (key, wv) in &mut self.split_webviews {
            if let Some(&(rect, should_focus)) = visible_split.get(key) {
                if force_bounds {
                    wv.force_sync_backend_bounds(rect);
                } else {
                    wv.sync_backend_bounds(rect);
                }
                wv.set_visible(true);
                wv.set_focused(should_focus);
                if should_focus {
                    any_focused_webview = true;
                }
            } else {
                wv.set_focused(false);
                wv.set_visible(false);
            }
        }
        any_focused_webview
    }

    pub fn set_minimap_enabled(&mut self, enabled: bool) {
        self.minimap_enabled = enabled;
        self.for_each_editor_mut(|_, editor| {
            editor.set_minimap_enabled(enabled);
        });
    }

    pub fn set_word_wrap(&mut self, mode: WordWrapMode) {
        self.word_wrap_mode = mode;
        self.for_each_editor_mut(|_, editor| {
            editor.set_word_wrap(mode);
        });
    }

    pub fn set_word_wrap_column(&mut self, col: usize) {
        let clamped = col.max(1);
        self.word_wrap_column = clamped;
        self.for_each_editor_mut(|_, editor| {
            editor.set_word_wrap_column(clamped);
        });
    }

    pub fn set_breadcrumbs_enabled(&mut self, enabled: bool) {
        self.breadcrumbs_enabled = enabled;
        if !enabled {
            self.breadcrumbs.close_picker();
            for bar in self.group_breadcrumbs.values_mut() {
                bar.close_picker();
            }
        }
    }

    pub fn sync_breadcrumbs(&mut self, workspace: Option<&Workspace>) {
        if let Some(ws) = workspace {
            self.set_workspace(Some(ws));
        }
        let ws_ref = self.known_workspace.as_ref();
        let active_gid = self.model.active_group_id();

        let group_snapshots: Vec<(usize, Option<(String, String)>)> = self
            .model
            .groups
            .iter()
            .map(|g| {
                (
                    g.id,
                    g.active_tab().map(|t| (t.uri.clone(), t.title.clone())),
                )
            })
            .collect();

        for (gid, tab_info) in group_snapshots {
            let mut bar = self
                .group_breadcrumbs
                .remove(&gid)
                .unwrap_or_default();
            if let Some((uri, title)) = tab_info {
                let editor_ctx = self
                    .editor_for_group(gid, &uri)
                    .map(|ed| (ed.text(), ed.primary_position().line));
                if let Some((ref content, cursor_line)) = editor_ctx {
                    bar.update(&uri, &title, ws_ref, Some((content, cursor_line)));
                    if gid == active_gid {
                        self.breadcrumbs
                            .update(&uri, &title, ws_ref, Some((content, cursor_line)));
                    }
                } else {
                    bar.update(&uri, &title, ws_ref, None);
                    if gid == active_gid {
                        self.breadcrumbs.update(&uri, &title, ws_ref, None);
                    }
                }
            } else {
                bar.clear();
                if gid == active_gid {
                    self.breadcrumbs.clear();
                }
            }
            self.group_breadcrumbs.insert(gid, bar);
        }
    }

    pub fn is_notebook_uri(uri: &str) -> bool {
        uri.split(['?', '#'])
            .next()
            .unwrap_or(uri)
            .to_ascii_lowercase()
            .ends_with(".ipynb")
    }

    pub fn open_notebook(&mut self, uri: &str, title: &str, content: &str, is_preview: bool) {
        let group = self.model.current_group();
        group.open_tab(uri, title, is_preview);

        if !self.notebooks.contains_key(uri) {
            let nb_view = NotebookEditorView::from_ipynb_str(uri, content)
                .with_grammar_registry(self.grammar_registry.clone());
            self.notebooks.insert(uri.to_string(), nb_view);
        }
        self.retain_open_resources();
        self.sync_breadcrumbs(None);
    }

    pub fn sync_dirty_states(&mut self) {
        let mut dirty_uris = HashSet::new();
        // Text editors whose document reports clean, e.g. after undo returned to the
        // saved text. Their tab must lose the unsaved dot too.
        let mut clean_text_uris = HashSet::new();
        for (uri, ed) in &self.editors {
            if ed.is_dirty() {
                dirty_uris.insert(uri.clone());
            } else if ed.document.is_some() {
                clean_text_uris.insert(uri.clone());
            }
        }
        for ((_, uri), ed) in &self.split_editors {
            if ed.is_dirty() {
                dirty_uris.insert(uri.clone());
            } else if ed.document.is_some() {
                clean_text_uris.insert(uri.clone());
            }
        }
        for group in &mut self.model.groups {
            for tab in &mut group.tabs {
                if dirty_uris.contains(&tab.uri) {
                    tab.is_dirty = true;
                    tab.is_preview = false;
                } else if clean_text_uris.contains(&tab.uri) {
                    tab.is_dirty = false;
                } else if let Some(notebook) = self.notebooks.get(&tab.uri) {
                    tab.is_dirty = notebook.document.is_dirty;
                    if tab.is_dirty {
                        tab.is_preview = false;
                    }
                }
            }
        }
    }

    pub fn active_notebook(&self) -> Option<&NotebookEditorView> {
        let uri = self.model.current_group_ref().active_tab()?.uri.clone();
        self.notebooks.get(&uri)
    }

    pub fn active_notebook_mut(&mut self) -> Option<&mut NotebookEditorView> {
        let uri = self.model.current_group().active_tab()?.uri.clone();
        self.notebooks.get_mut(&uri)
    }

    pub fn open_settings(&mut self, config: Option<ConfigurationService>) {
        let uri = "rustcode://settings";
        let group = self.model.current_group();
        group.open_tab(uri, "Settings", false);
        let view = self
            .settings_views
            .entry(uri.to_string())
            .or_default();
        view.state.open();
        if let Some(cfg) = config {
            view.set_config(cfg);
        }
        self.sync_editor_focus();
        self.sync_breadcrumbs(None);
    }

    /// Close the unpinned tabs of the active group that have no unsaved changes.
    pub fn close_saved_editors(&mut self) {
        let group_id = self.model.active_group_id();
        let _ = self.close_saved_editors_in_group(group_id);
    }

    /// Close all unpinned unmodified tabs in `group_id`. Returns the number closed.
    pub fn close_saved_editors_in_group(&mut self, group_id: usize) -> usize {
        let saved: Vec<usize> = self
            .model
            .group_by_id(group_id)
            .map(|group| {
                group
                    .tabs
                    .iter()
                    .enumerate()
                    .filter(|(_, tab)| !tab.is_pinned && !self.is_tab_dirty(tab))
                    .map(|(index, _)| index)
                    .collect()
            })
            .unwrap_or_default();
        let mut closed = 0;
        for index in saved.into_iter().rev() {
            if self.close_tab_in_group(group_id, index) {
                closed += 1;
            }
        }
        closed
    }

    /// Close all unpinned tabs strictly to the right of `target` (or the active tab when `None`).
    /// Callers handling unsaved-change prompts should prefer [`Self::tabs_to_close_right`] routed
    /// through `WorkbenchWindow::close_editors`.
    pub fn close_editors_to_the_right(&mut self, target: Option<(usize, usize)>) -> usize {
        let Some((gid, idx)) = self.resolve_target_tab(target) else {
            return 0;
        };
        self.clear_context_menu_tab();
        self.close_tabs_to_right(gid, idx)
    }

    /// Promote a preview tab (`target`, or the active tab when `None`) to a permanent tab.
    pub fn keep_editor_open(&mut self, target: Option<(usize, usize)>) -> bool {
        let Some((gid, idx)) = self.resolve_target_tab(target) else {
            return false;
        };
        self.clear_context_menu_tab();
        let promoted = self
            .model
            .group_by_id_mut(gid)
            .is_some_and(|g| g.promote_preview_tab(idx));
        if promoted {
            self.last_action = Some(EditorAreaAction::TabPromoted(idx));
        }
        promoted
    }

    /// Pin `target` (or the active tab when `None`).
    pub fn pin_editor(&mut self, target: Option<(usize, usize)>) -> Option<usize> {
        let (gid, idx) = self.resolve_target_tab(target)?;
        self.clear_context_menu_tab();
        self.pin_tab_in_group(gid, idx)
    }

    /// Unpin `target` (or the active tab when `None`).
    pub fn unpin_editor(&mut self, target: Option<(usize, usize)>) -> Option<usize> {
        let (gid, idx) = self.resolve_target_tab(target)?;
        self.clear_context_menu_tab();
        self.unpin_tab_in_group(gid, idx)
    }

    /// Toggle pin state of `target` (or the active tab when `None`).
    pub fn toggle_pin_editor(&mut self, target: Option<(usize, usize)>) -> Option<usize> {
        let (gid, idx) = self.resolve_target_tab(target)?;
        self.clear_context_menu_tab();
        self.toggle_pin_tab_in_group(gid, idx)
    }

    /// Collect `(tabs_to_close, keep_active)` for `Close Others`, skipping pinned tabs.
    pub fn tabs_to_close_other(&self, target: Option<(usize, usize)>) -> CloseTabsPlan {
        let Some((gid, keep_idx)) = self.resolve_target_tab(target) else {
            return (Vec::new(), None);
        };
        let Some(group) = self.model.group_by_id(gid) else {
            return (Vec::new(), None);
        };
        let keep = group.tabs.get(keep_idx).map(|t| (gid, t.uri.clone()));
        let others = group
            .tabs
            .iter()
            .enumerate()
            .filter(|(i, t)| *i != keep_idx && !t.is_pinned)
            .map(|(_, t)| (gid, t.uri.clone()))
            .collect();
        (others, keep)
    }

    /// Collect `(tabs_to_close, keep_active)` for `Close to the Right`, skipping pinned tabs.
    pub fn tabs_to_close_right(&self, target: Option<(usize, usize)>) -> CloseTabsPlan {
        let Some((gid, anchor_idx)) = self.resolve_target_tab(target) else {
            return (Vec::new(), None);
        };
        let Some(group) = self.model.group_by_id(gid) else {
            return (Vec::new(), None);
        };
        let keep = match group.active_tab_index {
            Some(active_idx)
                if active_idx <= anchor_idx
                    || group.tabs.get(active_idx).is_some_and(|t| t.is_pinned) =>
            {
                group.tabs.get(active_idx)
            }
            _ => group.tabs.get(anchor_idx),
        }
        .map(|t| (gid, t.uri.clone()));
        let right = group
            .tabs
            .iter()
            .enumerate()
            .filter(|(i, t)| *i > anchor_idx && !t.is_pinned)
            .map(|(_, t)| (gid, t.uri.clone()))
            .collect();
        (right, keep)
    }

    /// Collect unpinned unmodified `(group_id, uri)` entries in `group_id` (or the active group).
    pub fn tabs_to_close_saved(&self, group_id: Option<usize>) -> Vec<(usize, String)> {
        let gid = group_id.unwrap_or_else(|| self.model.active_group_id());
        self.model
            .group_by_id(gid)
            .map(|group| {
                group
                    .tabs
                    .iter()
                    .filter(|tab| !tab.is_pinned && !self.is_tab_dirty(tab))
                    .map(|tab| (gid, tab.uri.clone()))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Collect all `(group_id, uri)` entries in `group_id` (or the active group).
    pub fn tabs_to_close_in_group(&self, group_id: Option<usize>) -> Vec<(usize, String)> {
        let gid = group_id.unwrap_or_else(|| self.model.active_group_id());
        self.model
            .group_by_id(gid)
            .map(|group| {
                group
                    .tabs
                    .iter()
                    .map(|tab| (gid, tab.uri.clone()))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Pin a tab in `group_id` (moves to pinned left zone and promotes out of preview).
    pub fn pin_tab_in_group(&mut self, group_id: usize, index: usize) -> Option<usize> {
        let new_idx = self.model.group_by_id_mut(group_id)?.pin_tab(index)?;
        self.invalidate_tab_pointers_for_group(group_id);
        self.last_action = Some(EditorAreaAction::TabPinChanged {
            group_id,
            index: new_idx,
            pinned: true,
        });
        self.sync_editor_focus();
        self.sync_breadcrumbs(None);
        Some(new_idx)
    }

    /// Unpin a tab in `group_id` (moves to start of unpinned zone).
    pub fn unpin_tab_in_group(&mut self, group_id: usize, index: usize) -> Option<usize> {
        let new_idx = self.model.group_by_id_mut(group_id)?.unpin_tab(index)?;
        self.invalidate_tab_pointers_for_group(group_id);
        self.last_action = Some(EditorAreaAction::TabPinChanged {
            group_id,
            index: new_idx,
            pinned: false,
        });
        self.sync_editor_focus();
        self.sync_breadcrumbs(None);
        Some(new_idx)
    }

    pub fn toggle_pin_tab_in_group(&mut self, group_id: usize, index: usize) -> Option<usize> {
        let pinned = self
            .model
            .group_by_id(group_id)?
            .tabs
            .get(index)?
            .is_pinned;
        if pinned {
            self.unpin_tab_in_group(group_id, index)
        } else {
            self.pin_tab_in_group(group_id, index)
        }
    }

    pub fn toggle_pin_active_tab(&mut self) -> Option<usize> {
        let gid = self.model.active_group_id();
        let idx = self.model.group_by_id(gid)?.active_tab_index?;
        self.toggle_pin_tab_in_group(gid, idx)
    }

    /// Close all unpinned tabs in `group_id` except `keep_index` (skips pinned tabs!).
    pub fn close_other_tabs(&mut self, group_id: usize, keep_index: usize) -> usize {
        let indices: Vec<usize> = self
            .model
            .group_by_id(group_id)
            .map(|g| {
                g.tabs
                    .iter()
                    .enumerate()
                    .filter(|(i, t)| *i != keep_index && !t.is_pinned)
                    .map(|(i, _)| i)
                    .collect()
            })
            .unwrap_or_default();
        let mut closed = 0;
        for idx in indices.into_iter().rev() {
            if self.close_tab_in_group(group_id, idx) {
                closed += 1;
            }
        }
        closed
    }

    /// Close all unpinned tabs to the right of `index` in `group_id`.
    pub fn close_tabs_to_right(&mut self, group_id: usize, index: usize) -> usize {
        let indices: Vec<usize> = self
            .model
            .group_by_id(group_id)
            .map(|g| {
                g.tabs
                    .iter()
                    .enumerate()
                    .filter(|(i, t)| *i > index && !t.is_pinned)
                    .map(|(i, _)| i)
                    .collect()
            })
            .unwrap_or_default();
        let mut closed = 0;
        for idx in indices.into_iter().rev() {
            if self.close_tab_in_group(group_id, idx) {
                closed += 1;
            }
        }
        closed
    }

    /// Bulk close all currently multi-selected tabs in `group_id`.
    pub fn close_selected_tabs(&mut self, group_id: usize) -> usize {
        let indices = self
            .model
            .group_by_id(group_id)
            .map(|g| g.selected_tab_indices())
            .unwrap_or_default();
        let mut closed = 0;
        for idx in indices.into_iter().rev() {
            if self.close_tab_in_group(group_id, idx) {
                closed += 1;
            }
        }
        closed
    }

    /// Bulk pin all currently multi-selected tabs in `group_id`.
    pub fn pin_selected_tabs(&mut self, group_id: usize) -> usize {
        let uris: Vec<String> = self
            .model
            .group_by_id(group_id)
            .map(|g| {
                g.selected_tab_indices()
                    .into_iter()
                    .filter_map(|i| g.tabs.get(i).map(|t| t.uri.clone()))
                    .collect()
            })
            .unwrap_or_default();
        let mut pinned = 0;
        for uri in uris {
            let idx = self
                .model
                .group_by_id(group_id)
                .and_then(|g| g.tabs.iter().position(|t| t.uri == uri));
            if let Some(i) = idx {
                if self.pin_tab_in_group(group_id, i).is_some() {
                    pinned += 1;
                }
            }
        }
        pinned
    }

    /// Bulk unpin all currently multi-selected tabs in `group_id`.
    pub fn unpin_selected_tabs(&mut self, group_id: usize) -> usize {
        let uris: Vec<String> = self
            .model
            .group_by_id(group_id)
            .map(|g| {
                g.selected_tab_indices()
                    .into_iter()
                    .filter_map(|i| g.tabs.get(i).map(|t| t.uri.clone()))
                    .collect()
            })
            .unwrap_or_default();
        let mut unpinned = 0;
        for uri in uris {
            let idx = self
                .model
                .group_by_id(group_id)
                .and_then(|g| g.tabs.iter().position(|t| t.uri == uri));
            if let Some(i) = idx {
                if self.unpin_tab_in_group(group_id, i).is_some() {
                    unpinned += 1;
                }
            }
        }
        unpinned
    }

    /// Bulk move all multi-selected tabs from `from_group` to `to_group`.
    pub fn move_selected_tabs_to_group(&mut self, from_group: usize, to_group: usize) -> usize {
        if from_group == to_group {
            return 0;
        }
        let uris: Vec<String> = self
            .model
            .group_by_id(from_group)
            .map(|g| {
                g.selected_tab_indices()
                    .into_iter()
                    .filter_map(|i| g.tabs.get(i).map(|t| t.uri.clone()))
                    .collect()
            })
            .unwrap_or_default();
        let mut moved = 0;
        for uri in uris {
            let idx = self
                .model
                .group_by_id(from_group)
                .and_then(|g| g.tabs.iter().position(|t| t.uri == uri));
            if let Some(i) = idx {
                if self.move_tab_to_group(from_group, i, to_group) {
                    moved += 1;
                }
            }
        }
        moved
    }

    pub fn lock_group(&mut self, group_id: usize) -> bool {
        if self.model.lock_group(group_id) {
            self.last_action = Some(EditorAreaAction::GroupLockChanged {
                group_id,
                locked: true,
            });
            true
        } else {
            false
        }
    }

    pub fn unlock_group(&mut self, group_id: usize) -> bool {
        if self.model.unlock_group(group_id) {
            self.last_action = Some(EditorAreaAction::GroupLockChanged {
                group_id,
                locked: false,
            });
            true
        } else {
            false
        }
    }

    pub fn toggle_group_lock(&mut self, group_id: usize) -> Option<bool> {
        let locked = self.model.toggle_group_lock(group_id)?;
        self.last_action = Some(EditorAreaAction::GroupLockChanged { group_id, locked });
        Some(locked)
    }

    pub fn is_group_locked(&self, group_id: usize) -> bool {
        self.model.is_group_locked(group_id)
    }

    /// Toggle Split-in-Group (`workbench.action.splitEditorInGroup`) for `group_id`.
    /// When enabled, shows two independent side-by-side editor panes sharing the same
    /// underlying `TextDocument` inside the single group.
    pub fn toggle_split_in_group(&mut self, group_id: usize) -> bool {
        let Some(uri) = self
            .model
            .group_by_id(group_id)
            .and_then(|g| g.active_tab())
            .map(|t| t.uri.clone())
        else {
            self.split_in_group.remove(&group_id);
            return false;
        };

        if self
            .split_in_group
            .get(&group_id)
            .is_some_and(|s| s.uri == uri)
        {
            self.split_in_group.remove(&group_id);
            self.last_action = Some(EditorAreaAction::SplitInGroupToggled {
                group_id,
                active: false,
            });
            return false;
        }

        let Some(primary) = self.editor_for_group(group_id, &uri) else {
            return false;
        };
        let mut secondary = if let Some(doc) = primary.document.clone() {
            let (buf, lang_id) = {
                let d = doc.read();
                (d.buffer.clone(), d.language_id.clone())
            };
            let mut v = EditorView::new(buf)
                .with_document(doc)
                .with_minimap(self.minimap_enabled)
                .with_word_wrap(self.word_wrap_mode)
                .with_word_wrap_column(self.word_wrap_column);
            let theme = self.color_theme.clone();
            v.set_language(&lang_id, theme, &self.grammar_registry);
            if let Some(cfg) = self.language_configs.get(&lang_id).cloned() {
                v.set_language_config(Some(cfg));
            }
            v
        } else {
            EditorView::from_str(&primary.text())
                .with_minimap(self.minimap_enabled)
                .with_word_wrap(self.word_wrap_mode)
                .with_word_wrap_column(self.word_wrap_column)
        };
        secondary.scroll_top = primary.scroll_top;
        secondary.scroll_left = primary.scroll_left;
        secondary.set_primary_position(primary.primary_position());
        if !primary.diagnostics.is_empty() {
            secondary.set_diagnostics(primary.diagnostics.clone());
        }

        self.split_in_group.insert(
            group_id,
            SplitInGroupPane {
                uri,
                ratio: 0.5,
                focused_pane: 0,
                secondary_editor: secondary,
            },
        );
        self.last_action = Some(EditorAreaAction::SplitInGroupToggled {
            group_id,
            active: true,
        });
        true
    }

    pub fn is_split_in_group(&self, group_id: usize) -> bool {
        let active_uri = self
            .model
            .group_by_id(group_id)
            .and_then(|g| g.active_tab())
            .map(|t| t.uri.as_str());
        matches!(
            (self.split_in_group.get(&group_id), active_uri),
            (Some(split), Some(uri)) if split.uri == uri
        )
    }

    /// Build a `Compare Active File with Saved` diff spec from disk vs current live editor buffer.
    pub fn build_compare_with_saved(&self, group_id: usize) -> Result<CompareDiffSpec, String> {
        let tab = self
            .model
            .group_by_id(group_id)
            .and_then(|g| g.active_tab())
            .ok_or_else(|| "No active editor tab".to_string())?;
        if tab.uri.starts_with("untitled:") || !rustcode_platform::is_file_uri(&tab.uri) {
            return Err("Active editor is not backed by a saved file on disk".to_string());
        }
        let editor = self
            .editor_for_group(group_id, &tab.uri)
            .ok_or_else(|| "Active tab is not a text editor".to_string())?;
        let path = rustcode_platform::file_uri_to_path(&tab.uri);
        let saved = std::fs::read_to_string(&path)
            .map_err(|e| format!("Failed to read saved file '{}': {e}", path.display()))?;
        Ok(build_compare_with_saved_spec(
            &tab.uri,
            &tab.title,
            saved,
            editor.text(),
        ))
    }

    /// Open a diff editor comparing the active file on disk (Saved) against its live buffer.
    pub fn compare_active_with_saved(&mut self) -> Result<String, String> {
        let gid = self.model.active_group_id();
        let spec = self.build_compare_with_saved(gid)?;
        let uri = spec.uri.clone();
        self.open_diff(&spec.uri, &spec.title, &spec.original, &spec.modified);
        Ok(uri)
    }

    /// Build a `Compare Active File with Clipboard` diff spec from `clipboard_text` vs live buffer.
    pub fn build_compare_with_clipboard(
        &self,
        group_id: usize,
        clipboard_text: &str,
    ) -> Result<CompareDiffSpec, String> {
        let tab = self
            .model
            .group_by_id(group_id)
            .and_then(|g| g.active_tab())
            .ok_or_else(|| "No active editor tab".to_string())?;
        let editor = self
            .editor_for_group(group_id, &tab.uri)
            .ok_or_else(|| "Active tab is not a text editor".to_string())?;
        Ok(build_compare_with_clipboard_spec(
            &tab.uri,
            &tab.title,
            clipboard_text,
            editor.text(),
        ))
    }

    /// Open a diff editor comparing `clipboard_text` against the active editor buffer.
    pub fn compare_active_with_clipboard(&mut self, clipboard_text: &str) -> Result<String, String> {
        let gid = self.model.active_group_id();
        let spec = self.build_compare_with_clipboard(gid, clipboard_text)?;
        let uri = spec.uri.clone();
        self.open_diff(&spec.uri, &spec.title, &spec.original, &spec.modified);
        Ok(uri)
    }

    fn capture_closed_editor_state(&self, group_id: usize, index: usize) -> Option<ClosedEditorState> {
        let tab = self.model.group_by_id(group_id)?.tabs.get(index)?;
        let editor = self.editor_for_group(group_id, &tab.uri);
        let (cursor_position, selections, scroll_top, scroll_left, untitled_content, language_id) =
            if let Some(ed) = editor {
                let pos = ed.primary_position();
                let sels: Vec<Selection> = ed.cursor_state.selections.clone();
                let is_untitled = tab.uri.starts_with("untitled:");
                let untitled = is_untitled.then(|| ed.text());
                let lang = ed.document.as_ref().map(|d| d.read().language_id.clone());
                (pos, sels, ed.scroll_top, ed.scroll_left, untitled, lang)
            } else {
                (Position::new(0, 0), Vec::new(), 0.0, 0.0, None, None)
            };

        Some(ClosedEditorState {
            uri: tab.uri.clone(),
            title: tab.title.clone(),
            group_id,
            cursor_position,
            selections,
            scroll_top,
            scroll_left,
            is_pinned: tab.is_pinned,
            is_preview: tab.is_preview,
            untitled_content,
            language_id,
        })
    }

    /// Reopen the most recently closed editor (`Ctrl+Shift+T`), restoring its original group
    /// (when still open), cursor position & multi-cursor selections, scroll offsets, pin state,
    /// and untitled buffer text + language mode.
    pub fn reopen_closed_editor(&mut self) -> Option<ClosedEditorState> {
        let closed = self.closed_editors_stack.pop()?;
        if self.model.group_by_id(closed.group_id).is_some() {
            self.model.focus_group(closed.group_id);
        }
        let target_gid = self.model.active_group_id();
        let content = if let Some(ref untitled) = closed.untitled_content {
            untitled.clone()
        } else if rustcode_platform::is_file_uri(&closed.uri) {
            let path = rustcode_platform::file_uri_to_path(&closed.uri);
            std::fs::read_to_string(&path).unwrap_or_default()
        } else {
            String::new()
        };

        self.open_file(&closed.uri, &closed.title, &content, closed.is_preview);

        // Apply pin state, language mode, cursor/selections, and scroll offsets.
        let actual_gid = self
            .model
            .group_by_id(target_gid)
            .and_then(|g| g.tabs.iter().position(|t| t.uri == closed.uri))
            .map(|_| target_gid)
            .unwrap_or_else(|| self.model.active_group_id());

        if closed.is_pinned {
            if let Some(idx) = self
                .model
                .group_by_id(actual_gid)
                .and_then(|g| g.tabs.iter().position(|t| t.uri == closed.uri))
            {
                self.pin_tab_in_group(actual_gid, idx);
            }
        }

        let lang_opt = closed.language_id.clone();
        let selections = closed.selections.clone();
        let cursor_pos = closed.cursor_position;
        let scroll_top = closed.scroll_top;
        let scroll_left = closed.scroll_left;
        let grammar_registry = Arc::clone(&self.grammar_registry);
        let lang_cfg = lang_opt
            .as_deref()
            .and_then(|id| self.language_configs.get(id).cloned());

        let color_theme = self.color_theme.clone();
        if let Some(editor) = self.editor_for_group_mut(actual_gid, &closed.uri) {
            if let Some(ref lang_id) = lang_opt {
                editor.set_language(lang_id, color_theme, &grammar_registry);
                if let Some(doc) = &editor.document {
                    doc.write().language_id = lang_id.clone();
                }
                if let Some(cfg) = lang_cfg {
                    editor.set_language_config(Some(cfg));
                }
            }
            if !selections.is_empty() {
                let ranges: Vec<(Position, Position)> =
                    selections.iter().map(|s| (s.anchor, s.active)).collect();
                editor.set_selections_ranges(ranges);
            } else {
                editor.set_primary_position(cursor_pos);
            }
            editor.scroll_top = scroll_top;
            editor.scroll_left = scroll_left;
        }
        self.sync_breadcrumbs(None);
        Some(closed)
    }

    /// Tabs of every group, for the explorer's Open Editors section.
    pub fn open_editor_entries(&self) -> Vec<crate::explorer::OpenEditorEntry> {
        let active = self.model.current_group_ref().active_tab().map(|t| &t.uri);
        let mut entries: Vec<crate::explorer::OpenEditorEntry> = Vec::new();
        for tab in self.model.groups.iter().flat_map(|group| &group.tabs) {
            if entries.iter().any(|entry| entry.uri == tab.uri) {
                continue;
            }
            entries.push(crate::explorer::OpenEditorEntry {
                uri: tab.uri.clone(),
                name: tab.title.clone(),
                dirty: tab.is_dirty,
                active: active == Some(&tab.uri),
            });
        }
        entries
    }

    pub fn open_keybindings(&mut self, rows: Vec<KeybindingRow>) {
        let group = self.model.current_group();
        group.open_tab(KEYBINDINGS_URI, "Keyboard Shortcuts", false);
        self.keybindings_views
            .entry(KEYBINDINGS_URI.to_string())
            .or_default()
            .set_rows(rows);
        self.sync_editor_focus();
        self.sync_breadcrumbs(None);
    }

    pub fn open_welcome(&mut self, recent: Vec<std::path::PathBuf>) {
        let group = self.model.current_group();
        group.open_tab(WELCOME_URI, "Welcome", false);
        self.welcome_views
            .insert(WELCOME_URI.to_string(), WelcomeView::new(recent));
        self.sync_editor_focus();
        self.sync_breadcrumbs(None);
    }

    pub fn open_trust_manager(
        &mut self,
        trust_service: WorkspaceTrustService,
        folders: Vec<String>,
    ) {
        let uri = "rustcode://trust";
        let group = self.model.current_group();
        group.open_tab(uri, "Workspace Trust", false);
        let view = self
            .trust_views
            .entry(uri.to_string())
            .or_insert_with(|| TrustManagerView::new(trust_service.clone()));
        view.sync_from_service(trust_service, folders);
        self.sync_editor_focus();
        self.sync_breadcrumbs(None);
    }

    pub fn open_extension_detail(
        &mut self,
        uri: &str,
        title: &str,
        view: ExtensionDetailView,
    ) {
        let group = self.model.current_group();
        group.open_tab(uri, title, false);
        self.extension_detail_views.insert(uri.to_string(), view);
        self.sync_editor_focus();
        self.sync_breadcrumbs(None);
    }

    /// Open `path` in the image preview instead of a text editor.
    pub fn open_image_preview(&mut self, uri: &str, title: &str, path: &Path, is_preview: bool) {
        let gid = self.model.resolve_open_target_group(uri);
        self.group_breadcrumbs.entry(gid).or_default();
        self.model
            .current_group()
            .open_tab(uri, title, is_preview && self.preview_enabled);
        self.image_previews
            .entry(uri.to_string())
            .or_insert_with(|| crate::image_preview::ImagePreview::load(path, title));
        self.retain_open_resources();
        self.sync_editor_focus();
        self.sync_breadcrumbs(None);
    }

    pub fn open_markdown_preview(
        &mut self,
        uri: &str,
        title: &str,
        markdown: &str,
        base_dir: Option<PathBuf>,
        color_theme: Option<ColorTheme>,
        is_preview: bool,
    ) {
        let group = self.model.current_group();
        group.open_tab(uri, title, is_preview && self.preview_enabled);
        let view = MarkdownPreviewView::new(uri, title, markdown)
            .with_base_dir(base_dir)
            .with_color_theme(color_theme);
        self.markdown_previews.insert(uri.to_string(), view);
        self.retain_open_resources();
        self.sync_editor_focus();
        self.sync_breadcrumbs(None);
    }

    /// Propagate an updated resolved [`ColorTheme`] across all editors, notebooks,
    /// Markdown previews, and extension detail views.
    pub fn set_theme_on_all_views(&mut self, theme: &ColorTheme) {
        self.color_theme = theme.clone();
        self.for_each_editor_mut(|_, editor| {
            editor.set_theme(theme.clone());
        });
        for nb in self.notebooks.values_mut() {
            nb.set_theme(theme.clone());
        }
        for preview in self.markdown_previews.values_mut() {
            preview.set_theme(theme.clone());
        }
        for detail in self.extension_detail_views.values_mut() {
            detail.color_theme = Some(theme.clone());
        }
        for welcome in self.welcome_views.values_mut() {
            welcome.set_theme(theme.clone());
        }
    }

    fn clone_tab_view_into_group(&mut self, src_gid: usize, dst_gid: usize, uri: &str) {
        if let Some(primary) = self.editor_for_group(src_gid, uri) {
            let doc_opt = primary.document.clone();
            let diags = primary.diagnostics.clone();
            let mut cloned_view = if let Some(doc) = doc_opt {
                let (buf, lang_id) = {
                    let d = doc.read();
                    (d.buffer.clone(), d.language_id.clone())
                };
                let mut v = EditorView::new(buf)
                    .with_document(doc)
                    .with_minimap(self.minimap_enabled)
                    .with_word_wrap(self.word_wrap_mode)
                    .with_word_wrap_column(self.word_wrap_column);
                let theme = self.color_theme.clone();
                v.set_language(&lang_id, theme, &self.grammar_registry);
                v
            } else {
                let content = primary.text();
                EditorView::from_str(&content)
                    .with_minimap(self.minimap_enabled)
                    .with_word_wrap(self.word_wrap_mode)
                    .with_word_wrap_column(self.word_wrap_column)
            };
            if !diags.is_empty() {
                cloned_view.set_diagnostics(diags);
            }
            self.primary_editor_group
                .entry(uri.to_string())
                .or_insert(src_gid);
            self.split_editors
                .insert((dst_gid, uri.to_string()), cloned_view);
        } else if let Some(primary_wv) = self.webview_for_group(src_gid, uri) {
            let mut cloned_wv = WebviewEditorView::new(
                &primary_wv.id,
                &primary_wv.view_type,
                &primary_wv.title,
                &primary_wv.html,
                primary_wv.options.clone(),
                primary_wv.ext_host_manager.clone(),
            );
            cloned_wv.inbound_messages = primary_wv.inbound_messages.clone();
            cloned_wv.outbound_messages = primary_wv.outbound_messages.clone();
            self.primary_webview_group
                .entry(uri.to_string())
                .or_insert(src_gid);
            self.split_webviews
                .insert((dst_gid, uri.to_string()), cloned_wv);
        }
    }

    pub fn split_active_group(&mut self, direction: SplitDirection) -> usize {
        self.split_active_group_with_order(direction, false)
    }

    pub fn split_active_group_with_order(
        &mut self,
        direction: SplitDirection,
        insert_before: bool,
    ) -> usize {
        let prev_gid = self.model.active_group_id();
        let active_uri = self
            .model
            .current_group_ref()
            .active_tab()
            .map(|t| t.uri.clone());
        let new_gid = self
            .model
            .split_active_group_with_order(direction, insert_before);
        self.ensure_group_breadcrumbs(new_gid);

        if let Some(uri) = active_uri {
            self.clone_tab_view_into_group(prev_gid, new_gid, &uri);
        }

        self.clear_hover();
        self.clear_context_menu_tab();
        self.sync_editor_focus();
        self.sync_breadcrumbs(None);
        self.last_action = Some(EditorAreaAction::GroupSplit {
            group_id: new_gid,
            direction,
        });
        new_gid
    }

    pub fn split_up(&mut self) -> usize {
        self.split_active_group_with_order(SplitDirection::Vertical, true)
    }

    pub fn split_down(&mut self) -> usize {
        self.split_active_group_with_order(SplitDirection::Vertical, false)
    }

    pub fn split_left(&mut self) -> usize {
        self.split_active_group_with_order(SplitDirection::Horizontal, true)
    }

    pub fn split_right(&mut self) -> usize {
        self.split_active_group_with_order(SplitDirection::Horizontal, false)
    }

    /// Split a specific tab (`target`, or the active tab when `None`) into a newly created group
    /// placed in `direction` without altering the source group's active tab.
    pub fn split_tab(
        &mut self,
        target: Option<(usize, usize)>,
        direction: GroupDirection,
    ) -> Option<usize> {
        let (src_gid, src_idx) = self.resolve_target_tab(target)?;
        let mut cloned_tab = self.tab_ref(src_gid, src_idx)?.clone();
        cloned_tab.is_preview = false;
        let uri = cloned_tab.uri.clone();
        let (split_dir, insert_before) = match direction {
            GroupDirection::Left => (SplitDirection::Horizontal, true),
            GroupDirection::Right => (SplitDirection::Horizontal, false),
            GroupDirection::Up => (SplitDirection::Vertical, true),
            GroupDirection::Down => (SplitDirection::Vertical, false),
        };
        let new_gid = self
            .model
            .split_group_empty(src_gid, split_dir, insert_before)?;
        if let Some(dst) = self.model.group_by_id_mut(new_gid) {
            dst.tabs.push(cloned_tab);
            dst.select_single_tab(0);
        }
        let _ = self.model.focus_group(new_gid);
        self.ensure_group_breadcrumbs(new_gid);
        self.clone_tab_view_into_group(src_gid, new_gid, &uri);
        self.clear_hover();
        self.clear_context_menu_tab();
        self.sync_editor_focus();
        self.sync_breadcrumbs(None);
        self.last_action = Some(EditorAreaAction::GroupSplit {
            group_id: new_gid,
            direction: split_dir,
        });
        Some(new_gid)
    }

    /// Merge every group's tabs into the first group (preserving split editor/webview state) and
    /// close the remaining groups. Returns the surviving group ID.
    pub fn join_all_groups(&mut self) -> Option<usize> {
        let order = self.model.group_ids_in_grid_order();
        let first = *order.first()?;
        for group_id in order.into_iter().skip(1) {
            loop {
                let count = self
                    .model
                    .group_by_id(group_id)
                    .map_or(0, |g| g.tabs.len());
                if count == 0 {
                    break;
                }
                if !self.move_tab_to_group(group_id, 0, first) {
                    break;
                }
            }
            if self.model.close_group(group_id) {
                self.active_sash_drag = None;
            }
        }
        self.clear_hover();
        self.clear_context_menu_tab();
        self.retain_open_resources();
        Some(first)
    }

    /// Merge all open editors into the first group and apply a built-in VS Code layout preset.
    pub fn apply_editor_layout(&mut self, preset: EditorLayoutPreset) -> bool {
        let Some(first) = self.join_all_groups() else {
            return false;
        };
        let created = self.model.build_empty_layout_from_single(first, preset);
        for gid in created {
            self.ensure_group_breadcrumbs(gid);
        }
        self.focus_group(first)
    }

    /// Close the active editor group when it is empty and another group exists (`Ctrl+W`).
    pub fn close_active_empty_group(&mut self) -> bool {
        if self.model.groups.len() <= 1 || !self.model.current_group_ref().tabs.is_empty() {
            return false;
        }
        self.close_editors_in_active_group()
    }

    pub fn focus_group(&mut self, group_id: usize) -> bool {
        if self.model.focus_group(group_id) {
            self.sync_editor_focus();
            self.sync_breadcrumbs(None);
            self.last_action = Some(EditorAreaAction::GroupFocused(group_id));
            true
        } else {
            false
        }
    }

    pub fn focus_next_group(&mut self) {
        self.model.focus_next_group();
        let gid = self.model.active_group_id();
        self.sync_editor_focus();
        self.sync_breadcrumbs(None);
        self.last_action = Some(EditorAreaAction::GroupFocused(gid));
    }

    pub fn focus_previous_group(&mut self) {
        self.model.focus_previous_group();
        let gid = self.model.active_group_id();
        self.sync_editor_focus();
        self.sync_breadcrumbs(None);
        self.last_action = Some(EditorAreaAction::GroupFocused(gid));
    }

    /// Focus (or lazily create when `index == group_count`) the 0-based group in grid order.
    pub fn focus_editor_group_at_index(&mut self, index: usize) -> bool {
        let prev_count = self.model.groups.len();
        if self.model.focus_editor_group_at_index(index) {
            let gid = self.model.active_group_id();
            self.ensure_group_breadcrumbs(gid);
            if self.model.groups.len() > prev_count {
                self.clear_hover();
            }
            self.sync_editor_focus();
            self.sync_breadcrumbs(None);
            self.last_action = Some(EditorAreaAction::GroupFocused(gid));
            true
        } else {
            false
        }
    }

    pub fn focus_first_editor_group(&mut self) -> bool {
        self.focus_editor_group_at_index(0)
    }

    pub fn focus_second_editor_group(&mut self) -> bool {
        self.focus_editor_group_at_index(1)
    }

    pub fn focus_last_editor_group(&mut self) -> bool {
        if self.model.focus_last_editor_group() {
            let gid = self.model.active_group_id();
            self.sync_editor_focus();
            self.sync_breadcrumbs(None);
            self.last_action = Some(EditorAreaAction::GroupFocused(gid));
            true
        } else {
            false
        }
    }

    pub fn focus_group_in_direction(&mut self, direction: GroupDirection) -> bool {
        let bounds = self.effective_grid_bounds();
        if self
            .model
            .focus_group_in_direction_with_bounds(direction, bounds)
        {
            let gid = self.model.active_group_id();
            self.sync_editor_focus();
            self.sync_breadcrumbs(None);
            self.last_action = Some(EditorAreaAction::GroupFocused(gid));
            true
        } else {
            false
        }
    }

    pub fn focus_left_group(&mut self) -> bool {
        self.focus_group_in_direction(GroupDirection::Left)
    }

    pub fn focus_right_group(&mut self) -> bool {
        self.focus_group_in_direction(GroupDirection::Right)
    }

    pub fn focus_up_group(&mut self) -> bool {
        self.focus_group_in_direction(GroupDirection::Up)
    }

    pub fn focus_down_group(&mut self) -> bool {
        self.focus_group_in_direction(GroupDirection::Down)
    }

    pub fn is_group_maximized(&self) -> bool {
        self.model.is_group_maximized()
    }

    pub fn maximized_group_id(&self) -> Option<usize> {
        self.model.maximized_group_id()
    }

    /// Toggle maximize on the active editor group (`workbench.action.toggleMaximizeEditorGroup`).
    pub fn toggle_maximize_editor_group(&mut self) -> bool {
        let maximized = self.model.toggle_maximize_editor_group();
        self.active_sash_drag = None;
        self.clear_hover();
        self.sync_editor_focus();
        self.sync_breadcrumbs(None);
        maximized
    }

    /// Equalize widths/heights of all split editor groups (`workbench.action.evenEditorWidths`),
    /// also resetting any active split-in-group ratios to `0.5`.
    pub fn even_editor_widths(&mut self) -> bool {
        let mut changed = self.model.even_editor_widths();
        for split in self.split_in_group.values_mut() {
            if (split.ratio - 0.5).abs() > 1e-5 {
                split.ratio = 0.5;
                changed = true;
            }
        }
        if changed {
            self.active_sash_drag = None;
            self.clear_hover();
        }
        changed
    }

    /// Flip horizontal/vertical split orientation across the editor grid
    /// (`workbench.action.toggleEditorGroupLayout`).
    pub fn toggle_editor_group_layout(&mut self) -> bool {
        let changed = self.model.toggle_editor_group_layout();
        if changed {
            self.active_sash_drag = None;
            self.clear_hover();
        }
        changed
    }

    /// Swap the active editor group with its spatial neighbor in `direction`
    /// (`workbench.action.moveActiveEditorGroupLeft/Right/Up/Down`).
    pub fn move_active_editor_group(&mut self, direction: GroupDirection) -> bool {
        let bounds = *self.last_bounds.read();
        let moved = self
            .model
            .move_active_editor_group_with_bounds(direction, bounds);
        if moved {
            self.active_sash_drag = None;
            self.clear_hover();
            self.sync_editor_focus();
            self.sync_breadcrumbs(None);
        }
        moved
    }

    /// Collapse all empty split groups down to a single remaining group.
    pub fn collapse_extra_empty_groups(&mut self) -> usize {
        let closed = self.model.collapse_extra_empty_groups();
        if closed > 0 {
            self.active_sash_drag = None;
            self.clear_hover();
            self.clear_context_menu_tab();
            self.retain_open_resources();
            self.sync_editor_focus();
            self.sync_breadcrumbs(None);
        }
        closed
    }

    /// Return the last rendered editor content rectangle for the active group (excluding tab bar
    /// and breadcrumbs), if positive bounds have been recorded.
    pub fn active_editor_content_rect(&self) -> Option<Rect> {
        let bounds = *self.last_bounds.read();
        if !bounds.is_finite_positive() {
            return None;
        }
        let active_gid = self.model.active_group_id();
        let (_, group_rect) = self
            .model
            .compute_group_rects(bounds)
            .into_iter()
            .find(|(id, _)| *id == active_gid)?;
        let content = self.content_rect_for_group(active_gid, group_rect);
        content.is_finite_positive().then_some(content)
    }

    /// Focus an unlocked adjacent group in `direction`, or split a new empty group there and
    /// focus it (matching VS Code's `SIDE_GROUP` open target for Go to Definition to the Side).
    pub fn focus_or_split_side_group(&mut self, direction: GroupDirection) -> usize {
        let active_gid = self.model.active_group_id();
        let bounds = *self.last_bounds.read();
        if let Some(neighbor) = self.model.neighbor_group_in_direction(direction, bounds) {
            if !self.model.is_group_locked(neighbor) {
                self.focus_group(neighbor);
                return neighbor;
            }
        }
        let (split_dir, insert_before) = match direction {
            GroupDirection::Left => (SplitDirection::Horizontal, true),
            GroupDirection::Right => (SplitDirection::Horizontal, false),
            GroupDirection::Up => (SplitDirection::Vertical, true),
            GroupDirection::Down => (SplitDirection::Vertical, false),
        };
        if let Some(new_gid) = self
            .model
            .split_group_empty(active_gid, split_dir, insert_before)
        {
            self.ensure_group_breadcrumbs(new_gid);
            self.active_sash_drag = None;
            self.clear_hover();
            self.focus_group(new_gid);
            new_gid
        } else {
            active_gid
        }
    }

    pub fn open_editor_at_index(&mut self, index: usize) -> bool {
        if self.model.open_editor_at_index(index) {
            self.sync_editor_focus();
            self.sync_breadcrumbs(None);
            self.last_action = Some(EditorAreaAction::TabSelected(index));
            true
        } else {
            false
        }
    }

    pub fn open_first_editor_in_group(&mut self) -> bool {
        self.open_editor_at_index(0)
    }

    pub fn open_last_editor_in_group(&mut self) -> bool {
        if self.model.open_last_editor_in_group() {
            let idx = self.model.current_group_ref().active_tab_index.unwrap_or(0);
            self.sync_editor_focus();
            self.sync_breadcrumbs(None);
            self.last_action = Some(EditorAreaAction::TabSelected(idx));
            true
        } else {
            false
        }
    }

    pub fn move_active_tab_left(&mut self) -> bool {
        let gid = self.model.active_group_id();
        if self.model.move_active_tab_left() {
            self.invalidate_tab_pointers_for_group(gid);
            let idx = self.model.current_group_ref().active_tab_index.unwrap_or(0);
            self.sync_editor_focus();
            self.sync_breadcrumbs(None);
            self.last_action = Some(EditorAreaAction::TabSelected(idx));
            true
        } else {
            false
        }
    }

    pub fn move_active_tab_right(&mut self) -> bool {
        let gid = self.model.active_group_id();
        if self.model.move_active_tab_right() {
            self.invalidate_tab_pointers_for_group(gid);
            let idx = self.model.current_group_ref().active_tab_index.unwrap_or(0);
            self.sync_editor_focus();
            self.sync_breadcrumbs(None);
            self.last_action = Some(EditorAreaAction::TabSelected(idx));
            true
        } else {
            false
        }
    }

    pub fn next_editor_in_group(&mut self) -> bool {
        if self.model.next_editor_in_group() {
            let idx = self.model.current_group_ref().active_tab_index.unwrap_or(0);
            self.sync_editor_focus();
            self.sync_breadcrumbs(None);
            self.last_action = Some(EditorAreaAction::TabSelected(idx));
            true
        } else {
            false
        }
    }

    pub fn previous_editor_in_group(&mut self) -> bool {
        if self.model.previous_editor_in_group() {
            let idx = self.model.current_group_ref().active_tab_index.unwrap_or(0);
            self.sync_editor_focus();
            self.sync_breadcrumbs(None);
            self.last_action = Some(EditorAreaAction::TabSelected(idx));
            true
        } else {
            false
        }
    }

    pub fn next_mru_editor_in_group(&mut self) -> bool {
        if self.model.next_mru_editor_in_group() {
            let idx = self.model.current_group_ref().active_tab_index.unwrap_or(0);
            self.sync_editor_focus();
            self.sync_breadcrumbs(None);
            self.last_action = Some(EditorAreaAction::TabSelected(idx));
            true
        } else {
            false
        }
    }

    pub fn previous_mru_editor_in_group(&mut self) -> bool {
        if self.model.previous_mru_editor_in_group() {
            let idx = self.model.current_group_ref().active_tab_index.unwrap_or(0);
            self.sync_editor_focus();
            self.sync_breadcrumbs(None);
            self.last_action = Some(EditorAreaAction::TabSelected(idx));
            true
        } else {
            false
        }
    }

    pub fn move_active_editor_to_group(&mut self, target: MoveEditorTarget) -> bool {
        let source = self.model.active_group_id();
        let Some(index) = self.model.current_group_ref().active_tab_index else {
            return false;
        };
        let bounds = self.effective_grid_bounds();
        let Some((dest, created)) = self.model.resolve_move_target_group(source, target, bounds)
        else {
            return false;
        };
        if created {
            self.ensure_group_breadcrumbs(dest);
        }
        self.move_tab_to_group(source, index, dest)
    }

    pub fn move_active_editor_to_left_group(&mut self) -> bool {
        self.move_active_editor_to_group(MoveEditorTarget::Left)
    }

    pub fn move_active_editor_to_right_group(&mut self) -> bool {
        self.move_active_editor_to_group(MoveEditorTarget::Right)
    }

    pub fn move_active_editor_to_up_group(&mut self) -> bool {
        self.move_active_editor_to_group(MoveEditorTarget::Up)
    }

    pub fn move_active_editor_to_down_group(&mut self) -> bool {
        self.move_active_editor_to_group(MoveEditorTarget::Down)
    }

    pub fn move_active_editor_to_previous_group(&mut self) -> bool {
        self.move_active_editor_to_group(MoveEditorTarget::Previous)
    }

    pub fn move_active_editor_to_next_group(&mut self) -> bool {
        self.move_active_editor_to_group(MoveEditorTarget::Next)
    }

    pub fn move_active_editor_to_first_group(&mut self) -> bool {
        self.move_active_editor_to_group(MoveEditorTarget::First)
    }

    pub fn move_active_editor_to_last_group(&mut self) -> bool {
        self.move_active_editor_to_group(MoveEditorTarget::Last)
    }

    fn retain_open_resources(&mut self) {
        let mut open_pairs: HashSet<(usize, String)> = HashSet::new();
        let mut open_uris: HashSet<String> = HashSet::new();
        let mut open_gids: HashSet<usize> = HashSet::new();
        for g in &self.model.groups {
            open_gids.insert(g.id);
            for t in &g.tabs {
                open_pairs.insert((g.id, t.uri.clone()));
                open_uris.insert(t.uri.clone());
            }
        }

        self.split_editors.retain(|k, _| open_pairs.contains(k));
        self.group_breadcrumbs.retain(|gid, _| open_gids.contains(gid));
        self.group_tab_scroll.retain(|gid, _| open_gids.contains(gid));
        self.split_in_group
            .retain(|gid, split| open_pairs.contains(&(*gid, split.uri.clone())));

        // If a primary group dropped its URI while a split group still has it open, promote one.
        let uris_to_check: Vec<String> = self.editors.keys().cloned().collect();
        for uri in uris_to_check {
            if !open_uris.contains(&uri) {
                self.editors.remove(&uri);
                self.primary_editor_group.remove(&uri);
                continue;
            }
            if let Some(&primary_gid) = self.primary_editor_group.get(&uri) {
                if !open_pairs.contains(&(primary_gid, uri.clone())) {
                    if let Some((&(_, _), _)) = self
                        .split_editors
                        .iter()
                        .find(|((_, u), _)| u == &uri)
                    {
                        let promote_key = self
                            .split_editors
                            .keys()
                            .find(|(_, u)| u == &uri)
                            .cloned()
                            .unwrap();
                        if let Some(promoted) = self.split_editors.remove(&promote_key) {
                            self.editors.insert(uri.clone(), promoted);
                            self.primary_editor_group.insert(uri, promote_key.0);
                        }
                    }
                }
            }
        }

        let mut closed_panels: Vec<String> = Vec::new();
        for (panel_id, uri) in &self.custom_editor_panels {
            if !open_uris.contains(uri) && !closed_panels.contains(panel_id) {
                closed_panels.push(panel_id.clone());
            }
        }

        let wv_uris_to_check: Vec<String> = self.webviews.keys().cloned().collect();
        for uri in wv_uris_to_check {
            if !open_uris.contains(&uri) {
                if let Some(wv) = self.webviews.remove(&uri) {
                    if let Some(mgr) = &wv.ext_host_manager {
                        mgr.dispose_panel(&wv.id);
                    }
                    if !closed_panels.contains(&wv.id) {
                        closed_panels.push(wv.id);
                    }
                }
                self.primary_webview_group.remove(&uri);
                continue;
            }
            if let Some(&primary_gid) = self.primary_webview_group.get(&uri) {
                if !open_pairs.contains(&(primary_gid, uri.clone())) {
                    if let Some(promote_key) = self
                        .split_webviews
                        .keys()
                        .find(|(_, u)| u == &uri)
                        .cloned()
                    {
                        if let Some(promoted) = self.split_webviews.remove(&promote_key) {
                            self.webviews.insert(uri.clone(), promoted);
                            self.primary_webview_group.insert(uri, promote_key.0);
                        }
                    }
                }
            }
        }

        self.split_webviews.retain(|k, wv| {
            if open_pairs.contains(k) {
                true
            } else {
                if !open_uris.contains(&k.1) {
                    if let Some(mgr) = &wv.ext_host_manager {
                        mgr.dispose_panel(&wv.id);
                    }
                    if !closed_panels.contains(&wv.id) {
                        closed_panels.push(wv.id.clone());
                    }
                }
                false
            }
        });

        for panel_id in closed_panels {
            if !self.closed_webview_panels.contains(&panel_id) {
                self.closed_webview_panels.push(panel_id);
            }
        }

        self.diff_editors.retain(|u, _| open_uris.contains(u));
        self.merge_editors.retain(|u, _| open_uris.contains(u));
        self.settings_views.retain(|u, _| open_uris.contains(u));
        self.trust_views.retain(|u, _| open_uris.contains(u));
        self.welcome_views.retain(|u, _| open_uris.contains(u));
        self.keybindings_views.retain(|u, _| open_uris.contains(u));
        self.extension_detail_views.retain(|u, _| open_uris.contains(u));
        self.markdown_previews.retain(|u, _| open_uris.contains(u));
        self.image_previews.retain(|u, _| open_uris.contains(u));
        self.notebooks.retain(|u, _| open_uris.contains(u));
        self.custom_editor_panels
            .retain(|_, u| open_uris.contains(u));
    }

    pub fn close_tab_in_group(&mut self, group_id: usize, index: usize) -> bool {
        let closed_snapshot = self.capture_closed_editor_state(group_id, index);
        let Some(group) = self.model.group_by_id_mut(group_id) else {
            return false;
        };
        let closed = group.close_tab(index);
        if closed {
            self.invalidate_tab_pointers_for_group(group_id);
            if let Some(snap) = closed_snapshot {
                self.closed_editors_stack.push(snap);
                if self.closed_editors_stack.len() > Self::MAX_CLOSED_EDITORS_STACK {
                    self.closed_editors_stack.remove(0);
                }
            }
            let group_empty = self
                .model
                .group_by_id(group_id)
                .is_some_and(|g| g.tabs.is_empty());
            if group_empty && self.model.groups.len() > 1 {
                if self.model.close_group(group_id) {
                    self.active_sash_drag = None;
                }
                self.last_action = Some(EditorAreaAction::GroupClosed(group_id));
            } else {
                self.last_action = Some(EditorAreaAction::TabClosed(index));
            }
            self.retain_open_resources();
            self.sync_editor_focus();
            self.sync_breadcrumbs(None);
        }
        closed
    }

    pub fn close_tab(&mut self, index: usize) -> bool {
        let gid = self.model.active_group_id();
        self.close_tab_in_group(gid, index)
    }

    pub fn close_editors_in_active_group(&mut self) -> bool {
        let gid = self.model.active_group_id();
        self.close_all_editors_in_group(Some(gid))
    }

    /// Clear all tabs in `group_id` (or the active group) and collapse it if another group
    /// remains. Callers handling unsaved-change prompts should prefer
    /// [`Self::tabs_to_close_in_group`] routed through `WorkbenchWindow::close_editors`.
    pub fn close_all_editors_in_group(&mut self, group_id: Option<usize>) -> bool {
        let gid = group_id.unwrap_or_else(|| self.model.active_group_id());
        let had_tabs = self
            .model
            .group_by_id(gid)
            .is_some_and(|g| !g.tabs.is_empty());
        if let Some(group) = self.model.group_by_id_mut(gid) {
            group.tabs.clear();
            group.active_tab_index = None;
            group.selected_tabs.clear();
            group.selection_anchor = None;
            group.mru_uris.clear();
        } else {
            return false;
        }
        self.invalidate_tab_pointers_for_group(gid);
        let collapsed = if self.model.groups.len() > 1 {
            self.model.close_group(gid)
        } else {
            false
        };
        if collapsed {
            self.active_sash_drag = None;
            self.last_action = Some(EditorAreaAction::GroupClosed(gid));
        }
        self.retain_open_resources();
        self.sync_editor_focus();
        self.sync_breadcrumbs(None);
        had_tabs || collapsed
    }

    pub fn open_diff(&mut self, uri: &str, title: &str, original: &str, modified: &str) {
        let target_gid = self.model.resolve_open_target_group(uri);
        self.group_breadcrumbs.entry(target_gid).or_default();
        let group = self.model.current_group();
        group.open_tab(uri, title, false);
        self.diff_editors
            .insert(uri.to_string(), DiffEditorView::new(title, original, modified));
        self.retain_open_resources();
        self.sync_editor_focus();
        self.sync_breadcrumbs(None);
    }

    pub fn open_merge_editor(&mut self, uri: &str, title: &str, view: MergeEditorView) {
        let target_gid = self.model.resolve_open_target_group(uri);
        self.group_breadcrumbs.entry(target_gid).or_default();
        let group = self.model.current_group();
        group.open_tab(uri, title, false);
        self.merge_editors.insert(uri.to_string(), view);
        self.retain_open_resources();
        self.sync_editor_focus();
        self.sync_breadcrumbs(None);
    }

    pub fn active_merge_editor(&self) -> Option<&MergeEditorView> {
        let uri = self.model.current_group_ref().active_tab()?.uri.as_str();
        self.merge_editors.get(uri)
    }

    pub fn active_merge_editor_mut(&mut self) -> Option<&mut MergeEditorView> {
        let uri = self.model.current_group_ref().active_tab()?.uri.clone();
        self.merge_editors.get_mut(&uri)
    }

    pub fn open_webview(
        &mut self,
        id: &str,
        title: &str,
        view_type: &str,
        html: &str,
        options: WebviewOptions,
        ext_host_manager: Option<ExtHostWebviewManager>,
    ) {
        self.open_webview_with_key(id, id, title, view_type, html, options, ext_host_manager);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn open_webview_with_key(
        &mut self,
        uri: &str,
        panel_id: &str,
        title: &str,
        view_type: &str,
        html: &str,
        options: WebviewOptions,
        ext_host_manager: Option<ExtHostWebviewManager>,
    ) {
        let gid = self.model.active_group_id();
        let group = self.model.current_group();
        group.open_tab(uri, title, false);
        let view = WebviewEditorView::new(panel_id, view_type, title, html, options, ext_host_manager);
        let primary_gid = self.primary_webview_group.get(uri).copied();
        if !self.webviews.contains_key(uri) || primary_gid.is_none_or(|pg| pg == gid) {
            self.webviews.insert(uri.to_string(), view);
            self.primary_webview_group.insert(uri.to_string(), gid);
        } else {
            self.split_webviews.insert((gid, uri.to_string()), view);
        }
        self.retain_open_resources();
        self.sync_editor_focus();
        self.sync_breadcrumbs(None);
    }

    pub fn register_custom_editor_contributions(
        &mut self,
        contributions: Vec<CustomEditorContribution>,
    ) {
        self.custom_editor_contributions = contributions;
    }

    pub fn find_matching_custom_editor(&self, uri: &str) -> Option<&CustomEditorContribution> {
        self.custom_editor_contributions
            .iter()
            .filter(|c| c.matches_path(uri))
            .min_by_key(|c| match c.priority.as_deref() {
                Some("default") | None => 0u8,
                _ => 1u8,
            })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn open_custom_editor(
        &mut self,
        uri: &str,
        title: &str,
        view_type: &str,
        panel_id: &str,
        html: &str,
        options: WebviewOptions,
        ext_host_manager: Option<ExtHostWebviewManager>,
        is_preview: bool,
    ) {
        let gid = self.model.active_group_id();
        let group = self.model.current_group();
        group.open_tab(uri, title, is_preview);

        // Remove any stale text editor instances if transitioning URI to custom editor
        self.editors.remove(uri);
        self.primary_editor_group.remove(uri);
        self.split_editors.retain(|(_, u), _| u != uri);

        let view = WebviewEditorView::new(panel_id, view_type, title, html, options, ext_host_manager);
        let primary_gid = self.primary_webview_group.get(uri).copied();
        if !self.webviews.contains_key(uri) || primary_gid.is_none_or(|pg| pg == gid) {
            self.webviews.insert(uri.to_string(), view);
            self.primary_webview_group.insert(uri.to_string(), gid);
        } else {
            self.split_webviews.insert((gid, uri.to_string()), view);
        }
        self.custom_editor_panels
            .retain(|pid, u| u != uri || pid == panel_id);
        self.custom_editor_panels
            .insert(panel_id.to_string(), uri.to_string());
        self.retain_open_resources();
        self.sync_editor_focus();
        self.sync_breadcrumbs(None);
    }

    /// Open a file from disk, decoding it with BOM/UTF-8/encoding detection.
    ///
    /// This is the one safe way to open a file by path: it never turns a failed or non-UTF-8
    /// read into an empty buffer (which a later save would write back over the real file).
    /// Binary files open in the read-only hex viewer; files that can't be read at all are
    /// reported as an error and no editor is created for them.
    pub fn open_file_from_disk(
        &mut self,
        uri: &str,
        title: &str,
        path: &Path,
        is_preview: bool,
        auto_guess_encoding: bool,
    ) -> Result<(), FileSystemError> {
        if self.any_editor_for_uri(uri).is_some() {
            self.open_file(uri, title, "", is_preview);
            return Ok(());
        }
        if crate::image_preview::is_image_path(path) && path.is_file() {
            self.open_image_preview(uri, title, path, is_preview);
            return Ok(());
        }
        let fs = FileSystemService::new();
        let doc = match TextDocument::open_or_binary_sync(&fs, path, None, auto_guess_encoding) {
            Ok(doc) => doc,
            // A path that doesn't exist yet (new file, deleted on disk) opens as an empty
            // buffer, as before. Any other read error must not.
            Err(FileSystemError::NotFound(_)) => {
                self.open_file(uri, title, "", is_preview);
                return Ok(());
            }
            Err(e) => return Err(e),
        };
        let content = doc.text();
        if doc.is_binary {
            let doc_arc = Arc::new(RwLock::new(doc));
            self.open_file(uri, title, &content, is_preview);
            self.for_each_editor_for_uri_mut(uri, |ed| {
                ed.set_document(Arc::clone(&doc_arc));
                ed.set_read_only(true);
            });
            return Ok(());
        }
        let encoding = doc.encoding();
        let meta = doc.metadata.clone();
        self.open_file(uri, title, &content, is_preview);
        self.for_each_editor_for_uri_mut(uri, |ed| {
            if let Some(d) = &ed.document {
                let mut d = d.write();
                d.encoding = encoding;
                if let Some(m) = meta.clone() {
                    d.metadata = Some(m);
                    d.is_dirty = false;
                    d.saved_version_id = d.version_id;
                    d.saved_alternative_version_id = d.alternative_version_id;
                }
            }
        });
        Ok(())
    }

    pub fn open_file(&mut self, uri: &str, title: &str, content: &str, is_preview: bool) {
        let is_preview = is_preview && self.preview_enabled;
        if Self::is_notebook_uri(uri) {
            self.open_notebook(uri, title, content, is_preview);
            return;
        }
        if is_markdown_preview_uri(uri) {
            let base_dir = uri
                .strip_prefix(crate::markdown_preview::MARKDOWN_PREVIEW_SCHEME)
                .filter(|u| !u.starts_with("untitled:") && !u.starts_with("rustcode://"))
                .map(rustcode_platform::file_uri_to_path)
                .and_then(|p| p.parent().map(PathBuf::from));
            self.open_markdown_preview(uri, title, content, base_dir, None, is_preview);
            return;
        }
        if let Some(contrib) = self.find_matching_custom_editor(uri).cloned() {
            let panel_id = format!("custom_editor:{}", uri);
            let display = if contrib.display_name.is_empty() {
                contrib.view_type.as_str()
            } else {
                contrib.display_name.as_str()
            };
            let html = format!("<h1>{}</h1><p>Custom Editor: {}</p>", title, display);
            self.open_custom_editor(
                uri,
                title,
                &contrib.view_type,
                &panel_id,
                &html,
                WebviewOptions::default(),
                None,
                is_preview,
            );
            return;
        }

        let gid = self.model.resolve_open_target_group(uri);
        self.group_breadcrumbs.entry(gid).or_default();
        self.model.current_group().open_tab(uri, title, is_preview);

        if !self.editors.contains_key(uri) {
            let path_buf = if uri.starts_with("untitled:")
                || uri.starts_with("settings://")
                || uri.starts_with("rustcode://")
            {
                None
            } else {
                Some(rustcode_platform::file_uri_to_path(uri))
            };

            let grammar = if let Some(p) = &path_buf {
                self.grammar_registry.get_for_path(p)
            } else {
                self.grammar_registry
                    .get_for_path(std::path::Path::new(title))
            };

            let doc = Arc::new(RwLock::new(TextDocument::new(
                content,
                path_buf,
                Some(grammar.language_id()),
            )));

            let mut editor = EditorView::from_document_without_folding(doc)
                .with_minimap(self.minimap_enabled)
                .with_word_wrap(self.word_wrap_mode)
                .with_word_wrap_column(self.word_wrap_column);
            let theme = self.color_theme.clone();
            editor.set_language(grammar.language_id(), theme, &self.grammar_registry);
            if let Some(cfg) = self.language_configs.get(grammar.language_id()).cloned() {
                editor.set_language_config(Some(cfg));
            }

            self.editors.insert(uri.to_string(), editor);
            self.primary_editor_group.insert(uri.to_string(), gid);
        } else if self.editor_for_group(gid, uri).is_none() {
            let (doc_opt, diags, text_fallback) = {
                let primary = &self.editors[uri];
                (
                    primary.document.clone(),
                    primary.diagnostics.clone(),
                    primary.text(),
                )
            };
            let mut editor = if let Some(doc) = doc_opt {
                let (buf, lang_id) = {
                    let d = doc.read();
                    (d.buffer.clone(), d.language_id.clone())
                };
                let mut v = EditorView::new_without_folding(buf)
                    .with_document(doc)
                    .with_minimap(self.minimap_enabled)
                    .with_word_wrap(self.word_wrap_mode)
                    .with_word_wrap_column(self.word_wrap_column);
                let theme = self.color_theme.clone();
                v.set_language(&lang_id, theme, &self.grammar_registry);
                v
            } else {
                EditorView::from_str(&text_fallback)
                    .with_minimap(self.minimap_enabled)
                    .with_word_wrap(self.word_wrap_mode)
                    .with_word_wrap_column(self.word_wrap_column)
            };
            if !diags.is_empty() {
                editor.set_diagnostics(diags);
            }
            self.split_editors.insert((gid, uri.to_string()), editor);
        }

        self.retain_open_resources();
        self.sync_editor_focus();
        self.sync_breadcrumbs(None);
    }

    pub fn save_active_file(
        &mut self,
        fs: &FileSystemService,
    ) -> Result<FileMetadata, FileSystemError> {
        let active_gid = self.model.active_group_id();
        let uri = self
            .model
            .current_group()
            .active_tab()
            .map(|t| t.uri.clone())
            .ok_or_else(|| {
                FileSystemError::NotFound(PathBuf::from("no_active_tab"))
            })?;

        if let Some(editor) = self.editor_for_group_mut(active_gid, &uri) {
            let meta = editor.save_sync(fs)?;
            for group in &mut self.model.groups {
                for tab in &mut group.tabs {
                    if tab.uri == uri {
                        tab.is_dirty = false;
                    }
                }
            }
            Ok(meta)
        } else if let Some(notebook) = self.notebooks.get_mut(&uri) {
            let path = notebook
                .document
                .path
                .clone()
                .or_else(|| {
                    if uri.starts_with("untitled:") {
                        None
                    } else if rustcode_platform::is_file_uri(&uri) {
                        Some(rustcode_platform::file_uri_to_path(&uri))
                    } else {
                        None
                    }
                })
                .ok_or_else(|| FileSystemError::NotFound(PathBuf::from(&uri)))?;

            let json = notebook.document.to_ipynb_json().map_err(|e| {
                FileSystemError::Io(std::io::Error::new(std::io::ErrorKind::InvalidData, e))
            })?;
            let meta = fs.write_atomic_sync(&path, &json)?;
            notebook.document.path = Some(path);
            notebook.document.is_dirty = false;
            if let Some(idx) = self.model.current_group().active_tab_index {
                self.model.current_group().set_dirty(idx, false);
            }
            Ok(meta)
        } else {
            Err(FileSystemError::NotFound(PathBuf::from(&uri)))
        }
    }

    pub fn active_editor_mut(&mut self) -> Option<&mut EditorView> {
        let gid = self.model.active_group_id();
        let uri = self.model.current_group_ref().active_tab()?.uri.clone();
        self.editor_for_group_mut(gid, &uri)
    }

    pub fn active_editor(&self) -> Option<&EditorView> {
        let gid = self.model.active_group_id();
        let uri = self.model.current_group_ref().active_tab()?.uri.clone();
        self.editor_for_group(gid, &uri)
    }

    pub fn active_diff_editor(&self) -> Option<&DiffEditorView> {
        let uri = &self.model.current_group_ref().active_tab()?.uri;
        self.diff_editors.get(uri)
    }

    pub fn active_diff_editor_mut(&mut self) -> Option<&mut DiffEditorView> {
        let uri = self.model.current_group_ref().active_tab()?.uri.clone();
        self.diff_editors.get_mut(&uri)
    }

    pub fn is_accessible_diff_viewer_visible(&self) -> bool {
        self.active_diff_editor()
            .is_some_and(DiffEditorView::is_accessible_diff_viewer_visible)
    }

    pub fn apply_text_edits(&mut self, uri: &str, edits: &[RangeEdit]) -> bool {
        let active_gid = self.model.active_group_id();
        let changed = if let Some(editor) = self.editor_for_group_mut(active_gid, uri) {
            editor.apply_text_edits(edits)
        } else if let Some(editor) = self.editors.get_mut(uri) {
            editor.apply_text_edits(edits)
        } else {
            return false;
        };

        if changed {
            // Recompute folding ranges on any sibling split views sharing this document.
            if let Some(doc) = self.any_editor_for_uri(uri).and_then(|e| e.document.clone()) {
                let (buf_arc, lang_id) = {
                    let d = doc.read();
                    (d.buffer.clone(), d.language_id.clone())
                };
                let buf = buf_arc.read();
                self.for_each_editor_for_uri_mut(uri, |ed| {
                    ed.folding_model.compute_from_buffer(&buf, Some(&lang_id));
                });
            }

            for group in &mut self.model.groups {
                for tab in &mut group.tabs {
                    if tab.uri == uri {
                        tab.is_dirty = true;
                        tab.is_preview = false;
                    }
                }
            }
            self.sync_breadcrumbs(None);
        }
        changed
    }

    pub fn apply_workspace_edit(&mut self, edit: &WorkspaceEdit) -> usize {
        let mut total_applied = 0;

        if let Some(doc_changes) = &edit.document_changes {
            for change in doc_changes {
                match change {
                    DocumentChange::CreateFile { uri } => {
                        let path = rustcode_platform::file_uri_to_path(uri);
                        if !path.exists() {
                            if let Some(parent) = path.parent() {
                                let _ = std::fs::create_dir_all(parent);
                            }
                            if std::fs::write(&path, "").is_ok() {
                                total_applied += 1;
                            }
                        }
                    }
                    DocumentChange::RenameFile { old_uri, new_uri } => {
                        let old_path = rustcode_platform::file_uri_to_path(old_uri);
                        let new_path = rustcode_platform::file_uri_to_path(new_uri);
                        if old_path.exists() {
                            if let Some(parent) = new_path.parent() {
                                let _ = std::fs::create_dir_all(parent);
                            }
                            if std::fs::rename(&old_path, &new_path).is_ok() {
                                total_applied += 1;
                            }
                        }
                    }
                    DocumentChange::DeleteFile { uri } => {
                        let path = rustcode_platform::file_uri_to_path(uri);
                        if path.exists() {
                            let ok = if path.is_dir() {
                                std::fs::remove_dir_all(&path).is_ok()
                            } else {
                                std::fs::remove_file(&path).is_ok()
                            };
                            if ok {
                                total_applied += 1;
                            }
                        }
                    }
                    DocumentChange::Edit(_) => {}
                }
            }
        }

        for (uri, lsp_edits) in edit.all_text_edits() {
            let range_edits: Vec<RangeEdit> = lsp_edits
                .into_iter()
                .map(|e| RangeEdit {
                    range: Range::new(
                        Position::new(e.range.start.line as usize, e.range.start.character as usize),
                        Position::new(e.range.end.line as usize, e.range.end.character as usize),
                    ),
                    new_text: e.new_text,
                })
                .collect();

            let path = rustcode_platform::file_uri_to_path(&uri);
            let target_uri = self
                .find_open_tab_uri_for_path(&path)
                .unwrap_or_else(|| uri.clone());

            if self.apply_text_edits(&target_uri, &range_edits) {
                total_applied += range_edits.len();
            } else if let Ok(content) = std::fs::read_to_string(&path) {
                let fallback_title = path.to_string_lossy().into_owned();
                let title = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or(&fallback_title);
                self.open_file(&uri, title, &content, false);
                if self.apply_text_edits(&uri, &range_edits) {
                    total_applied += range_edits.len();
                }
            }
        }

        total_applied
    }

    pub fn snapshot_files_for_workspace_edit(
        &self,
        edit: &WorkspaceEdit,
        label: impl Into<String>,
    ) -> WorkspaceEditUndoEntry {
        let mut uris: Vec<String> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        for (uri, _) in edit.all_text_edits() {
            if seen.insert(uri.clone()) {
                uris.push(uri);
            }
        }
        if let Some(doc_changes) = &edit.document_changes {
            for c in doc_changes {
                match c {
                    DocumentChange::Edit(e) => {
                        let u = &e.text_document.uri;
                        if seen.insert(u.clone()) {
                            uris.push(u.clone());
                        }
                    }
                    DocumentChange::CreateFile { uri } | DocumentChange::DeleteFile { uri } => {
                        if seen.insert(uri.clone()) {
                            uris.push(uri.clone());
                        }
                    }
                    DocumentChange::RenameFile { old_uri, new_uri } => {
                        for u in [old_uri, new_uri] {
                            if seen.insert(u.clone()) {
                                uris.push(u.clone());
                            }
                        }
                    }
                }
            }
        }

        let snapshots = uris
            .into_iter()
            .map(|uri| {
                let path = rustcode_platform::file_uri_to_path(&uri);
                let resolved_uri = self
                    .find_open_tab_uri_for_path(&path)
                    .unwrap_or_else(|| uri.clone());
                let open_editor = self.any_editor_for_uri(&resolved_uri);
                let existed_before = path.exists();
                let previous_content = if let Some(ed) = open_editor {
                    Some(ed.text())
                } else {
                    std::fs::read_to_string(&path).ok()
                };
                FileUndoSnapshot {
                    uri: resolved_uri,
                    path: (!uri.is_empty()).then_some(path),
                    existed_before,
                    previous_content,
                    was_open: open_editor.is_some(),
                }
            })
            .collect();

        WorkspaceEditUndoEntry {
            label: label.into(),
            snapshots,
        }
    }

    pub fn restore_workspace_edit_snapshot(&mut self, entry: &WorkspaceEditUndoEntry) -> usize {
        let mut restored = 0;
        for snap in &entry.snapshots {
            if !snap.existed_before && !snap.was_open {
                if let Some(path) = &snap.path {
                    let closed = self.close_tabs_for_path(path) > 0;
                    let removed = path.exists() && std::fs::remove_file(path).is_ok();
                    if closed || removed {
                        restored += 1;
                    }
                }
                continue;
            }
            if let Some(prev) = &snap.previous_content {
                let is_open = self.any_editor_for_uri(&snap.uri).is_some();
                if is_open {
                    self.for_each_editor_for_uri_mut(&snap.uri, |ed| {
                        *ed.buffer.write() = rustcode_editor::PieceTable::from_str(prev);
                        if let Some(doc) = &ed.document {
                            let mut d = doc.write();
                            d.version_id = d.version_id.saturating_add(1);
                        }
                        ed.recompute_folding();
                    });
                    restored += 1;
                } else if let Some(path) = &snap.path {
                    if snap.existed_before {
                        if std::fs::write(path, prev).is_ok() {
                            restored += 1;
                        }
                    } else if path.exists() && std::fs::remove_file(path).is_ok() {
                        restored += 1;
                    }
                }
            }
        }
        if restored > 0 {
            self.sync_dirty_states();
            self.sync_breadcrumbs(None);
        }
        restored
    }

    fn route_event_to_group_content(
        &mut self,
        group_id: usize,
        event: &InputEvent,
        content_rect: Rect,
    ) -> EventResult {
        let Some(uri) = self
            .model
            .group_by_id(group_id)
            .and_then(|g| g.active_tab())
            .map(|t| t.uri.clone())
        else {
            return EventResult::Ignored;
        };

        if let Some(diff_view) = self.diff_editors.get_mut(&uri) {
            diff_view.handle_event(event, content_rect)
        } else if let Some(merge_view) = self.merge_editors.get_mut(&uri) {
            let res = merge_view.handle_event(event, content_rect);
            if let Some(act) = merge_view.take_last_action() {
                self.last_action = Some(EditorAreaAction::MergeEditor(act));
            }
            res
        } else if let Some(webview) = self.webview_for_group_mut(group_id, &uri) {
            webview.handle_event(event, content_rect)
        } else if let Some(settings_view) = self.settings_views.get_mut(&uri) {
            settings_view.handle_event(event, content_rect)
        } else if let Some(trust_view) = self.trust_views.get_mut(&uri) {
            let res = trust_view.handle_event(event, content_rect);
            if let Some(act) = trust_view.take_last_action() {
                self.last_action = Some(EditorAreaAction::Trust(act));
            }
            res
        } else if let Some(table) = self.keybindings_views.get_mut(&uri) {
            let res = table.handle_event(event, content_rect);
            if let Some(act) = table.take_last_action() {
                self.last_action = Some(EditorAreaAction::Keybindings(act));
            }
            res
        } else if let Some(welcome) = self.welcome_views.get_mut(&uri) {
            let res = welcome.handle_event(event, content_rect);
            if let Some(act) = welcome.take_last_action() {
                self.last_action = Some(EditorAreaAction::Welcome(act));
            }
            res
        } else if let Some(detail) = self.extension_detail_views.get_mut(&uri) {
            let res = detail.handle_event(event, content_rect);
            if let Some(act) = detail.take_last_action() {
                self.last_action = Some(EditorAreaAction::ExtensionDetail(act));
            }
            res
        } else if let Some(preview) = self.markdown_previews.get_mut(&uri) {
            let res = preview.handle_event(event, content_rect);
            if let Some(act) = preview.take_last_action() {
                self.last_action = Some(EditorAreaAction::MarkdownPreview(act));
            }
            res
        } else if let Some(notebook) = self.notebooks.get_mut(&uri) {
            let res = notebook.handle_event(event, content_rect);
            self.sync_dirty_states();
            res
        } else if self
            .split_in_group
            .get(&group_id)
            .is_some_and(|s| s.uri == uri)
        {
            let ratio = self
                .split_in_group
                .get(&group_id)
                .map_or(0.5, |s| s.ratio);
            let (left_r, _div_r, right_r) = SplitInGroupPane::pane_rects(content_rect, ratio);
            let pointer_pos = match event {
                InputEvent::MouseDown(m) | InputEvent::MouseUp(m) => Some(m.position),
                InputEvent::MouseMove(m) => Some(m.position),
                InputEvent::ScrollWheel(s) => Some(s.position),
                _ => None,
            };
            let target_pane = if let Some(pos) = pointer_pos {
                let pane = if right_r.contains(pos) { 1u8 } else { 0u8 };
                if matches!(event, InputEvent::MouseDown(_)) {
                    if let Some(split) = self.split_in_group.get_mut(&group_id) {
                        split.focused_pane = pane;
                    }
                }
                pane
            } else {
                self.split_in_group
                    .get(&group_id)
                    .map_or(0, |s| s.focused_pane)
            };

            let res = if target_pane == 1 {
                if let Some(split) = self.split_in_group.get_mut(&group_id) {
                    split.secondary_editor.handle_event(event, right_r)
                } else {
                    EventResult::Ignored
                }
            } else if let Some(editor) = self.editor_for_group_mut(group_id, &uri) {
                editor.handle_event(event, left_r)
            } else {
                EventResult::Ignored
            };
            if matches!(event, InputEvent::KeyDown(_) | InputEvent::MouseDown(_))
                && res == EventResult::Consumed
            {
                self.sync_dirty_states();
                self.sync_breadcrumbs(None);
            }
            res
        } else if let Some(editor) = self.editor_for_group_mut(group_id, &uri) {
            let track_edit = matches!(event, InputEvent::KeyDown(_) | InputEvent::MouseDown(_));
            let before_state = if track_edit {
                Some((
                    editor.buffer.read().len(),
                    editor.buffer.read().line_count(),
                    editor.document.as_ref().map(|d| d.read().version_id),
                ))
            } else {
                None
            };
            let res = editor.handle_event(event, content_rect);
            let after_state = if track_edit && res == EventResult::Consumed {
                Some((
                    editor.buffer.read().len(),
                    editor.buffer.read().line_count(),
                    editor.document.as_ref().map(|d| d.read().version_id),
                ))
            } else {
                None
            };
            if track_edit && res == EventResult::Consumed {
                self.sync_dirty_states();
                if before_state != after_state {
                    self.for_each_editor_for_uri_mut(&uri, |ed| {
                        ed.recompute_folding();
                    });
                }
                self.sync_breadcrumbs(None);
            }
            res
        } else {
            EventResult::Ignored
        }
    }

    pub fn ime_cursor_area(&self, bounds: Rect, font: &FontMetrics) -> Option<Rect> {
        if !bounds.is_finite_positive() || !font.is_finite() {
            return None;
        }
        let gid = self.model.active_group_id();
        let rect = self
            .model
            .compute_group_rects(bounds)
            .into_iter()
            .find(|(id, _)| *id == gid)
            .map(|(_, r)| r)
            .unwrap_or(bounds);
        let content_rect = self.content_rect_for_group(gid, rect);
        self.active_editor()?.ime_cursor_area(content_rect, font)
    }
}


impl EditorAreaView {
    /// Render the editor grid using distinct proportional UI chrome font (`ui_font`) for tabs,
    /// breadcrumbs, and settings/webview pages, and monospace `editor_font` for code/diff/merge.
    pub fn render_with_fonts(
        &self,
        bounds: Rect,
        theme: &WorkbenchThemeStyles,
        ui_font: &FontMetrics,
        editor_font: &FontMetrics,
        scene: &mut Scene,
    ) {
        if !bounds.is_finite_positive()
            || !ui_font.is_finite()
            || !editor_font.is_finite()
            || !(bounds.min_y() + 35.0).is_finite()
        {
            return;
        }
        *self.last_ui_font.write() = ui_font.clone();
        *self.last_bounds.write() = bounds;

        let font = ui_font;
        let group_rects = self.model.compute_group_rects(bounds);
        let sashes = self.model.compute_sashes(bounds);
        let active_gid = self.model.active_group_id();
        let multi_group = self.model.groups.len() > 1;

        for (group_id, group_rect) in group_rects {
            let tab_bar_h = self.tab_bar_height_for_group(group_id, group_rect.width(), font);
            if !group_rect.is_finite_positive()
                || !(group_rect.min_y() + tab_bar_h).is_finite()
            {
                continue;
            }
            let Some(group) = self.model.group_by_id(group_id) else {
                continue;
            };
            let is_active_group = group_id == active_gid;

            scene.push_clip(group_rect);

            let tab_bar_rect =
                Rect::from_xywh(group_rect.min_x(), group_rect.min_y(), group_rect.width(), tab_bar_h);
            let modern = theme.modern;
            let (strip_bg, strip_border) = if modern.enabled && modern.pill_tabs {
                (theme.editor_background, theme.editor_background)
            } else if modern.enabled {
                (modern.tab_strip_bg, modern.card_border)
            } else {
                (theme.chrome.tabs_header_bg, theme.chrome.tabs_header_border)
            };
            scene.push_finite_quad(
                Quad::new(tab_bar_rect)
                    .with_background(strip_bg)
                    .with_border_edges(strip_border, Edges::new(0.0, 0.0, 1.0, 0.0)),
            );

            let multi_selected = group.selected_tabs.len() > 1;
            let tab_descriptions = self.compute_group_tab_descriptions(group);
            let tab_rects = self.tab_rects_for_group(group_id, group_rect, font);
            for (idx, tab_rect, _close_x) in tab_rects {
                let Some(tab) = group.tabs.get(idx) else {
                    continue;
                };
                let tab_description = tab_descriptions.get(idx).and_then(Option::as_deref);
                let is_active = group.active_tab_index == Some(idx);
                let is_multi_sel = multi_selected && group.selected_tabs.contains(&idx);
                let is_hovered = self.hovered_tab == Some((group_id, idx));
                let is_close_hovered = self.hovered_close_button == Some((group_id, idx));
                let dirty = self.is_tab_dirty(tab);
                if !tab_rect.is_finite() {
                    break;
                }

                let bg_color = if is_active {
                    theme.tab_active_bg
                } else if is_multi_sel {
                    theme.list_active_selection_bg
                } else if is_hovered {
                    if !multi_group || is_active_group {
                        theme.interactive.tab_hover_bg
                    } else {
                        theme.interactive.tab_unfocused_hover_bg
                    }
                } else {
                    theme.tab_inactive_bg
                };

                let mut tab_quad = Quad::new(tab_rect).with_background(bg_color);
                if is_active {
                    let top = if tab.is_pinned && dirty && is_close_hovered {
                        theme.interactive.tab_active_modified_border
                    } else if !multi_group || is_active_group {
                        theme.chrome.tab_active_border_top
                    } else {
                        theme.chrome.tab_unfocused_border_top
                    };
                    tab_quad = tab_quad.with_border_edges(top, Edges::new(2.0, 0.0, 0.0, 0.0));
                } else if tab.is_pinned && dirty && is_close_hovered {
                    tab_quad = tab_quad.with_border_edges(
                        theme.interactive.tab_inactive_modified_border,
                        Edges::new(2.0, 0.0, 0.0, 0.0),
                    );
                } else if is_multi_sel {
                    tab_quad = tab_quad.with_border_edges(
                        theme.focus_border,
                        Edges::new(1.0, 1.0, 1.0, 1.0),
                    );
                } else {
                    tab_quad = tab_quad.with_border_edges(
                        theme.tab_border,
                        Edges::new(0.0, 1.0, 1.0, 0.0),
                    );
                }
                if modern.enabled {
                    crate::workbench_view::push_part_tab(
                        scene,
                        tab_rect,
                        is_active,
                        is_hovered || is_multi_sel,
                        theme.tab_active_bg,
                        theme,
                    );
                } else {
                    scene.push_quad(tab_quad);
                }

                let fg_color = if is_active || is_multi_sel {
                    theme.tab_active_fg
                } else if is_hovered {
                    if !multi_group || is_active_group {
                        theme.interactive.tab_hover_fg
                    } else {
                        theme.interactive.tab_unfocused_hover_fg
                    }
                } else {
                    theme.tab_inactive_fg
                };

                let title_y = tab_rect.min_y() + (tab_rect.height() - font.line_height) / 2.0;
                let compact_pinned =
                    tab.is_pinned && self.pinned_tab_sizing == PinnedTabSizing::Compact;
                let close_x = tab_rect.max_x() - if compact_pinned { 16.0 } else { 20.0 };
                let icon_x = tab_rect.min_x() + if compact_pinned { 6.0 } else { 10.0 };
                let icon_w = if tab.uri == SETTINGS_EDITOR_URI {
                    // VS Code's `settings-editor-label-icon` in the file icon's 16 px box.
                    crate::hover::push_centered_codicon(
                        scene,
                        "$(settings)",
                        Rect::from_xywh(
                            icon_x,
                            tab_rect.min_y(),
                            rustcode_platform::render::FILE_ICON_BOX,
                            tab_rect.height(),
                        ),
                        16.0,
                        fg_color,
                        font,
                    );
                    rustcode_platform::render::FILE_ICON_ADVANCE
                } else {
                    self.file_icons.push(
                        scene,
                        &tab.title,
                        Point::new(icon_x, title_y),
                        font.line_height,
                        font.font_size,
                        fg_color,
                    )
                };
                if !compact_pinned {
                    let title_x = icon_x + icon_w;
                    let content_right = (close_x - 4.0).max(title_x);
                    let content_max_w = content_right - title_x;
                    if content_max_w > 0.0 {
                        let display_title = truncate_label_to_width(
                            &tab.title,
                            content_max_w,
                            font,
                            font.font_size,
                        );
                        let title_drawn_w = push_label_glyph_runs(
                            scene,
                            &display_title,
                            Point::new(title_x, title_y),
                            Rect::from_xywh(title_x, title_y, content_max_w, font.line_height),
                            font,
                            font.font_size,
                            fg_color,
                            false,
                            tab.is_preview,
                            false,
                        );

                        if let Some(desc) = tab_description
                            .filter(|d| !d.is_empty() && display_title == tab.title)
                        {
                            let desc_x = title_x + title_drawn_w + Self::TAB_DESCRIPTION_GAP;
                            let desc_avail_w = (content_right - desc_x).max(0.0);
                            let desc_font_size = Self::tab_description_font_size(font);
                            let display_desc = truncate_plain_text_to_width(
                                desc,
                                desc_avail_w,
                                font,
                                desc_font_size,
                            );
                            if !display_desc.is_empty() {
                                let base_desc_fg = if is_active || is_multi_sel || is_hovered {
                                    theme.chrome.description_fg
                                } else {
                                    theme
                                        .chrome
                                        .description_fg
                                        .with_alpha(theme.chrome.description_fg.a * 0.7)
                                };
                                let desc_color = if base_desc_fg == fg_color {
                                    fg_color.with_alpha(fg_color.a * 0.7)
                                } else {
                                    base_desc_fg
                                };
                                let desc_run = GlyphRun::new(
                                    display_desc,
                                    Point::new(desc_x, title_y),
                                    Rect::from_xywh(
                                        desc_x,
                                        title_y,
                                        desc_avail_w,
                                        font.line_height,
                                    ),
                                    desc_color,
                                    desc_font_size,
                                )
                                .with_font_metrics(font)
                                .with_style(false, tab.is_preview, false);
                                scene.push_finite_text(desc_run);
                            }
                        }
                    }
                }

                // VS Code: close shows only on active/hovered tabs; dirty shows a dot until
                // hovered; pinned shows pin/pinned-dirty and unpin when hovering the pin button.
                let trailing_icon = tab_trailing_icon(
                    is_active,
                    dirty,
                    tab.is_pinned,
                    is_hovered,
                    is_close_hovered,
                );
                if !trailing_icon.is_empty() {
                    if is_close_hovered {
                        let btn_rect = Rect::from_xywh(
                            close_x - 2.0,
                            tab_rect.min_y() + (tab_rect.height() - 20.0) * 0.5,
                            20.0,
                            20.0,
                        )
                        .clamp_to_bounds(tab_rect);
                        scene.push_finite_quad(
                            Quad::new(btn_rect)
                                .with_background(theme.interactive.toolbar_hover_bg)
                                .with_corner_radius(3.0),
                        );
                    }
                    let _ = push_label_glyph_runs(
                        scene,
                        trailing_icon,
                        Point::new(close_x, title_y),
                        Rect::from_xywh(close_x, title_y, 16.0, font.line_height),
                        font,
                        font.font_size,
                        fg_color,
                        false,
                        false,
                        false,
                    );
                }
            }

            if let Some(bc_rect) = self.breadcrumbs_rect_for_group(group_id, group_rect) {
                let bc_bar = self
                    .group_breadcrumbs
                    .get(&group_id)
                    .unwrap_or(&self.breadcrumbs);
                bc_bar.render(bc_rect, theme, font, scene);
            }

            let content_rect = self.content_rect_for_group(group_id, group_rect);
            if let Some(tab) = group.active_tab() {
                if let Some(diff_view) = self.diff_editors.get(&tab.uri) {
                    diff_view.render(content_rect, theme, editor_font, scene);
                } else if let Some(merge_view) = self.merge_editors.get(&tab.uri) {
                    merge_view.render(content_rect, theme, editor_font, scene);
                } else if let Some(webview) = self.webview_for_group(group_id, &tab.uri) {
                    webview.render(content_rect, theme, font, scene);
                } else if let Some(settings_view) = self.settings_views.get(&tab.uri) {
                    settings_view.render(content_rect, theme, font, scene);
                } else if let Some(trust_view) = self.trust_views.get(&tab.uri) {
                    trust_view.render(content_rect, theme, font, scene);
                } else if let Some(table) = self.keybindings_views.get(&tab.uri) {
                    table.render(content_rect, theme, font, scene);
                } else if let Some(welcome) = self.welcome_views.get(&tab.uri) {
                    welcome.render(content_rect, theme, font, scene);
                } else if let Some(detail) = self.extension_detail_views.get(&tab.uri) {
                    detail.render(content_rect, theme, font, scene);
                } else if let Some(preview) = self.markdown_previews.get(&tab.uri) {
                    preview.render(content_rect, theme, font, scene);
                } else if let Some(image) = self.image_previews.get(&tab.uri) {
                    image.render(content_rect, theme, font, scene);
                } else if let Some(notebook) = self.notebooks.get(&tab.uri) {
                    notebook.render(content_rect, theme, font, scene);
                } else if let Some(split) = self
                    .split_in_group
                    .get(&group_id)
                    .filter(|s| s.uri == tab.uri)
                {
                    let (left_r, div_r, right_r) =
                        SplitInGroupPane::pane_rects(content_rect, split.ratio);
                    if let Some(editor) = self.editor_for_group(group_id, &tab.uri) {
                        editor.render(left_r, theme, editor_font, scene);
                    }
                    scene.push_finite_quad(Quad::new(div_r).with_background(theme.panel_border));
                    split
                        .secondary_editor
                        .render(right_r, theme, editor_font, scene);
                } else if let Some(editor) = self.editor_for_group(group_id, &tab.uri) {
                    editor.render(content_rect, theme, editor_font, scene);
                } else {
                    scene.push_finite_quad(
                        Quad::new(content_rect).with_background(theme.editor_background),
                    );
                }
            } else {
                scene.push_finite_quad(
                    Quad::new(content_rect).with_background(theme.editor_background),
                );
            }

            // No outline around the active group (VS Code draws none; the active tab shows it).

            // Thin scrollbar under an overflowing tab strip, shown while the strip is hovered.
            let dragging_strip = self.tab_scrollbar_drag.is_some_and(|(g, _, _)| g == group_id);
            if self.hovered_tab_bar == Some(group_id) || dragging_strip {
                if let Some((_, thumb)) = self.tab_scrollbar_rects(group_id, group_rect, font) {
                    let color = if dragging_strip {
                        theme.interactive.scrollbar_slider_active_bg
                    } else {
                        theme.widgets.scrollbar_slider
                    };
                    scene.push_finite_quad(Quad::new(thumb).with_background(color));
                }
            }

            if !group.tabs.is_empty() {
                let (split, more) = title_action_rects(group_rect, self.tab_row_height);
                let action_bg_x = if group.is_locked {
                    split.min_x() - 24.0
                } else {
                    split.min_x() - 2.0
                };
                scene.push_finite_quad(
                    Quad::new(Rect::from_xywh(
                        action_bg_x,
                        group_rect.min_y(),
                        (group_rect.max_x() - action_bg_x).max(0.0),
                        self.tab_row_height - 1.0,
                    ))
                    .with_background(strip_bg),
                );
                if let Some(lock_rect) = self.lock_badge_rect_for_group(group_id, group_rect) {
                    let _ = push_label_glyph_runs(
                        scene,
                        "$(lock)",
                        Point::new(lock_rect.min_x() + 2.0, lock_rect.min_y() + 3.0),
                        lock_rect,
                        font,
                        font.font_size,
                        theme.focus_border,
                        false,
                        false,
                        false,
                    );
                }
                for (rect, name) in [(split, "split-horizontal"), (more, "ellipsis")] {
                    let size = font.font_size * 1.1;
                    let _ = push_label_glyph_runs(
                        scene,
                        &format!("$({name})"),
                        Point::new(rect.min_x() + 4.0, rect.min_y() + 3.0),
                        rect,
                        font,
                        size,
                        theme.tab_active_fg,
                        false,
                        false,
                        false,
                    );
                }
            }

            scene.pop_clip();
        }

        for sash in sashes {
            let is_active = self
                .active_sash_drag
                .as_ref()
                .is_some_and(|(path, _)| path == &sash.split_path)
                || self.hovered_sash.as_ref() == Some(&sash.split_path);
            if is_active {
                scene.push_finite_quad(Quad::new(sash.rect).with_background(theme.sash_hover));
            } else {
                scene.push_finite_quad(
                    Quad::new(sash.border).with_background(theme.chrome.editor_group_border),
                );
            }
        }

        // Render any open Breadcrumbs sibling picker dropdown above editor panes.
        for (group_id, group_rect) in self.model.compute_group_rects(bounds) {
            if let Some(bc_rect) = self.breadcrumbs_rect_for_group(group_id, group_rect) {
                let bc_bar = self
                    .group_breadcrumbs
                    .get(&group_id)
                    .unwrap_or(&self.breadcrumbs);
                if bc_bar.is_picker_open() {
                    bc_bar.render_picker(bc_rect, bounds, theme, font, scene);
                }
            }
        }

        if let Some(drag) = &self.active_tab_drag {
            if drag.active {
                if let Some(drop_zone) = self.resolve_tab_drop_target(bounds, drag.current_pos) {
                    let group_rects = self.model.compute_group_rects(bounds);
                    match drop_zone {
                        TabDropZone::ReorderTab { group_id, target_index } => {
                            if let Some((_, grect)) =
                                group_rects.into_iter().find(|(id, _)| *id == group_id)
                            {
                                let rects = self.tab_rects_for_group(group_id, grect, font);
                                if let Some((_, tr, _)) = rects.get(target_index) {
                                    scene.push_finite_quad(
                                        Quad::new(Rect::from_xywh(tr.min_x(), tr.min_y(), 3.0, tr.height()))
                                            .with_background(theme.interactive.tab_drag_and_drop_border),
                                    );
                                }
                            }
                        }
                        TabDropZone::MoveToGroup(gid) => {
                            if let Some((_, grect)) = group_rects.into_iter().find(|(id, _)| *id == gid) {
                                scene.push_finite_quad(
                                    Quad::new(grect)
                                        .with_background(theme.interactive.editor_group_drop_bg)
                                        .with_border_edges(theme.focus_border, Edges::all(2.0)),
                                );
                            }
                        }
                        TabDropZone::SplitGroup { group_id, direction, insert_before } => {
                            if let Some((_, grect)) =
                                group_rects.into_iter().find(|(id, _)| *id == group_id)
                            {
                                let preview = match (direction, insert_before) {
                                    (SplitDirection::Horizontal, true) => {
                                        Rect::from_xywh(grect.min_x(), grect.min_y(), grect.width() * 0.5, grect.height())
                                    }
                                    (SplitDirection::Horizontal, false) => {
                                        Rect::from_xywh(grect.min_x() + grect.width() * 0.5, grect.min_y(), grect.width() * 0.5, grect.height())
                                    }
                                    (SplitDirection::Vertical, true) => {
                                        Rect::from_xywh(grect.min_x(), grect.min_y(), grect.width(), grect.height() * 0.5)
                                    }
                                    (SplitDirection::Vertical, false) => {
                                        Rect::from_xywh(grect.min_x(), grect.min_y() + grect.height() * 0.5, grect.width(), grect.height() * 0.5)
                                    }
                                };
                                scene.push_finite_quad(
                                    Quad::new(preview)
                                        .with_background(theme.interactive.editor_group_drop_bg)
                                        .with_border_edges(theme.focus_border, Edges::all(2.0)),
                                );
                            }
                        }
                    }
                }
            }
        }
    }
}

impl View for EditorAreaView {
    fn render(
        &self,
        bounds: Rect,
        theme: &WorkbenchThemeStyles,
        font: &FontMetrics,
        scene: &mut Scene,
    ) {
        self.render_with_fonts(bounds, theme, font, font, scene);
    }

    fn handle_event(&mut self, event: &InputEvent, bounds: Rect) -> EventResult {
        // 0. If any group's Breadcrumbs sibling picker overlay is open, route overlay
        //    interactions (mouse clicks, hover, wheel, keyboard navigation/filter, IME)
        //    to it first so clicks/typing never fall through to the editor underneath.
        if let Some((bc_gid, bc_grect, bc_rect)) = self.active_breadcrumb_picker_group(bounds) {
            match event {
                InputEvent::MouseDown(mouse) => {
                    if !bounds.contains(mouse.position) {
                        if let Some(bar) = self.group_breadcrumbs.get_mut(&bc_gid) {
                            bar.close_picker();
                        }
                        self.mirror_active_breadcrumbs(bc_gid);
                        return EventResult::Ignored;
                    }
                    if mouse.button == MouseButton::Left {
                        return self.dispatch_breadcrumbs_overlay_event(
                            bc_gid, bc_grect, bc_rect, event, bounds,
                        );
                    }
                    if let Some(bar) = self.group_breadcrumbs.get_mut(&bc_gid) {
                        bar.close_picker();
                    }
                    self.mirror_active_breadcrumbs(bc_gid);
                }
                InputEvent::MouseMove(_) => {
                    if self.dispatch_breadcrumbs_overlay_event(
                        bc_gid, bc_grect, bc_rect, event, bounds,
                    ) == EventResult::Consumed
                    {
                        self.clear_hover();
                        return EventResult::Consumed;
                    }
                }
                InputEvent::ScrollWheel(scroll) => {
                    let font = self.last_ui_font.read().clone();
                    let over_picker = self
                        .group_breadcrumbs
                        .get(&bc_gid)
                        .and_then(|b| b.picker_rect(bc_rect, bounds, &font))
                        .is_some_and(|pr| pr.contains(scroll.position));
                    if over_picker {
                        if let Some(bar) = self.group_breadcrumbs.get_mut(&bc_gid) {
                            let step = if scroll.delta_y > 0.0 {
                                1
                            } else if scroll.delta_y < 0.0 {
                                -1
                            } else {
                                0
                            };
                            if step != 0 {
                                bar.picker.move_selection(step);
                            }
                        }
                        self.mirror_active_breadcrumbs(bc_gid);
                        return EventResult::Consumed;
                    }
                }
                InputEvent::KeyDown(_) => {
                    return self.dispatch_breadcrumbs_overlay_event(
                        bc_gid, bc_grect, bc_rect, event, bounds,
                    );
                }
                InputEvent::KeyUp(_) => {
                    return EventResult::Consumed;
                }
                InputEvent::ImeCommit(text) => {
                    if let Some(bar) = self.group_breadcrumbs.get_mut(&bc_gid) {
                        for ch in text.chars() {
                            bar.picker.push_filter_char(ch);
                        }
                    }
                    self.mirror_active_breadcrumbs(bc_gid);
                    return EventResult::Consumed;
                }
                _ => {}
            }
        }

        if bounds.is_finite_positive() {
            *self.last_bounds.write() = bounds;
        }

        match event {
            InputEvent::MouseDown(mouse) => {
                if !bounds.contains(mouse.position) {
                    return EventResult::Ignored;
                }

                // 1. Check split sashes first (their 4 px drag area)
                for sash in self.model.compute_sashes(bounds) {
                    if sash.rect.contains(mouse.position) {
                        self.context_menu_tab = None;
                        self.active_sash_drag = Some((sash.split_path, sash.parent_bounds));
                        return EventResult::Consumed;
                    }
                }

                // 2. Hit-test target group
                let Some((group_id, group_rect)) = self
                    .model
                    .compute_group_rects(bounds)
                    .into_iter()
                    .find(|(_, rect)| rect.contains(mouse.position))
                else {
                    self.context_menu_tab = None;
                    return EventResult::Ignored;
                };

                let font = self.last_ui_font.read().clone();
                let tab_bar_h = self.tab_bar_height_for_group(group_id, group_rect.width(), &font);

                // Right-clicking a tab records it as the context-menu target without switching
                // the active tab or active group, matching VS Code.
                if mouse.button == MouseButton::Right
                    && mouse.position.y < group_rect.min_y() + tab_bar_h
                {
                    if let Some((hit_gid, hit_idx)) = self.tab_at_point(bounds, mouse.position) {
                        self.context_menu_tab = Some((hit_gid, hit_idx));
                        return EventResult::Consumed;
                    }
                    self.context_menu_tab = None;
                    let group_changed = group_id != self.model.active_group_id();
                    if group_changed {
                        self.focus_group(group_id);
                        return EventResult::Consumed;
                    }
                    return EventResult::Ignored;
                }

                self.context_menu_tab = None;

                let group_changed = group_id != self.model.active_group_id();
                if group_changed {
                    self.focus_group(group_id);
                }

                if mouse.position.y < group_rect.min_y() + tab_bar_h {
                    let has_tabs = self
                        .model
                        .group_by_id(group_id)
                        .is_some_and(|group| !group.tabs.is_empty());
                    if has_tabs && mouse.button == MouseButton::Left {
                        let (split, more) = title_action_rects(group_rect, self.tab_row_height);
                        if split.contains(mouse.position) {
                            self.last_action = Some(EditorAreaAction::TitleCommand(
                                "workbench.action.splitEditor".to_string(),
                            ));
                            return EventResult::Consumed;
                        }
                        if more.contains(mouse.position) {
                            self.title_menu_anchor = Point::new(more.max_x(), more.max_y());
                            self.last_action = Some(EditorAreaAction::TitleMenu);
                            return EventResult::Consumed;
                        }
                        if let Some((track, thumb)) =
                            self.tab_scrollbar_rects(group_id, group_rect, &font)
                        {
                            if mouse.button == MouseButton::Left && track.contains(mouse.position) {
                                let avail_w = track.width();
                                let mut offset = self.tab_scroll_offset(group_id, avail_w, &font);
                                if !thumb.contains(mouse.position) {
                                    // Clicking the track centres the thumb under the pointer.
                                    let half = thumb.width() * 0.5;
                                    self.drag_tab_scrollbar(
                                        group_id,
                                        thumb.min_x() + half,
                                        offset,
                                        mouse.position.x,
                                        bounds,
                                    );
                                    offset = self.tab_scroll_offset(group_id, avail_w, &font);
                                }
                                self.tab_scrollbar_drag =
                                    Some((group_id, mouse.position.x, offset));
                                return EventResult::Consumed;
                            }
                        }
                    }
                    let tab_rects = self.tab_rects_for_group(group_id, group_rect, &font);

                    for (idx, tab_rect, close_min_x) in tab_rects {
                        if tab_rect.contains(mouse.position) {
                            // Middle-click closes tab (respecting dirty guard)
                            if mouse.button == MouseButton::Middle {
                                let loses_changes = self
                                    .model
                                    .group_by_id(group_id)
                                    .and_then(|g| g.tabs.get(idx))
                                    .is_some_and(|t| self.close_loses_changes(group_id, &t.uri));
                                if loses_changes {
                                    if let Some(group) = self.model.group_by_id_mut(group_id) {
                                        group.active_tab_index = Some(idx);
                                    }
                                    self.sync_editor_focus();
                                    self.sync_breadcrumbs(None);
                                    self.last_action = Some(EditorAreaAction::TitleCommand(
                                        "workbench.action.closeActiveEditor".to_string(),
                                    ));
                                } else {
                                    self.close_tab_in_group(group_id, idx);
                                }
                                return EventResult::Consumed;
                            }

                            let is_pinned = self
                                .model
                                .group_by_id(group_id)
                                .and_then(|g| g.tabs.get(idx))
                                .is_some_and(|t| t.is_pinned);

                            if mouse.position.x >= close_min_x && mouse.button == MouseButton::Left {
                                if is_pinned {
                                    self.unpin_tab_in_group(group_id, idx);
                                    return EventResult::Consumed;
                                }
                                let loses_changes = self
                                    .model
                                    .group_by_id(group_id)
                                    .and_then(|g| g.tabs.get(idx))
                                    .is_some_and(|t| self.close_loses_changes(group_id, &t.uri));
                                if loses_changes {
                                    // The window asks first; it closes the active tab.
                                    if let Some(group) = self.model.group_by_id_mut(group_id) {
                                        group.active_tab_index = Some(idx);
                                    }
                                    self.sync_editor_focus();
                                    self.sync_breadcrumbs(None);
                                    self.last_action = Some(EditorAreaAction::TitleCommand(
                                        "workbench.action.closeActiveEditor".to_string(),
                                    ));
                                } else {
                                    self.close_tab_in_group(group_id, idx);
                                }
                            } else {
                                let is_toggle_mod = mouse.modifiers.ctrl || mouse.modifiers.meta;
                                let mut promoted = false;
                                if let Some(group) = self.model.group_by_id_mut(group_id) {
                                    if mouse.button == MouseButton::Left && mouse.modifiers.shift {
                                        group.select_tab_range(idx);
                                    } else if mouse.button == MouseButton::Left && is_toggle_mod {
                                        group.toggle_tab_selection(idx);
                                    } else {
                                        group.select_single_tab(idx);
                                        if mouse.button == MouseButton::Left
                                            && mouse.is_double_click()
                                        {
                                            promoted = group.promote_preview_tab(idx);
                                        }
                                    }
                                }
                                if mouse.button == MouseButton::Left
                                    && !is_toggle_mod
                                    && !mouse.modifiers.shift
                                {
                                    if let Some(tab) = self
                                        .model
                                        .group_by_id(group_id)
                                        .and_then(|g| g.tabs.get(idx))
                                    {
                                        self.active_tab_drag = Some(TabDragState {
                                            source_group_id: group_id,
                                            source_tab_index: idx,
                                            uri: tab.uri.clone(),
                                            start_pos: mouse.position,
                                            current_pos: mouse.position,
                                            active: false,
                                        });
                                    }
                                }
                                self.last_action = Some(if promoted {
                                    EditorAreaAction::TabPromoted(idx)
                                } else {
                                    EditorAreaAction::TabSelected(idx)
                                });
                                self.sync_editor_focus();
                                self.sync_breadcrumbs(None);
                            }
                            return EventResult::Consumed;
                        }
                    }
                    if group_changed {
                        EventResult::Consumed
                    } else {
                        EventResult::Ignored
                    }
                } else if let Some(bc_rect) =
                    self.breadcrumbs_rect_for_group(group_id, group_rect)
                {
                    if bc_rect.contains(mouse.position) {
                        return self.dispatch_breadcrumbs_overlay_event(
                            group_id, group_rect, bc_rect, event, bounds,
                        );
                    }
                    let content_rect = self.content_rect_for_group(group_id, group_rect);
                    let res = self.route_event_to_group_content(group_id, event, content_rect);
                    if group_changed && res == EventResult::Ignored {
                        EventResult::Consumed
                    } else {
                        res
                    }
                } else {
                    let content_rect = self.content_rect_for_group(group_id, group_rect);
                    let res = self.route_event_to_group_content(group_id, event, content_rect);
                    if group_changed && res == EventResult::Ignored {
                        EventResult::Consumed
                    } else {
                        res
                    }
                }
            }
            InputEvent::MouseMove(mouse) => {
                let mut tab_dragging = false;
                if let Some(drag) = &mut self.active_tab_drag {
                    drag.current_pos = mouse.position;
                    let dx = mouse.position.x - drag.start_pos.x;
                    let dy = mouse.position.y - drag.start_pos.y;
                    if !drag.active && (dx * dx + dy * dy).sqrt() >= 6.0 {
                        drag.active = true;
                    }
                    tab_dragging = drag.active;
                }
                if tab_dragging {
                    self.clear_hover();
                    return EventResult::Consumed;
                }

                if let Some((path, parent_bounds)) = self.active_sash_drag.clone() {
                    self.clear_hover();
                    self.model
                        .update_sash_ratio(&path, mouse.position, parent_bounds);
                    return EventResult::Consumed;
                }
                if let Some((gid, start_x, start_offset)) = self.tab_scrollbar_drag {
                    self.drag_tab_scrollbar(gid, start_x, start_offset, mouse.position.x, bounds);
                    return EventResult::Consumed;
                }

                let hover_changed = self.update_tab_hover(bounds, mouse.position);

                // Route to any editor currently dragging minimap
                let dragging_target = self
                    .model
                    .groups
                    .iter()
                    .find_map(|g| {
                        g.active_tab().and_then(|t| {
                            self.editor_for_group(g.id, &t.uri)
                                .filter(|e| e.minimap_dragging)
                                .map(|_| g.id)
                        })
                    });

                let target_group = if let Some(gid) = dragging_target {
                    self.model
                        .compute_group_rects(bounds)
                        .into_iter()
                        .find(|(id, _)| *id == gid)
                } else {
                    self.model
                        .compute_group_rects(bounds)
                        .into_iter()
                        .find(|(_, rect)| rect.contains(mouse.position))
                };

                let res = if let Some((gid, rect)) = target_group {
                    let content_rect = self.content_rect_for_group(gid, rect);
                    self.route_event_to_group_content(gid, event, content_rect)
                } else {
                    EventResult::Ignored
                };
                if res == EventResult::Ignored && hover_changed {
                    EventResult::Consumed
                } else {
                    res
                }
            }
            InputEvent::MouseUp(mouse) => {
                if self.tab_scrollbar_drag.take().is_some() {
                    return EventResult::Consumed;
                }
                if let Some(drag) = self.active_tab_drag.take() {
                    if drag.active {
                        self.active_tab_drag = Some(drag.clone());
                        let drop_target = self.resolve_tab_drop_target(bounds, mouse.position);
                        self.active_tab_drag = None;
                        if let Some(zone) = drop_target {
                            match zone {
                                TabDropZone::ReorderTab {
                                    group_id,
                                    target_index,
                                } => {
                                    if group_id == drag.source_group_id {
                                        self.model.reorder_tab_in_group(
                                            group_id,
                                            drag.source_tab_index,
                                            target_index,
                                        );
                                        self.last_action =
                                            Some(EditorAreaAction::TabSelected(target_index));
                                        self.sync_editor_focus();
                                        self.sync_breadcrumbs(None);
                                    } else {
                                        self.move_tab_to_group(
                                            drag.source_group_id,
                                            drag.source_tab_index,
                                            group_id,
                                        );
                                    }
                                }
                                TabDropZone::MoveToGroup(gid) => {
                                    self.move_tab_to_group(
                                        drag.source_group_id,
                                        drag.source_tab_index,
                                        gid,
                                    );
                                }
                                TabDropZone::SplitGroup {
                                    group_id,
                                    direction,
                                    insert_before,
                                } => {
                                    if let Some(new_gid) = self.model.split_group_empty(
                                        group_id,
                                        direction,
                                        insert_before,
                                    ) {
                                        self.group_breadcrumbs.entry(new_gid).or_default();
                                        self.move_tab_to_group(
                                            drag.source_group_id,
                                            drag.source_tab_index,
                                            new_gid,
                                        );
                                    }
                                }
                            }
                        }
                        return EventResult::Consumed;
                    }
                }
                if self.active_sash_drag.take().is_some() {
                    return EventResult::Consumed;
                }
                let gid = self.model.active_group_id();
                let rect = self
                    .model
                    .compute_group_rects(bounds)
                    .into_iter()
                    .find(|(id, _)| *id == gid)
                    .map(|(_, r)| r)
                    .unwrap_or(bounds);
                let content_rect = self.content_rect_for_group(gid, rect);
                let res = self.route_event_to_group_content(gid, event, content_rect);
                self.clear_all_minimap_dragging();
                res
            }
            InputEvent::ScrollWheel(scroll) => {
                if let Some((gid, rect)) = self
                    .model
                    .compute_group_rects(bounds)
                    .into_iter()
                    .find(|(_, rect)| rect.contains(scroll.position))
                {
                    let font = self.last_ui_font.read().clone();
                    let tab_bar_h = self.tab_bar_height_for_group(gid, rect.width(), &font);
                    if !self.wrap_tabs && scroll.position.y < rect.min_y() + tab_bar_h {
                        let delta = if scroll.delta_x.abs() > 0.01 {
                            scroll.delta_x
                        } else {
                            scroll.delta_y
                        };
                        self.scroll_tab_bar(gid, delta * 30.0, rect.width(), &font);
                        return EventResult::Consumed;
                    }
                    let content_rect = self.content_rect_for_group(gid, rect);
                    self.route_event_to_group_content(gid, event, content_rect)
                } else {
                    EventResult::Ignored
                }
            }
            InputEvent::KeyDown(k) => {
                self.context_menu_tab = None;
                let gid = self.model.active_group_id();
                let rect = self
                    .model
                    .compute_group_rects(bounds)
                    .into_iter()
                    .find(|(id, _)| *id == gid)
                    .map(|(_, r)| r)
                    .unwrap_or(bounds);
                // `Ctrl+Shift+.` focuses breadcrumbs & opens the sibling picker overlay.
                if (k.modifiers.ctrl || k.modifiers.meta)
                    && k.modifiers.shift
                    && matches!(
                        k.key,
                        rustcode_platform::render::KeyCode::Char('.')
                            | rustcode_platform::render::KeyCode::Char('>')
                    )
                {
                    if let Some(bc_rect) = self.breadcrumbs_rect_for_group(gid, rect) {
                        if self.dispatch_breadcrumbs_overlay_event(gid, rect, bc_rect, event, bounds)
                            == EventResult::Consumed
                        {
                            return EventResult::Consumed;
                        }
                    }
                }
                let content_rect = self.content_rect_for_group(gid, rect);
                self.route_event_to_group_content(gid, event, content_rect)
            }
            InputEvent::KeyUp(_) => {
                let gid = self.model.active_group_id();
                let rect = self
                    .model
                    .compute_group_rects(bounds)
                    .into_iter()
                    .find(|(id, _)| *id == gid)
                    .map(|(_, r)| r)
                    .unwrap_or(bounds);
                let content_rect = self.content_rect_for_group(gid, rect);
                self.route_event_to_group_content(gid, event, content_rect)
            }
            InputEvent::ImeEnabled | InputEvent::ImeDisabled | InputEvent::ImePreedit { .. } => {
                let gid = self.model.active_group_id();
                let rect = self
                    .model
                    .compute_group_rects(bounds)
                    .into_iter()
                    .find(|(id, _)| *id == gid)
                    .map(|(_, r)| r)
                    .unwrap_or(bounds);
                let content_rect = self.content_rect_for_group(gid, rect);
                if let Some(editor) = self.active_editor_mut() {
                    editor.handle_event(event, content_rect)
                } else {
                    EventResult::Ignored
                }
            }
            InputEvent::ImeCommit(text) => {
                let gid = self.model.active_group_id();
                let rect = self
                    .model
                    .compute_group_rects(bounds)
                    .into_iter()
                    .find(|(id, _)| *id == gid)
                    .map(|(_, r)| r)
                    .unwrap_or(bounds);
                let content_rect = self.content_rect_for_group(gid, rect);
                let res = if let Some(editor) = self.active_editor_mut() {
                    editor.handle_event(event, content_rect)
                } else {
                    EventResult::Ignored
                };
                if res == EventResult::Consumed && !text.is_empty() {
                    self.sync_dirty_states();
                    if let Some(uri) = self
                        .model
                        .current_group_ref()
                        .active_tab()
                        .map(|t| t.uri.clone())
                    {
                        self.for_each_editor_for_uri_mut(&uri, |ed| {
                            ed.recompute_folding();
                        });
                    }
                    self.sync_breadcrumbs(None);
                }
                res
            }
        }
    }
}

impl EditorAreaView {
    /// Returns `true` when the active editor group has an open tab with breadcrumb items
    /// (matching VS Code's `breadcrumbsPossible` context key).
    pub fn breadcrumbs_possible(&self) -> bool {
        let active_gid = self.model.active_group_id();
        let Some(group) = self.model.group_by_id(active_gid) else {
            return false;
        };
        if group.active_tab().is_none() {
            return false;
        }
        self.group_breadcrumbs
            .get(&active_gid)
            .map_or_else(|| !self.breadcrumbs.items.is_empty(), |b| !b.items.is_empty())
    }

    /// Returns `true` when breadcrumbs are enabled and possible for the active editor
    /// (matching VS Code's `breadcrumbsVisible` context key).
    pub fn breadcrumbs_visible(&self) -> bool {
        self.breadcrumbs_enabled && self.breadcrumbs_possible()
    }

    /// Focus breadcrumbs for the active group and open its sibling picker when breadcrumbs
    /// are enabled and have items to display.
    pub fn focus_and_select_breadcrumbs(&mut self) -> bool {
        if !self.breadcrumbs_enabled {
            return false;
        }
        let gid = self.model.active_group_id();
        if self
            .model
            .group_by_id(gid)
            .and_then(|g| g.active_tab())
            .is_none()
        {
            return false;
        }
        let opened = {
            let bc = self.group_breadcrumbs.entry(gid).or_default();
            let last_idx = bc.items.len().checked_sub(1);
            bc.focus_and_open_picker(last_idx)
        };
        if opened {
            self.mirror_active_breadcrumbs(gid);
        }
        opened
    }

    /// Returns `true` if breadcrumbs are enabled and any open editor group currently has its
    /// breadcrumbs sibling picker overlay open.
    pub fn is_breadcrumb_picker_open(&self) -> bool {
        if !self.breadcrumbs_enabled {
            return false;
        }
        let active_gid = self.model.active_group_id();
        for g in &self.model.groups {
            if g.active_tab().is_none() {
                continue;
            }
            let open = self
                .group_breadcrumbs
                .get(&g.id)
                .map(|b| b.is_picker_open())
                .unwrap_or_else(|| g.id == active_gid && self.breadcrumbs.is_picker_open());
            if open {
                return true;
            }
        }
        false
    }

    fn active_breadcrumb_picker_group(&self, bounds: Rect) -> Option<(usize, Rect, Rect)> {
        let group_rects = self.model.compute_group_rects(bounds);
        let active_gid = self.model.active_group_id();
        // Check active group first, then any other split group.
        if let Some((_, rect)) = group_rects.iter().find(|(id, _)| *id == active_gid) {
            if let Some(bc_rect) = self.breadcrumbs_rect_for_group(active_gid, *rect) {
                let open = self
                    .group_breadcrumbs
                    .get(&active_gid)
                    .map(|b| b.is_picker_open())
                    .unwrap_or_else(|| self.breadcrumbs.is_picker_open());
                if open {
                    return Some((active_gid, *rect, bc_rect));
                }
            }
        }
        for (gid, rect) in group_rects {
            if gid == active_gid {
                continue;
            }
            if let Some(bc_rect) = self.breadcrumbs_rect_for_group(gid, rect) {
                if self
                    .group_breadcrumbs
                    .get(&gid)
                    .is_some_and(|b| b.is_picker_open())
                {
                    return Some((gid, rect, bc_rect));
                }
            }
        }
        None
    }

    fn mirror_active_breadcrumbs(&mut self, group_id: usize) {
        if group_id == self.model.active_group_id() {
            if let Some(bc_bar) = self.group_breadcrumbs.get(&group_id) {
                self.breadcrumbs.items = bc_bar.items.clone();
                self.breadcrumbs.selected_index = bc_bar.selected_index;
                self.breadcrumbs.picker = bc_bar.picker.clone();
                self.breadcrumbs.cached_symbols = bc_bar.cached_symbols.clone();
            }
        }
    }

    fn jump_group_editor_to_location(
        &mut self,
        group_id: usize,
        group_rect: Rect,
        line: usize,
        column: usize,
    ) {
        let content_rect = self.content_rect_for_group(group_id, group_rect);
        let font = FontMetrics::default_monospace();
        let visible_lines = (content_rect.height() / font.line_height).floor().max(1.0);
        let uri_opt = self
            .model
            .group_by_id(group_id)
            .and_then(|g| g.active_tab())
            .map(|t| t.uri.clone());
        if let Some(uri) = uri_opt {
            if let Some(editor) = self.editor_for_group_mut(group_id, &uri) {
                editor.set_primary_position(Position::new(line, column));
                let line_f = line as f32;
                if line_f < editor.scroll_top || line_f >= editor.scroll_top + visible_lines {
                    editor.scroll_top = (line_f - 2.0).max(0.0);
                }
            }
        }
    }

    fn apply_breadcrumbs_action(
        &mut self,
        group_id: usize,
        group_rect: Rect,
        act: BreadcrumbsAction,
    ) {
        match act {
            BreadcrumbsAction::SelectItem { item, .. } => {
                if matches!(item.kind, BreadcrumbKind::Symbol(_)) {
                    if let Some(line) = item.line {
                        let col = item.column.unwrap_or(0);
                        self.jump_group_editor_to_location(group_id, group_rect, line, col);
                        self.sync_breadcrumbs(None);
                    }
                }
                self.last_action = Some(EditorAreaAction::BreadcrumbSelected(item));
            }
            BreadcrumbsAction::NavigateToFile(path) => {
                let uri = rustcode_platform::path_to_file_uri(&path);
                let title = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("file")
                    .to_string();
                let content = std::fs::read_to_string(&path).unwrap_or_default();
                self.focus_group(group_id);
                self.open_file(&uri, &title, &content, false);
            }
            BreadcrumbsAction::NavigateToSymbol { line, column, .. } => {
                self.jump_group_editor_to_location(group_id, group_rect, line, column);
                self.sync_breadcrumbs(None);
            }
        }
    }

    fn dispatch_breadcrumbs_overlay_event(
        &mut self,
        group_id: usize,
        group_rect: Rect,
        bc_rect: Rect,
        event: &InputEvent,
        bounds: Rect,
    ) -> EventResult {
        let (res, action) = {
            let bc_bar = self.group_breadcrumbs.entry(group_id).or_default();
            let r = bc_bar.handle_event_with_overlay(event, bc_rect, bounds);
            let act = bc_bar.last_action.take();
            (r, act)
        };
        self.mirror_active_breadcrumbs(group_id);
        if let Some(act) = action {
            self.apply_breadcrumbs_action(group_id, group_rect, act);
        }
        res
    }

    /// Return total live editor instances (primary plus split-pane editors).
    pub fn editor_count(&self) -> usize {
        self.editors.len() + self.split_editors.len()
    }

    /// Return the number of open editor groups.
    pub fn group_count(&self) -> usize {
        self.model.groups.len()
    }

    /// Return the total number of tabs across all editor groups.
    pub fn tab_count(&self) -> usize {
        self.model.groups.iter().map(|g| g.tabs.len()).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustcode_platform::render::MouseEvent;

    #[test]
    fn test_editor_tabs_and_groups() {
        let mut group = EditorGroup::new();
        assert_eq!(group.tabs.len(), 0);

        // Open preview tab 1
        group.open_tab("file:///a.rs", "a.rs", true);
        assert_eq!(group.tabs.len(), 1);
        assert!(group.active_tab().unwrap().is_preview);

        // Open preview tab 2 replaces preview tab 1
        group.open_tab("file:///b.rs", "b.rs", true);
        assert_eq!(group.tabs.len(), 1);
        assert_eq!(group.active_tab().unwrap().title, "b.rs");

        // Make it dirty -> becomes permanent
        group.set_dirty(0, true);
        assert!(!group.active_tab().unwrap().is_preview);

        // Now opening c.rs adds a new tab instead of replacing
        group.open_tab("file:///c.rs", "c.rs", true);
        assert_eq!(group.tabs.len(), 2);

        // Close tab 0
        group.close_tab(0);
        assert_eq!(group.tabs.len(), 1);
        assert_eq!(group.active_tab().unwrap().title, "c.rs");
    }

    #[test]
    fn test_editor_area_view_tabs_and_rendering() {
        let mut area_view = EditorAreaView::default();
        area_view.open_file(
            "file:///src/main.rs",
            "main.rs",
            "fn main() {\n    println!(\"Rust\");\n}\n",
            false,
        );
        area_view.open_file(
            "file:///src/lib.rs",
            "lib.rs",
            "pub fn hello() {}\n",
            true,
        );
        assert_eq!(area_view.editor_count(), 2);
        assert_eq!(area_view.group_count(), 1);
        assert_eq!(area_view.tab_count(), 2);

        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();
        let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 600.0);
        let mut scene = Scene::new();
        area_view.render(bounds, &theme, &font, &mut scene);

        assert!(scene.contains_text("main.rs"));
        assert!(scene.contains_text("lib.rs"));
        assert!(scene.contains_text("pub fn hello()"));


        // Click first tab to switch back to main.rs

        let click_ev = InputEvent::MouseDown(MouseEvent::new(
            Point::new(30.0, 15.0),
            rustcode_platform::render::MouseButton::Left,
        ));
        let res = area_view.handle_event(&click_ev, bounds);
        assert_eq!(res, EventResult::Consumed);
        assert_eq!(
            area_view.model.current_group_ref().active_tab().unwrap().title,
            "main.rs"
        );
    }

    #[test]
    fn test_editor_area_save_active_file() {
        let tmp_dir = std::env::temp_dir().join(format!("rustcode_area_save_{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&tmp_dir).unwrap();
        let path = tmp_dir.join("saved_app.rs");
        let uri = format!("file://{}", path.display());

        let fs = FileSystemService::new();
        let mut area_view = EditorAreaView::default();
        area_view.open_file(&uri, "saved_app.rs", "fn initial() {}", false);

        // Edit active editor
        area_view.active_editor_mut().unwrap().insert_text(" ");
        assert!(area_view.active_editor().unwrap().is_dirty());

        // Save active file
        let meta = area_view.save_active_file(&fs).unwrap();
        assert_eq!(meta.path, path);
        assert!(!area_view.active_editor().unwrap().is_dirty());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), " fn initial() {}");

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn test_editor_area_apply_text_edits() {
        let mut area_view = EditorAreaView::default();
        area_view.open_file(
            "file:///src/calc.rs",
            "calc.rs",
            "fn add(a: i32, b: i32) -> i32 {\na + b\n}\n",
            false,
        );

        let edits = vec![RangeEdit::new(
            Range::new(Position::new(1, 0), Position::new(1, 5)),
            "    a + b",
        )];

        let ok = area_view.apply_text_edits("file:///src/calc.rs", &edits);
        assert!(ok);
        assert_eq!(
            area_view.editors.get("file:///src/calc.rs").unwrap().text(),
            "fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n"
        );
        assert!(area_view.model.current_group_ref().tabs[0].is_dirty);
    }

    #[test]
    fn test_editor_area_apply_workspace_edit() {
        use rustcode_protocols::lsp::{LspPosition, LspRange, LspTextEdit};
        use std::collections::HashMap;

        let mut area_view = EditorAreaView::default();
        area_view.open_file(
            "file:///src/file1.rs",
            "file1.rs",
            "let x = 1;\n",
            false,
        );

        let mut changes = HashMap::new();
        changes.insert(
            "file:///src/file1.rs".to_string(),
            vec![LspTextEdit::new(
                LspRange::new(LspPosition::new(0, 8), LspPosition::new(0, 9)),
                "100",
            )],
        );

        let ws_edit = WorkspaceEdit::with_changes(changes);
        let applied = area_view.apply_workspace_edit(&ws_edit);
        assert_eq!(applied, 1);
        assert_eq!(
            area_view.editors.get("file:///src/file1.rs").unwrap().text(),
            "let x = 100;\n"
        );
        assert!(area_view.model.current_group_ref().tabs[0].is_dirty);
    }

    #[test]
    fn test_editor_area_apply_workspace_edit_multibyte_unicode() {
        use rustcode_protocols::lsp::{LspPosition, LspRange, LspTextEdit};
        use std::collections::HashMap;

        let mut area_view = EditorAreaView::default();
        area_view.open_file(
            "file:///src/unicode.rs",
            "unicode.rs",
            "let s = \"🦀abc\";\n",
            false,
        );

        let mut changes = HashMap::new();
        // Replace "abc" at UTF-16 col 11..14 with "xyz"
        changes.insert(
            "file:///src/unicode.rs".to_string(),
            vec![LspTextEdit::new(
                LspRange::new(LspPosition::new(0, 11), LspPosition::new(0, 14)),
                "xyz",
            )],
        );

        let ws_edit = WorkspaceEdit::with_changes(changes);
        let applied = area_view.apply_workspace_edit(&ws_edit);
        assert_eq!(applied, 1);
        assert_eq!(
            area_view.editors.get("file:///src/unicode.rs").unwrap().text(),
            "let s = \"🦀xyz\";\n"
        );
        assert!(area_view.model.current_group_ref().tabs[0].is_dirty);
    }

    #[test]
    fn test_editor_area_open_settings_render_events_and_close() {
        use crate::settings_ui::{SettingsFocus, SettingsHitTarget};
        use rustcode_platform::configuration::ConfigurationService;
        use rustcode_platform::keybindings::Modifiers;
        use rustcode_platform::render::{KeyCode, KeyEvent, MouseButton, ScrollEvent};

        let config = ConfigurationService::new();
        let mut area_view = EditorAreaView::default();

        area_view.open_settings(Some(config.clone()));
        assert_eq!(area_view.model.current_group_ref().tabs.len(), 1);
        let tab = area_view.model.current_group_ref().active_tab().unwrap();
        assert_eq!(tab.uri, "rustcode://settings");
        assert_eq!(tab.title, "Settings");
        assert!(!tab.is_preview);
        assert!(area_view.settings_views.contains_key("rustcode://settings"));

        // Re-opening does not create a duplicate tab
        area_view.open_settings(Some(config.clone()));
        assert_eq!(area_view.model.current_group_ref().tabs.len(), 1);

        let bounds = Rect::from_xywh(0.0, 0.0, 900.0, 600.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();
        let mut scene = Scene::new();
        area_view.render(bounds, &theme, &font, &mut scene);
        assert!(scene.contains_text("Settings"));
        assert!(scene.contains_text("Search settings..."));
        assert!(scene.contains_text("Font Size"));

        // Click SearchBar inside settings view
        let search_rect = area_view
            .settings_views
            .get("rustcode://settings")
            .unwrap()
            .hit_targets
            .read()
            .iter()
            .find_map(|t| match t {
                SettingsHitTarget::SearchBar(r) => Some(*r),
                _ => None,
            })
            .unwrap();

        let res = area_view.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(
                Point::new(search_rect.min_x() + 5.0, search_rect.min_y() + 5.0),
                MouseButton::Left,
            )),
            bounds,
        );
        assert_eq!(res, EventResult::Consumed);
        assert_eq!(
            area_view
                .settings_views
                .get("rustcode://settings")
                .unwrap()
                .focus,
            SettingsFocus::Search
        );

        // Type into SearchBar via EditorAreaView::handle_event
        for ch in "minimap".chars() {
            let res = area_view.handle_event(
                &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char(ch), Modifiers::none())),
                bounds,
            );
            assert_eq!(res, EventResult::Consumed);
        }
        assert_eq!(
            area_view
                .settings_views
                .get("rustcode://settings")
                .unwrap()
                .state
                .search_query,
            "minimap"
        );

        // ScrollWheel routes to settings view
        let scroll_res = area_view.handle_event(
            &InputEvent::ScrollWheel(ScrollEvent::new(Point::new(400.0, 200.0), 0.0, -40.0)),
            bounds,
        );
        assert_eq!(scroll_res, EventResult::Consumed);

        // Closing tab cleans up settings_views
        assert!(area_view.close_tab(0));
        assert!(area_view.model.current_group_ref().tabs.is_empty());
        assert!(!area_view.settings_views.contains_key("rustcode://settings"));
    }

    #[test]
    fn test_editor_area_notebook_routing_render_save_and_close() {
        use crate::notebook::NotebookClickTarget;
        use rustcode_platform::render::MouseButton;

        let tmp_dir = std::env::temp_dir().join(format!(
            "rustcode_nb_area_{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&tmp_dir).unwrap();
        let nb_path = tmp_dir.join("analysis.IPYNB");
        let nb_uri = format!("file://{}", nb_path.display());

        let initial_ipynb = r#"{
            "cells": [
                {
                    "id": "c1",
                    "cell_type": "code",
                    "execution_count": null,
                    "metadata": {},
                    "outputs": [],
                    "source": ["a = 7\n", "a * 6"]
                }
            ],
            "metadata": { "language_info": { "name": "python" } },
            "nbformat": 4,
            "nbformat_minor": 5
        }"#;

        let mut area_view = EditorAreaView::default();
        area_view.open_file(&nb_uri, "analysis.IPYNB", initial_ipynb, false);

        // Routed to notebooks, NOT editors
        assert!(area_view.notebooks.contains_key(&nb_uri));
        assert!(!area_view.editors.contains_key(&nb_uri));
        assert!(area_view.active_notebook().is_some());

        let bounds = Rect::from_xywh(0.0, 0.0, 900.0, 600.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();
        let mut scene = Scene::new();
        area_view.render(bounds, &theme, &font, &mut scene);
        assert!(scene.contains_text("analysis.IPYNB"));
        assert!(scene.contains_text("a = 7"));

        // Click Run cell 0 -> becomes dirty and renders ● indicator
        let run_rect = area_view
            .active_notebook()
            .unwrap()
            .hit_targets
            .read()
            .iter()
            .find_map(|(r, t)| match t {
                NotebookClickTarget::RunCell(0) => Some(*r),
                _ => None,
            })
            .unwrap();
        let res = area_view.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(
                Point::new(run_rect.min_x() + 4.0, run_rect.min_y() + 4.0),
                MouseButton::Left,
            )),
            bounds,
        );
        assert_eq!(res, EventResult::Consumed);
        assert!(area_view.active_notebook().unwrap().document.is_dirty);
        assert!(area_view.model.current_group_ref().tabs[0].is_dirty);

        let mut dirty_scene = Scene::new();
        area_view.render(bounds, &theme, &font, &mut dirty_scene);
        assert!(dirty_scene.contains_text("analysis.IPYNB"));
        assert!(dirty_scene.contains_text("\u{ea71}"), "codicon circle-filled");
        assert!(dirty_scene.contains_text("42"));

        // Save active file writes valid .ipynb JSON and clears dirty flag
        let fs = FileSystemService::new();
        let meta = area_view.save_active_file(&fs).unwrap();
        assert_eq!(meta.path, nb_path);
        assert!(!area_view.active_notebook().unwrap().document.is_dirty);
        assert!(!area_view.model.current_group_ref().tabs[0].is_dirty);

        let saved_text = std::fs::read_to_string(&nb_path).unwrap();
        let saved_doc =
            crate::notebook::NotebookDocument::from_ipynb_json(&nb_uri, &saved_text).unwrap();
        assert_eq!(saved_doc.cells[0].execution_count, Some(1));
        assert_eq!(saved_doc.cells[0].outputs[0].plain_text(), "42");

        // Closing tab removes from notebooks map
        assert!(area_view.close_tab(0));
        assert!(!area_view.notebooks.contains_key(&nb_uri));

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn test_editor_area_breadcrumbs_layout_click_jump_and_minimap_propagation() {
        use rustcode_platform::render::MouseButton;

        let mut area_view = EditorAreaView::new(EditorArea::new());
        let bounds = Rect::from_xywh(0.0, 0.0, 900.0, 600.0);

        // Empty editor area has no breadcrumbs rect -> content_rect starts at +35.0
        assert!(area_view.breadcrumbs_rect(bounds).is_none());
        assert_eq!(area_view.content_rect(bounds).min_y(), 35.0);

        // Disable minimap before opening file -> newly opened editor inherits minimap_enabled = false
        area_view.set_minimap_enabled(false);
        let ws = Workspace::from_folder(PathBuf::from("/demo"));
        let src = "pub struct Engine {\n    x: usize,\n}\n\nimpl Engine {\n    pub fn run(&mut self) {\n        let y = 1;\n    }\n}\n";
        area_view.open_file("file:///demo/src/lib.rs", "lib.rs", src, false);
        area_view.sync_breadcrumbs(Some(&ws));

        assert!(!area_view.active_editor().unwrap().minimap_enabled);
        let bc_rect = area_view.breadcrumbs_rect(bounds).unwrap();
        assert_eq!(bc_rect.min_y(), 35.0);
        assert_eq!(bc_rect.height(), 22.0);
        assert_eq!(area_view.content_rect(bounds).min_y(), 57.0);

        // Move cursor into `run` body (line 6) and sync breadcrumbs
        area_view
            .active_editor_mut()
            .unwrap()
            .set_primary_position(Position::new(6, 8));
        area_view.sync_breadcrumbs(Some(&ws));

        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();
        let mut scene = Scene::new();
        area_view.render(bounds, &theme, &font, &mut scene);
        assert!(!scene.contains_text("demo"));
        assert!(scene.contains_text("src"));
        assert!(scene.contains_text("lib.rs"));
        assert!(scene.contains_text("Engine"));
        assert!(scene.contains_text("run"));

        // Click `Engine` breadcrumb item -> jumps cursor to line 0 and emits BreadcrumbSelected
        let item_rects = area_view.breadcrumbs.compute_item_rects(bc_rect, &font);
        let (engine_idx, engine_rect) = item_rects
            .into_iter()
            .find(|(idx, _)| area_view.breadcrumbs.items[*idx].label == "Engine")
            .unwrap();
        assert_eq!(area_view.breadcrumbs.items[engine_idx].line, Some(0));

        let click = InputEvent::MouseDown(MouseEvent::new(
            Point::new(engine_rect.min_x() + 4.0, engine_rect.min_y() + 10.0),
            MouseButton::Left,
        ));
        assert_eq!(area_view.handle_event(&click, bounds), EventResult::Consumed);
        assert_eq!(
            area_view.active_editor().unwrap().primary_position().line,
            0
        );
        match area_view.last_action.as_ref().unwrap() {
            EditorAreaAction::BreadcrumbSelected(item) => assert_eq!(item.label, "Engine"),
            other => panic!("Unexpected action: {:?}", other),
        }

        // Disabling breadcrumbs restores content_rect to +35.0
        area_view.set_breadcrumbs_enabled(false);
        assert!(area_view.breadcrumbs_rect(bounds).is_none());
        assert_eq!(area_view.content_rect(bounds).min_y(), 35.0);
    }

    #[test]
    fn test_editor_area_breadcrumb_click_after_update_and_bounds_shift_without_render() {
        use rustcode_platform::render::MouseButton;

        let mut area_view = EditorAreaView::new(EditorArea::new());
        let ws = Workspace::from_folder(PathBuf::from("/demo"));
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();

        // Render initial tab with sidebar open (x = 298.0)
        let bounds_open = Rect::from_xywh(298.0, 0.0, 700.0, 600.0);
        area_view.open_file("file:///demo/a.rs", "a.rs", "pub fn first() {}\n", false);
        area_view.sync_breadcrumbs(Some(&ws));
        area_view.render(bounds_open, &theme, &font, &mut Scene::new());

        // Switch to another file with symbol at line 0 and move cursor to line 3 WITHOUT render()
        let src_b = "pub fn target_sym() {\n    let a = 1;\n    let b = 2;\n    let c = 3;\n}\n";
        area_view.open_file("file:///demo/sub/longer_file.rs", "longer_file.rs", src_b, false);
        area_view
            .active_editor_mut()
            .unwrap()
            .set_primary_position(Position::new(3, 4));
        area_view.sync_breadcrumbs(Some(&ws));

        // Also shift bounds (simulating sidebar closed: x = 48.0) WITHOUT render()
        let bounds_closed = Rect::from_xywh(48.0, 0.0, 950.0, 600.0);
        let bc_rect = area_view.breadcrumbs_rect(bounds_closed).unwrap();
        let item_rects = area_view.breadcrumbs.compute_item_rects(bc_rect, &font);
        let (_, sym_rect) = item_rects
            .into_iter()
            .find(|(idx, _)| area_view.breadcrumbs.items[*idx].label == "target_sym")
            .unwrap();

        let click = InputEvent::MouseDown(MouseEvent::new(
            Point::new(sym_rect.min_x() + 4.0, sym_rect.min_y() + 10.0),
            MouseButton::Left,
        ));
        assert_eq!(area_view.handle_event(&click, bounds_closed), EventResult::Consumed);
        assert_eq!(area_view.active_editor().unwrap().primary_position().line, 0);
        assert_eq!(
            area_view.last_action.as_ref().map(|a| matches!(a, EditorAreaAction::BreadcrumbSelected(item) if item.label == "target_sym")),
            Some(true)
        );
    }

    #[test]
    fn test_editor_area_render_non_finite_bounds_emits_nothing() {
        use rustcode_platform::render::Size;

        let mut area_view = EditorAreaView::new(EditorArea::new());
        area_view.open_file("file:///demo/a.rs", "a.rs", "fn main() {}", false);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();

        for bad_bounds in [
            Rect::new(Point::zero(), Size::new(f32::NAN, 600.0)),
            Rect::new(Point::zero(), Size::new(800.0, f32::NAN)),
            Rect::from_xywh(f32::INFINITY, 0.0, 800.0, 600.0),
        ] {
            let mut scene = Scene::new();
            area_view.render(bad_bounds, &theme, &font, &mut scene);
            assert!(scene.is_empty());
            assert!(area_view.breadcrumbs_rect(bad_bounds).is_none());
        }
    }

    #[test]
    fn test_editor_area_word_wrap_propagation() {
        let mut area_view = EditorAreaView::new(EditorArea::new());
        area_view.open_file("file:///demo/first.rs", "first.rs", "let x = 1;", false);
        area_view.set_word_wrap(WordWrapMode::Bounded);
        area_view.set_word_wrap_column(64);

        assert_eq!(
            area_view.editors["file:///demo/first.rs"].word_wrap,
            WordWrapMode::Bounded
        );
        assert_eq!(
            area_view.editors["file:///demo/first.rs"].word_wrap_column,
            64
        );

        // Newly opened files inherit current word_wrap_mode and word_wrap_column
        area_view.open_file("file:///demo/second.rs", "second.rs", "let y = 2;", false);
        assert_eq!(
            area_view.editors["file:///demo/second.rs"].word_wrap,
            WordWrapMode::Bounded
        );
        assert_eq!(
            area_view.editors["file:///demo/second.rs"].word_wrap_column,
            64
        );
    }

    #[test]
    fn test_split_editor_grid_horizontal_vertical_sash_drag_and_collapse() {
        use rustcode_platform::render::{MouseButton, MouseMoveEvent, ScrollEvent};

        let mut area_view = EditorAreaView::default();
        area_view.open_file(
            "file:///demo/shared.rs",
            "shared.rs",
            "fn one() {}\nfn two() {}\nfn three() {}\n",
            false,
        );

        let bounds = Rect::from_xywh(0.0, 0.0, 1000.0, 600.0);

        // 1. Horizontal split (side-by-side)
        let gid1 = area_view.split_active_group(SplitDirection::Horizontal);
        assert_eq!(area_view.model.groups.len(), 2);
        assert_eq!(area_view.model.active_group_id(), gid1);

        let rects = area_view.model.compute_group_rects(bounds);
        assert_eq!(rects.len(), 2);
        assert_eq!(rects[0].0, 0);
        assert_eq!(rects[1].0, gid1);
        assert!(rects[1].1.min_x() >= rects[0].1.max_x() + GROUP_BORDER_WIDTH - 0.1);

        // Shared TextDocument across group 0 and group 1 with isolated cursor & scroll
        area_view
            .editor_for_group_mut(gid1, "file:///demo/shared.rs")
            .unwrap()
            .set_primary_position(Position::new(2, 0));
        area_view
            .editor_for_group_mut(gid1, "file:///demo/shared.rs")
            .unwrap()
            .insert_text("// split\n");

        assert_eq!(
            area_view.editor_for_group(0, "file:///demo/shared.rs").unwrap().text(),
            area_view.editor_for_group(gid1, "file:///demo/shared.rs").unwrap().text()
        );
        assert_eq!(
            area_view.editor_for_group(0, "file:///demo/shared.rs").unwrap().primary_position().line,
            0
        );
        assert_eq!(
            area_view.editor_for_group(gid1, "file:///demo/shared.rs").unwrap().primary_position().line,
            3
        );

        // Scroll group 0 without changing active group focus
        let scroll_res = area_view.handle_event(
            &InputEvent::ScrollWheel(ScrollEvent::new(Point::new(100.0, 120.0), 0.0, -30.0)),
            bounds,
        );
        assert_eq!(scroll_res, EventResult::Consumed);
        assert_eq!(area_view.model.active_group_id(), gid1);

        // 2. Drag sash to resize horizontal split
        let sashes = area_view.model.compute_sashes(bounds);
        assert_eq!(sashes.len(), 1);
        let sash_center = Point::new(
            sashes[0].rect.min_x() + sashes[0].rect.width() * 0.5,
            sashes[0].rect.min_y() + 50.0,
        );
        assert_eq!(
            area_view.handle_event(
                &InputEvent::MouseDown(MouseEvent::new(sash_center, MouseButton::Left)),
                bounds
            ),
            EventResult::Consumed
        );
        assert_eq!(
            area_view.handle_event(
                &InputEvent::MouseMove(MouseMoveEvent {
                    position: Point::new(700.0, 50.0)
                }),
                bounds
            ),
            EventResult::Consumed
        );
        assert_eq!(
            area_view.handle_event(
                &InputEvent::MouseUp(MouseEvent::new(Point::new(700.0, 50.0), MouseButton::Left)),
                bounds
            ),
            EventResult::Consumed
        );
        let resized = area_view.model.compute_group_rects(bounds);
        assert!(resized[0].1.width() > resized[1].1.width());

        // 3. Vertical split on active group -> 3 groups
        let gid2 = area_view.split_active_group(SplitDirection::Vertical);
        assert_eq!(area_view.model.groups.len(), 3);
        let rects3 = area_view.model.compute_group_rects(bounds);
        assert_eq!(rects3.len(), 3);
        let r1 = rects3.iter().find(|(id, _)| *id == gid1).unwrap().1;
        let r2 = rects3.iter().find(|(id, _)| *id == gid2).unwrap().1;
        assert!(r2.min_y() > r1.max_y());

        // 4. Close last tab in gid2 -> collapses split back to 2 groups
        assert!(area_view.close_tab_in_group(gid2, 0));
        assert_eq!(area_view.model.groups.len(), 2);
        assert!(area_view.model.group_by_id(gid2).is_none());

        // 5. Close primary group 0's tab -> promotes gid1 into `editors`
        assert!(area_view.close_tab_in_group(0, 0));
        assert_eq!(area_view.model.groups.len(), 1);
        assert!(area_view.editors.contains_key("file:///demo/shared.rs"));
    }

    #[test]
    fn test_custom_editor_selector_matching_and_webview_dispatch() {
        use rustcode_ext_host::manifest::CustomEditorSelector;

        let mut area_view = EditorAreaView::default();
        area_view.register_custom_editor_contributions(vec![CustomEditorContribution {
            view_type: "catEdit.catScratch".to_string(),
            display_name: "Cat Scratch".to_string(),
            selector: vec![CustomEditorSelector {
                filename_pattern: "*.cscratch".to_string(),
                ..Default::default()
            }],
            priority: Some("default".to_string()),
        }]);

        area_view.open_file(
            "file:///workspace/sketch.cscratch",
            "sketch.cscratch",
            "ignored raw",
            false,
        );
        assert!(area_view.webviews.contains_key("file:///workspace/sketch.cscratch"));
        assert!(!area_view.editors.contains_key("file:///workspace/sketch.cscratch"));

        let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 500.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();
        let mut scene = Scene::new();
        area_view.render(bounds, &theme, &font, &mut scene);
        assert!(scene.contains_text("sketch.cscratch"));
        assert!(scene.contains_text("Custom Editor: Cat Scratch"));
    }

    #[test]
    fn test_nested_sash_drag_horizontal_vertical_and_deep() {
        use rustcode_platform::render::{MouseButton, MouseMoveEvent};

        let bounds = Rect::from_xywh(0.0, 0.0, 1000.0, 600.0);

        // 1. 2-level Horizontal -> Horizontal nested sash drag via EditorAreaView::handle_event
        let mut h_view = EditorAreaView::default();
        h_view.open_file("file:///a.rs", "a.rs", "let a = 1;\n", false);
        h_view.split_active_group(SplitDirection::Horizontal);
        h_view.split_active_group(SplitDirection::Horizontal);

        let sashes_h = h_view.model.compute_sashes(bounds);
        let nested_h = sashes_h
            .iter()
            .find(|s| s.split_path == vec![true])
            .unwrap()
            .clone();
        let h_start = Point::new(
            nested_h.rect.min_x() + nested_h.rect.width() * 0.5,
            nested_h.rect.min_y() + 50.0,
        );
        let h_target = Point::new(
            nested_h.parent_bounds.min_x() + nested_h.parent_bounds.width() * 0.25,
            100.0,
        );
        assert_eq!(
            h_view.handle_event(
                &InputEvent::MouseDown(MouseEvent::new(h_start, MouseButton::Left)),
                bounds
            ),
            EventResult::Consumed
        );
        assert_eq!(
            h_view.handle_event(
                &InputEvent::MouseMove(MouseMoveEvent { position: h_target }),
                bounds
            ),
            EventResult::Consumed
        );
        assert_eq!(
            h_view.handle_event(
                &InputEvent::MouseUp(MouseEvent::new(h_target, MouseButton::Left)),
                bounds
            ),
            EventResult::Consumed
        );
        let moved_h = h_view
            .model
            .compute_sashes(bounds)
            .into_iter()
            .find(|s| s.split_path == vec![true])
            .unwrap();
        let moved_h_center_x = moved_h.rect.min_x() + moved_h.rect.width() * 0.5;
        assert!(
            (moved_h_center_x - h_target.x).abs() <= 4.0,
            "H->H sash center {} should be within 4px of {}",
            moved_h_center_x,
            h_target.x
        );

        // 2. 2-level Vertical -> Vertical nested sash drag via EditorAreaView::handle_event
        let mut v_view = EditorAreaView::default();
        v_view.open_file("file:///b.rs", "b.rs", "let b = 2;\n", false);
        v_view.split_active_group(SplitDirection::Vertical);
        v_view.split_active_group(SplitDirection::Vertical);

        let sashes_v = v_view.model.compute_sashes(bounds);
        let nested_v = sashes_v
            .iter()
            .find(|s| s.split_path == vec![true])
            .unwrap()
            .clone();
        let v_start = Point::new(
            nested_v.rect.min_x() + 50.0,
            nested_v.rect.min_y() + nested_v.rect.height() * 0.5,
        );
        let v_target = Point::new(
            100.0,
            nested_v.parent_bounds.min_y() + nested_v.parent_bounds.height() * 0.25,
        );
        assert_eq!(
            v_view.handle_event(
                &InputEvent::MouseDown(MouseEvent::new(v_start, MouseButton::Left)),
                bounds
            ),
            EventResult::Consumed
        );
        assert_eq!(
            v_view.handle_event(
                &InputEvent::MouseMove(MouseMoveEvent { position: v_target }),
                bounds
            ),
            EventResult::Consumed
        );
        assert_eq!(
            v_view.handle_event(
                &InputEvent::MouseUp(MouseEvent::new(v_target, MouseButton::Left)),
                bounds
            ),
            EventResult::Consumed
        );
        let moved_v = v_view
            .model
            .compute_sashes(bounds)
            .into_iter()
            .find(|s| s.split_path == vec![true])
            .unwrap();
        let moved_v_center_y = moved_v.rect.min_y() + moved_v.rect.height() * 0.5;
        assert!(
            (moved_v_center_y - v_target.y).abs() <= 4.0,
            "V->V sash center {} should be within 4px of {}",
            moved_v_center_y,
            v_target.y
        );

        // 3. Deeper [true, true] nested sash drag via EditorArea::update_sash_ratio & handle_event
        h_view.split_active_group(SplitDirection::Horizontal);
        let deep_sash = h_view
            .model
            .compute_sashes(bounds)
            .into_iter()
            .find(|s| s.split_path == vec![true, true])
            .unwrap();
        let deep_target = Point::new(
            deep_sash.parent_bounds.min_x() + deep_sash.parent_bounds.width() * 0.7,
            100.0,
        );
        assert!(h_view.model.update_sash_ratio(
            &deep_sash.split_path,
            deep_target,
            deep_sash.parent_bounds
        ));
        let moved_deep = h_view
            .model
            .compute_sashes(bounds)
            .into_iter()
            .find(|s| s.split_path == vec![true, true])
            .unwrap();
        let moved_deep_center_x = moved_deep.rect.min_x() + moved_deep.rect.width() * 0.5;
        assert!(
            (moved_deep_center_x - deep_target.x).abs() <= 4.0,
            "[true, true] sash center {} should be within 4px of {}",
            moved_deep_center_x,
            deep_target.x
        );
    }

    #[test]
    fn test_preview_keydown_edit_prevents_overwrite_and_cleans_replaced_preview() {
        use rustcode_platform::keybindings::Modifiers;
        use rustcode_platform::render::{KeyCode, KeyEvent};

        let mut area_view = EditorAreaView::default();
        let bounds = Rect::from_xywh(0.0, 0.0, 900.0, 600.0);

        // Unedited preview p0 replaced by unedited preview p1 -> p0 cleaned up from editors
        area_view.open_file("file:///p0.rs", "p0.rs", "let p0 = 0;\n", true);
        assert!(area_view.editors.contains_key("file:///p0.rs"));
        area_view.open_file("file:///p1.rs", "p1.rs", "let p1 = 1;\n", true);
        assert!(!area_view.editors.contains_key("file:///p0.rs"));
        assert_eq!(area_view.model.current_group_ref().tabs.len(), 1);
        assert!(area_view.model.current_group_ref().tabs[0].is_preview);

        // Edit p1 via KeyDown -> becomes dirty and non-preview
        let res = area_view.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('X'), Modifiers::none())),
            bounds,
        );
        assert_eq!(res, EventResult::Consumed);
        let p1_tab = &area_view.model.current_group_ref().tabs[0];
        assert!(p1_tab.is_dirty);
        assert!(!p1_tab.is_preview);

        // Opening another preview file p2 must preserve p1
        area_view.open_file("file:///p2.rs", "p2.rs", "let p2 = 2;\n", true);
        assert_eq!(area_view.model.current_group_ref().tabs.len(), 2);
        assert_eq!(
            area_view.model.current_group_ref().tabs[0].uri,
            "file:///p1.rs"
        );
        assert!(area_view.model.current_group_ref().tabs[0].is_dirty);
        assert!(!area_view.model.current_group_ref().tabs[0].is_preview);
        assert_eq!(
            area_view.model.current_group_ref().tabs[1].uri,
            "file:///p2.rs"
        );
    }

    #[test]
    fn test_same_file_split_keydown_syncs_dirty_tabs_and_sibling_folding() {
        use rustcode_platform::keybindings::Modifiers;
        use rustcode_platform::render::{KeyCode, KeyEvent};

        let mut area_view = EditorAreaView::default();
        let bounds = Rect::from_xywh(0.0, 0.0, 1000.0, 600.0);
        let uri = "file:///demo/fold_sync.rs";
        area_view.open_file(
            uri,
            "fold_sync.rs",
            "fn one() {\n    let a = 1;\n}\n",
            false,
        );

        let gid1 = area_view.split_active_group(SplitDirection::Horizontal);
        let fold_count_before = area_view
            .editor_for_group(0, uri)
            .unwrap()
            .folding_model
            .ranges()
            .len();
        assert_eq!(fold_count_before, 1);

        // Position cursor at end of file in group 1 and type a second foldable function via KeyDown
        area_view
            .editor_for_group_mut(gid1, uri)
            .unwrap()
            .set_primary_position(Position::new(3, 0));
        for ch in "fn two() {\n    let b = 2;\n}\n".chars() {
            let key = if ch == '\n' {
                KeyCode::Enter
            } else {
                KeyCode::Char(ch)
            };
            let res = area_view.handle_event(
                &InputEvent::KeyDown(KeyEvent::new(key, Modifiers::none())),
                bounds,
            );
            assert_eq!(res, EventResult::Consumed);
        }

        // All groups must mark tab dirty
        for g in &area_view.model.groups {
            let tab = g.tabs.iter().find(|t| t.uri == uri).unwrap();
            assert!(tab.is_dirty, "group {} tab must be dirty", g.id);
            assert!(!tab.is_preview);
        }

        // Sibling group 0 folding ranges must match group 1
        let ranges0 = area_view
            .editor_for_group(0, uri)
            .unwrap()
            .folding_model
            .ranges()
            .to_vec();
        let ranges1 = area_view
            .editor_for_group(gid1, uri)
            .unwrap()
            .folding_model
            .ranges()
            .to_vec();
        assert_eq!(ranges1.len(), 2);
        assert_eq!(ranges0, ranges1);
    }

    /// Hand-test note P6: the active tab scrolls fully into view, also after a hand scroll,
    /// and the strip shows a thin scrollbar on hover instead of arrow buttons.
    #[test]
    fn active_tab_scrolls_fully_into_view_and_strip_has_thin_scrollbar() {
        let mut view = EditorAreaView::new(EditorArea::new());
        let font = FontMetrics::default_ui();
        let theme = WorkbenchThemeStyles::dark_default();
        let bounds = Rect::from_xywh(0.0, 0.0, 600.0, 400.0);
        for i in 0..12 {
            view.open_file(
                &format!("file:///demo/module_{i}.py"),
                &format!("module_{i}.py"),
                "x = 1\n",
                false,
            );
        }
        let strip_right = |view: &EditorAreaView| {
            view.tab_scrollbar_rects(0, bounds, &font).expect("overflow").0.max_x()
        };
        let active_rect = |view: &EditorAreaView| {
            let active = view.model.groups[0].active_tab_index.unwrap();
            view.tab_rects_for_group(0, bounds, &font)[active].1
        };
        // The last tab is active and ends exactly at the strip's right edge.
        assert!(active_rect(&view).max_x() <= strip_right(&view) + 0.01);
        assert!(active_rect(&view).min_x() >= bounds.min_x());

        // Scroll by hand to the start, then activate a tab that is out of view.
        view.scroll_tab_bar(0, -10_000.0, bounds.width(), &font);
        assert!(active_rect(&view).max_x() > strip_right(&view));
        view.model.groups[0].active_tab_index = Some(10);
        let r = active_rect(&view);
        assert!(r.max_x() <= strip_right(&view) + 0.01 && r.min_x() >= bounds.min_x() - 0.01);

        // The scrollbar thumb shows only while the strip is hovered.
        let thumb_drawn = |view: &EditorAreaView| {
            let (_, thumb) = view.tab_scrollbar_rects(0, bounds, &font).unwrap();
            let mut scene = Scene::new();
            view.render(bounds, &theme, &font, &mut scene);
            scene.quads().iter().any(|q| q.bounds == thumb)
        };
        assert!(!thumb_drawn(&view));
        assert!(view.update_editor_pointer(Some(Point::new(50.0, 10.0)), bounds));
        assert_eq!(view.hovered_tab_bar, Some(0));
        assert!(thumb_drawn(&view));
    }

    /// Hand-test note P8: the Settings tab shows the settings codicon and has no breadcrumbs.
    #[test]
    fn settings_tab_has_settings_icon_and_no_breadcrumbs() {
        let mut view = EditorAreaView::new(EditorArea::new());
        view.model.groups[0].open_tab(SETTINGS_EDITOR_URI, "Settings", false);
        let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 600.0);
        assert!(view.breadcrumbs_rect_for_group(0, bounds).is_none());
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_ui();
        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);
        let icon = rustcode_platform::render::codicon("settings").unwrap().to_string();
        assert!(scene.glyph_runs().iter().any(|r| r.text == icon && r.origin.y < 35.0));
    }

    /// Hand-test note P4: split groups get no outline; the active tab marks the active group.
    #[test]
    fn active_split_group_has_no_outline() {
        let mut area_view = EditorAreaView::new(EditorArea::new());
        area_view.open_file("file:///demo/a.rs", "a.rs", "fn a() {}\n", false);
        area_view.split_active_group(SplitDirection::Horizontal);
        let bounds = Rect::from_xywh(0.0, 0.0, 1000.0, 600.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();
        let mut scene = Scene::new();
        area_view.render(bounds, &theme, &font, &mut scene);
        for (_, rect) in area_view.model.compute_group_rects(bounds) {
            assert!(
                !scene
                    .quads()
                    .iter()
                    .any(|q| q.bounds == rect && q.border_color.is_some()),
                "group {rect:?} is outlined"
            );
        }
    }

    #[test]
    fn split_groups_are_separated_by_a_1px_border_under_a_4px_sash() {
        let mut area_view = EditorAreaView::new(EditorArea::new());
        let bounds = Rect::from_xywh(0.0, 0.0, 1001.0, 600.0);
        area_view.split_active_group(SplitDirection::Horizontal);
        let rects = area_view.model.compute_group_rects(bounds);
        let gap = rects[1].1.min_x() - rects[0].1.max_x();
        assert!((gap - GROUP_BORDER_WIDTH).abs() < 0.01, "gap {gap}");
        let sash = area_view.model.compute_sashes(bounds).pop().unwrap();
        assert!((sash.border.width() - GROUP_BORDER_WIDTH).abs() < 0.01);
        assert!((sash.rect.width() - SASH_THICKNESS).abs() < 0.01);
        let border_center = sash.border.min_x() + sash.border.width() * 0.5;
        let sash_center = sash.rect.min_x() + sash.rect.width() * 0.5;
        assert!((border_center - sash_center).abs() < 0.01);
    }

    #[test]
    fn suggestions_belong_to_the_focused_split_view_only() {
        use rustcode_editor::completion::CompletionItem;

        let mut area = EditorAreaView::default();
        let uri = "file:///demo/app.js";
        area.open_file(uri, "app.js", "const obj = {one: 1};\nobj.\n", false);
        let right = area.split_active_group(SplitDirection::Horizontal);
        assert_eq!(area.model.active_group_id(), right);
        area.sync_editor_popup_owner(true);
        let items = vec![CompletionItem::new("one")];
        let visible = |area: &EditorAreaView, gid: usize| {
            area.editor_for_group(gid, uri).unwrap().autocomplete.is_visible
        };

        // An answer for app.js opens the list in the focused (right) view only.
        assert!(area.for_active_editor_for_uri_mut(uri, |ed| {
            ed.set_primary_position(Position::new(1, 4));
            ed.merge_lsp_completions(items.clone(), Position::new(1, 4), Some('.'));
        }));
        assert!(visible(&area, right));
        assert!(!visible(&area, 0));
        // An answer for a file the focused view doesn't show opens nothing.
        assert!(!area.for_active_editor_for_uri_mut("file:///demo/other.js", |_| {}));

        // Focus moves to the left view: the right view's list closes.
        assert!(area.model.focus_group(0));
        area.sync_editor_popup_owner(true);
        assert!(!visible(&area, right));

        // Focus goes back to the right view: the left view's list closes.
        area.editor_for_group_mut(0, uri)
            .unwrap()
            .autocomplete
            .show(items.clone(), Position::new(1, 4), Some('.'));
        assert!(area.model.focus_group(right));
        area.sync_editor_popup_owner(true);
        assert!(!visible(&area, 0));
        area.for_active_editor_for_uri_mut(uri, |ed| {
            ed.autocomplete
                .show(items.clone(), Position::new(1, 4), Some('.'))
        });
        area.sync_editor_popup_owner(true);
        assert!(visible(&area, right));

        // Focus leaves the editor area (blur): every list closes.
        area.sync_editor_popup_owner(false);
        assert!(!visible(&area, right));

        // Undo closes the list too.
        area.sync_editor_popup_owner(true);
        let ed = area.editor_for_group_mut(right, uri).unwrap();
        ed.set_primary_position(Position::new(1, 4));
        ed.insert_text("x");
        ed.autocomplete.show(items, Position::new(1, 4), Some('.'));
        assert!(ed.undo());
        assert!(!ed.autocomplete.is_visible);
    }

    #[test]
    fn test_closing_split_mid_sash_drag_clears_active_sash_drag() {
        use rustcode_platform::render::{MouseButton, MouseMoveEvent};

        let mut area_view = EditorAreaView::default();
        area_view.open_file("file:///drag.rs", "drag.rs", "let x = 1;\n", false);
        let gid1 = area_view.split_active_group(SplitDirection::Horizontal);
        let bounds = Rect::from_xywh(0.0, 0.0, 1000.0, 600.0);

        let sash = area_view.model.compute_sashes(bounds).pop().unwrap();
        let sash_pt = Point::new(
            sash.rect.min_x() + sash.rect.width() * 0.5,
            sash.rect.min_y() + 40.0,
        );
        assert_eq!(
            area_view.handle_event(
                &InputEvent::MouseDown(MouseEvent::new(sash_pt, MouseButton::Left)),
                bounds
            ),
            EventResult::Consumed
        );
        assert!(area_view.active_sash_drag.is_some());

        // Collapse via close_tab_in_group
        assert!(area_view.close_tab_in_group(gid1, 0));
        assert!(area_view.active_sash_drag.is_none());
        assert_eq!(
            area_view.handle_event(
                &InputEvent::MouseMove(MouseMoveEvent {
                    position: Point::new(300.0, 40.0)
                }),
                bounds
            ),
            EventResult::Ignored
        );

        // Repeat and collapse via close_editors_in_active_group
        let _gid2 = area_view.split_active_group(SplitDirection::Horizontal);
        let sash2 = area_view.model.compute_sashes(bounds).pop().unwrap();
        let sash_pt2 = Point::new(
            sash2.rect.min_x() + sash2.rect.width() * 0.5,
            sash2.rect.min_y() + 40.0,
        );
        assert_eq!(
            area_view.handle_event(
                &InputEvent::MouseDown(MouseEvent::new(sash_pt2, MouseButton::Left)),
                bounds
            ),
            EventResult::Consumed
        );
        assert!(area_view.active_sash_drag.is_some());
        assert!(area_view.close_editors_in_active_group());
        assert!(area_view.active_sash_drag.is_none());
        assert_eq!(
            area_view.handle_event(
                &InputEvent::MouseMove(MouseMoveEvent {
                    position: Point::new(300.0, 40.0)
                }),
                bounds
            ),
            EventResult::Ignored
        );
    }

    #[test]
    fn test_split_custom_editor_independent_button_hit_testing() {
        use rustcode_platform::render::MouseButton;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let wv_mgr = ExtHostWebviewManager::new();
        wv_mgr.create_panel(
            "ce_split_1",
            "catEdit.catScratch",
            "split.cscratch",
            WebviewOptions::default(),
        );
        let html = "<h1>Split Cat</h1><button id=\"feed\">Feed</button>";
        wv_mgr.set_html("ce_split_1", html);

        let msgs_received = Arc::new(AtomicUsize::new(0));
        let msgs_clone = msgs_received.clone();
        wv_mgr.on_did_receive_message("ce_split_1", move |msg| {
            if msg["id"] == "feed" {
                msgs_clone.fetch_add(1, Ordering::SeqCst);
            }
        });

        let mut area_view = EditorAreaView::default();
        area_view.open_custom_editor(
            "file:///w/split.cscratch",
            "split.cscratch",
            "catEdit.catScratch",
            "ce_split_1",
            html,
            WebviewOptions::default(),
            Some(wv_mgr.clone()),
            false,
        );
        let gid1 = area_view.split_active_group(SplitDirection::Horizontal);
        assert!(area_view
            .webview_for_group(0, "file:///w/split.cscratch")
            .is_some());
        assert!(area_view
            .webview_for_group(gid1, "file:///w/split.cscratch")
            .is_some());

        let bounds = Rect::from_xywh(0.0, 0.0, 1000.0, 600.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();
        let mut scene = Scene::new();
        // Renders Group 0, then Group 1
        area_view.render(bounds, &theme, &font, &mut scene);

        let g0_btn = area_view
            .webview_for_group(0, "file:///w/split.cscratch")
            .unwrap()
            .button_targets
            .read()[0]
            .0;
        let g1_btn = area_view
            .webview_for_group(gid1, "file:///w/split.cscratch")
            .unwrap()
            .button_targets
            .read()[0]
            .0;
        assert!(g0_btn.max_x() < g1_btn.min_x());

        // Clicking Group 0's button must still hit Group 0's WebviewEditorView even after Group 1 rendered
        let click_g0 = InputEvent::MouseDown(MouseEvent::new(
            Point::new(g0_btn.min_x() + 5.0, g0_btn.min_y() + 5.0),
            MouseButton::Left,
        ));
        assert_eq!(area_view.handle_event(&click_g0, bounds), EventResult::Consumed);
        assert_eq!(msgs_received.load(Ordering::SeqCst), 1);

        // Clicking Group 1's button also works
        let click_g1 = InputEvent::MouseDown(MouseEvent::new(
            Point::new(g1_btn.min_x() + 5.0, g1_btn.min_y() + 5.0),
            MouseButton::Left,
        ));
        assert_eq!(area_view.handle_event(&click_g1, bounds), EventResult::Consumed);
        assert_eq!(msgs_received.load(Ordering::SeqCst), 2);

        // Closing Group 0 promotes Group 1's webview and keeps panel alive
        assert!(area_view.close_tab_in_group(0, 0));
        assert!(!wv_mgr.get_panel("ce_split_1").unwrap().is_disposed);
        assert!(area_view.webviews.contains_key("file:///w/split.cscratch"));

        // Closing the last group disposes the panel
        assert!(area_view.close_tab_in_group(gid1, 0));
        assert!(wv_mgr.get_panel("ce_split_1").unwrap().is_disposed);
    }

    #[test]
    fn test_editor_area_rename_tab_file_and_directory_descendants() {
        let tmp = std::env::temp_dir().join(format!(
            "rustcode_rename_tab_{}",
            uuid::Uuid::new_v4().simple()
        ));
        let src_dir = tmp.join("src");
        std::fs::create_dir_all(&src_dir).unwrap();
        let old_file = src_dir.join("before.rs");
        let other_file = src_dir.join("nested.rs");
        std::fs::write(&old_file, "fn before() {}\n").unwrap();
        std::fs::write(&other_file, "fn nested() {}\n").unwrap();

        let old_uri = rustcode_platform::path_to_file_uri(&old_file);
        let other_uri = rustcode_platform::path_to_file_uri(&other_file);

        let mut area_view = EditorAreaView::default();
        area_view.open_file(&old_uri, "before.rs", "fn before() {}\n", false);
        area_view.open_file(&other_uri, "nested.rs", "fn nested() {}\n", false);
        let gid1 = area_view.split_active_group(SplitDirection::Horizontal);
        let _ = gid1;

        let new_file = src_dir.join("after.py");
        let new_uri = rustcode_platform::path_to_file_uri(&new_file);
        assert!(area_view.rename_tab(&old_file, &new_file));

        assert!(area_view.editors.contains_key(&new_uri));
        assert!(!area_view.editors.contains_key(&old_uri));
        assert!(area_view.find_open_tab_uri_for_path(&new_file).is_some());
        assert!(area_view.find_open_tab_uri_for_path(&old_file).is_none());
        let ed = area_view.editors.get(&new_uri).unwrap();
        assert_eq!(ed.document.as_ref().unwrap().read().language_id, "python");
        assert!(area_view
            .model
            .groups
            .iter()
            .any(|g| g.tabs.iter().any(|t| t.title == "after.py" && t.uri == new_uri)));

        // Rename parent directory src -> lib updates both open files
        let lib_dir = tmp.join("lib");
        assert!(area_view.rename_tab(&src_dir, &lib_dir));
        assert!(area_view
            .find_open_tab_uri_for_path(&lib_dir.join("after.py"))
            .is_some());
        assert!(area_view
            .find_open_tab_uri_for_path(&lib_dir.join("nested.rs"))
            .is_some());
        assert!(area_view.find_open_tab_uri_for_path(&other_file).is_none());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_editor_area_close_tabs_for_path_file_and_directory() {
        let tmp = std::env::temp_dir().join(format!(
            "rustcode_close_tab_{}",
            uuid::Uuid::new_v4().simple()
        ));
        let pkg_dir = tmp.join("pkg");
        std::fs::create_dir_all(&pkg_dir).unwrap();
        let f1 = pkg_dir.join("a.rs");
        let f2 = pkg_dir.join("b.rs");
        let f3 = tmp.join("keep.rs");

        let mut area_view = EditorAreaView::default();
        area_view.open_file(&rustcode_platform::path_to_file_uri(&f1), "a.rs", "a", false);
        area_view.open_file(&rustcode_platform::path_to_file_uri(&f2), "b.rs", "b", false);
        area_view.open_file(&rustcode_platform::path_to_file_uri(&f3), "keep.rs", "k", false);

        assert_eq!(area_view.close_tabs_for_path(&f1), 1);
        assert!(area_view.find_open_tab_uri_for_path(&f1).is_none());
        assert!(area_view.find_open_tab_uri_for_path(&f2).is_some());

        // Deleting directory closes remaining descendant tab f2 but leaves f3 open
        assert_eq!(area_view.close_tabs_for_path(&pkg_dir), 1);
        assert!(area_view.find_open_tab_uri_for_path(&f2).is_none());
        assert!(area_view.find_open_tab_uri_for_path(&f3).is_some());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_editor_area_tab_drag_reorder_and_split_drop() {
        use rustcode_platform::render::{MouseButton, MouseEvent, MouseMoveEvent};

        let mut area_view = EditorAreaView::default();
        area_view.open_file("file:///a.rs", "a.rs", "let a = 1;", false);
        area_view.open_file("file:///b.rs", "b.rs", "let b = 2;", false);
        area_view.open_file("file:///c.rs", "c.rs", "let c = 3;", false);

        let bounds = Rect::from_xywh(0.0, 0.0, 900.0, 500.0);
        let font = FontMetrics::default_monospace();
        let rects = area_view.tab_rects_for_group(0, bounds, &font);
        assert_eq!(rects.len(), 3);

        // Drag tab 0 (a.rs) past tab 2 (c.rs) -> reorders tabs within group 0
        let start = Point::new(rects[0].1.min_x() + 15.0, rects[0].1.min_y() + 15.0);
        let target = Point::new(rects[2].1.min_x() + 20.0, rects[2].1.min_y() + 15.0);
        area_view.handle_event(&InputEvent::MouseDown(MouseEvent::new(start, MouseButton::Left)), bounds);
        area_view.handle_event(&InputEvent::MouseMove(MouseMoveEvent { position: target }), bounds);
        area_view.handle_event(&InputEvent::MouseUp(MouseEvent::new(target, MouseButton::Left)), bounds);

        let titles: Vec<&str> = area_view.model.groups[0]
            .tabs
            .iter()
            .map(|t| t.title.as_str())
            .collect();
        assert_eq!(titles, vec!["b.rs", "c.rs", "a.rs"]);

        // Drag active tab (a.rs, index 2) to right 25% edge zone -> splits & moves to new group
        let rects_after = area_view.tab_rects_for_group(0, bounds, &font);
        let a_start = Point::new(rects_after[2].1.min_x() + 15.0, 15.0);
        let right_edge = Point::new(bounds.max_x() - 30.0, 250.0);
        area_view.handle_event(&InputEvent::MouseDown(MouseEvent::new(a_start, MouseButton::Left)), bounds);
        area_view.handle_event(&InputEvent::MouseMove(MouseMoveEvent { position: right_edge }), bounds);
        area_view.handle_event(&InputEvent::MouseUp(MouseEvent::new(right_edge, MouseButton::Left)), bounds);

        assert_eq!(area_view.model.groups.len(), 2);
        assert_eq!(area_view.model.groups[0].tabs.len(), 2);
        assert_eq!(area_view.model.groups[1].tabs.len(), 1);
        assert_eq!(area_view.model.groups[1].tabs[0].uri, "file:///a.rs");
        assert!(area_view.editor_for_group(area_view.model.groups[1].id, "file:///a.rs").is_some());
    }

    #[test]
    fn test_pinned_tabs_stay_left_compact_and_close_others_skips_pinned() {
        let mut view = EditorAreaView::default();
        view.open_file("file:///a.rs", "a.rs", "a", false);
        view.open_file("file:///b.rs", "b.rs", "b", false);
        view.open_file("file:///c.rs", "c.rs", "c", false);

        // Pin c.rs (index 2) -> moves to index 0 on the left
        assert_eq!(view.pin_tab_in_group(0, 2), Some(0));
        assert!(view.model.groups[0].tabs[0].is_pinned);
        assert_eq!(view.model.groups[0].tabs[0].title, "c.rs");

        // Compact pinned sizing narrows pinned tab to icon-only width
        view.pinned_tab_sizing = PinnedTabSizing::Compact;
        let bounds = Rect::from_xywh(0.0, 0.0, 900.0, 500.0);
        let font = FontMetrics::default_monospace();
        let rects = view.tab_rects_for_group(0, bounds, &font);
        assert_eq!(rects[0].1.width(), EditorAreaView::COMPACT_PINNED_TAB_W);

        // Close others keeping b.rs (index 2) skips pinned c.rs!
        assert_eq!(view.close_other_tabs(0, 2), 1);
        let titles: Vec<&str> = view.model.groups[0]
            .tabs
            .iter()
            .map(|t| t.title.as_str())
            .collect();
        assert_eq!(titles, vec!["c.rs", "b.rs"]);

        // Unpinning c.rs moves it back to unpinned zone
        assert_eq!(view.unpin_tab_in_group(0, 0), Some(0));
        assert!(!view.model.groups[0].tabs[0].is_pinned);
    }

    #[test]
    fn test_multi_select_tabs_wrap_tabs_sizing_middle_click_scroll_and_double_click_promote() {
        use rustcode_platform::keybindings::Modifiers;
        use rustcode_platform::render::{MouseEvent, ScrollEvent};

        let mut view = EditorAreaView::default();
        view.open_file("file:///1.rs", "one.rs", "1", false);
        view.open_file("file:///2.rs", "two.rs", "2", false);
        view.open_file("file:///3.rs", "three.rs", "3", false);
        view.open_file("file:///4.rs", "four.rs", "4", true); // preview tab!

        let bounds = Rect::from_xywh(0.0, 0.0, 420.0, 400.0);
        let font = FontMetrics::default_monospace();
        let rects = view.tab_rects_for_group(0, bounds, &font);

        // Double-click preview tab (index 3) promotes to permanent
        assert!(view.model.groups[0].tabs[3].is_preview);
        let p3 = Point::new(rects[3].1.min_x() + 12.0, 15.0);
        view.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(p3, MouseButton::Left).with_click_count(2)),
            bounds,
        );
        assert!(!view.model.groups[0].tabs[3].is_preview);

        // Multi-select: Ctrl+Click tab 0 and Shift+Click tab 2 -> bulk pin
        view.model.groups[0].select_single_tab(0);
        let rects2 = view.tab_rects_for_group(0, bounds, &font);
        let p2 = Point::new(rects2[2].1.min_x() + 12.0, 15.0);
        let mut shift_mods = Modifiers::none();
        shift_mods.shift = true;
        view.handle_event(
            &InputEvent::MouseDown(
                MouseEvent::new(p2, MouseButton::Left).with_modifiers(shift_mods),
            ),
            bounds,
        );
        assert_eq!(view.model.groups[0].selected_tab_indices(), vec![0, 1, 2]);
        assert_eq!(view.pin_selected_tabs(0), 3);
        assert_eq!(view.model.groups[0].pinned_count(), 3);

        // Middle-click tab 3 closes it
        let rects3 = view.tab_rects_for_group(0, bounds, &font);
        let p3_mid = Point::new(rects3[3].1.min_x() + 10.0, 15.0);
        view.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(p3_mid, MouseButton::Middle)),
            bounds,
        );
        assert_eq!(view.model.groups[0].tabs.len(), 3);

        // Fixed & Shrink sizing modes + Wrap Tabs multi-row height
        view.tab_sizing = TabSizingMode::Fixed;
        view.fixed_tab_width = 150.0;
        let fixed_rects = view.tab_rects_for_group(0, bounds, &font);
        assert_eq!(fixed_rects[0].1.width(), 150.0);

        // Manual horizontal scroll via ScrollWheel over overflowing tab bar
        assert!(view.tab_scrollbar_rects(0, bounds, &font).is_some());
        view.handle_event(
            &InputEvent::ScrollWheel(ScrollEvent::new(Point::new(100.0, 15.0), 0.0, 2.0)),
            bounds,
        );
        assert!(view.group_tab_scroll.get(&0).copied().unwrap_or(0.0) > 0.0);

        // Wrap tabs increases tab bar height to 2 rows (70px)
        view.wrap_tabs = true;
        assert!(view.tab_bar_height_for_group(0, bounds.width(), &font) >= 70.0);
    }

    #[test]
    fn test_group_lock_split_in_group_compare_and_reopen_closed_editor() {
        let mut view = EditorAreaView::default();
        let tmp = std::env::temp_dir().join(format!(
            "rustcode_m51_editor_test_{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let file_path = tmp.join("sample.rs");
        std::fs::write(&file_path, "fn saved() {}\n").unwrap();
        let file_uri = rustcode_platform::path_to_file_uri(&file_path);

        view.open_file(&file_uri, "sample.rs", "fn modified() {}\n", false);

        // Compare with Saved & Compare with Clipboard
        let saved_spec = view.build_compare_with_saved(0).unwrap();
        assert_eq!(saved_spec.original, "fn saved() {}\n");
        assert_eq!(saved_spec.modified, "fn modified() {}\n");
        let clip_uri = view.compare_active_with_clipboard("fn clip() {}\n").unwrap();
        assert!(view.diff_editors.contains_key(&clip_uri));
        // Close the diff tab to return to sample.rs
        let diff_idx = view.model.groups[0]
            .tabs
            .iter()
            .position(|t| t.uri == clip_uri)
            .unwrap();
        view.close_tab_in_group(0, diff_idx);

        // Split-in-Group creates a shared-document side-by-side pane
        assert!(view.toggle_split_in_group(0));
        assert!(view.is_split_in_group(0));
        assert!(!view.toggle_split_in_group(0));
        assert!(!view.is_split_in_group(0));

        // Locking group 0 routes new file opens into a newly created unlocked group 1
        assert!(view.lock_group(0));
        assert!(view.is_group_locked(0));
        view.open_file("untitled:Untitled-1", "Untitled-1", "let secret = 42;\nlet y = 99;\n", false);
        assert_eq!(view.model.groups.len(), 2);
        let new_gid = view.model.active_group_id();
        assert_ne!(new_gid, 0);

        // Set cursor, scroll, language, and pin on untitled tab, then close & reopen!
        if let Some(ed) = view.editor_for_group_mut(new_gid, "untitled:Untitled-1") {
            ed.set_primary_position(Position::new(1, 5));
            ed.scroll_top = 12.0;
            if let Some(doc) = &ed.document {
                doc.write().language_id = "rust".to_string();
            }
        }
        view.pin_tab_in_group(new_gid, 0);
        // Keep group 1 alive by opening another tab in group 1 before closing Untitled-1
        view.open_file("untitled:Untitled-2", "Untitled-2", "keep", false);
        let untitled_idx = view
            .model
            .group_by_id(new_gid)
            .unwrap()
            .tabs
            .iter()
            .position(|t| t.uri == "untitled:Untitled-1")
            .unwrap();
        assert!(view.close_tab_in_group(new_gid, untitled_idx));

        let reopened = view.reopen_closed_editor().expect("reopened closed editor");
        assert_eq!(reopened.group_id, new_gid);
        assert!(reopened.is_pinned);
        assert_eq!(reopened.language_id.as_deref(), Some("rust"));
        assert_eq!(
            reopened.untitled_content.as_deref(),
            Some("let secret = 42;\nlet y = 99;\n")
        );
        let restored_ed = view
            .editor_for_group(new_gid, "untitled:Untitled-1")
            .expect("restored editor");
        assert_eq!(restored_ed.text(), "let secret = 42;\nlet y = 99;\n");
        assert_eq!(restored_ed.primary_position(), Position::new(1, 5));
        assert_eq!(restored_ed.scroll_top, 12.0);
        assert!(view
            .model
            .group_by_id(new_gid)
            .unwrap()
            .tabs
            .iter()
            .any(|t| t.uri == "untitled:Untitled-1" && t.is_pinned));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_editor_area_breadcrumbs_picker_overlay_input_cursor_and_no_editor_fallthrough() {
        use rustcode_platform::keybindings::Modifiers;
        use rustcode_platform::render::{KeyCode, KeyEvent, MouseButton, MouseEvent, MouseMoveEvent};

        let mut view = EditorAreaView::new(EditorArea::new());
        let bounds = Rect::from_xywh(0.0, 0.0, 900.0, 600.0);
        let ws = Workspace::from_folder(PathBuf::from("/demo"));
        let src = "pub fn alpha() {}\npub fn beta() {}\npub fn gamma() {}\n";
        view.open_file("file:///demo/src/lib.rs", "lib.rs", src, false);
        view.sync_breadcrumbs(Some(&ws));

        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();
        view.render(bounds, &theme, &font, &mut Scene::new());

        // 1. Ctrl+Shift+. opens breadcrumb picker inside EditorAreaView
        let mut cs = Modifiers::none();
        cs.ctrl = true;
        cs.shift = true;
        assert_eq!(
            view.handle_event(&InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('.'), cs)), bounds),
            EventResult::Consumed
        );
        assert!(view.breadcrumbs.is_picker_open());

        // 2. Typing filter text "gam" must NOT mutate the underlying editor text!
        for ch in "gam".chars() {
            assert_eq!(
                view.handle_event(
                    &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char(ch), Modifiers::none())),
                    bounds,
                ),
                EventResult::Consumed
            );
        }
        assert_eq!(view.active_editor().unwrap().text(), src);
        assert_eq!(view.breadcrumbs.picker.filter_query, "gam");

        // 3. Cursor shape over picker dropdown is Pointer, and clicking the rendered entry navigates to gamma (line 2)
        let bc_rect = view.breadcrumbs_rect(bounds).unwrap();
        let pr = view
            .group_breadcrumbs
            .get(&0)
            .unwrap()
            .picker_rect(bc_rect, bounds, &font)
            .expect("picker dropdown rect");
        let item_point = Point::new(pr.min_x() + 16.0, pr.min_y() + 4.0 + 24.0 + 10.0);
        assert_eq!(view.cursor_shape_at(item_point, bounds), CursorShape::Pointer);
        assert_eq!(
            view.handle_event(
                &InputEvent::MouseMove(MouseMoveEvent { position: item_point }),
                bounds,
            ),
            EventResult::Consumed
        );
        assert_eq!(
            view.handle_event(
                &InputEvent::MouseDown(MouseEvent::new(item_point, MouseButton::Left)),
                bounds,
            ),
            EventResult::Consumed
        );
        assert!(!view.breadcrumbs.is_picker_open());
        assert_eq!(view.active_editor().unwrap().primary_position().line, 2);

        // 4. Reopen via Ctrl+Shift+. and click outside the dropdown -> closes picker without moving cursor
        assert_eq!(
            view.handle_event(&InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('.'), cs)), bounds),
            EventResult::Consumed
        );
        assert!(view.breadcrumbs.is_picker_open());
        let outside = Point::new(bounds.max_x() - 20.0, bounds.max_y() - 20.0);
        assert_eq!(
            view.handle_event(
                &InputEvent::MouseDown(MouseEvent::new(outside, MouseButton::Left)),
                bounds,
            ),
            EventResult::Consumed
        );
        assert!(!view.breadcrumbs.is_picker_open());
        assert_eq!(view.active_editor().unwrap().primary_position().line, 2);
    }

    #[test]
    fn test_breadcrumbs_visibility_and_focus_and_select_gating() {
        let mut view = EditorAreaView::new(EditorArea::new());
        let ws = Workspace::from_folder(PathBuf::from("/demo"));

        // No open tab -> breadcrumbs are neither possible nor visible, and focus_and_select refuses.
        assert!(!view.breadcrumbs_possible());
        assert!(!view.breadcrumbs_visible());
        assert!(!view.focus_and_select_breadcrumbs());
        assert!(!view.is_breadcrumb_picker_open());

        // Open file with breadcrumbs enabled -> possible + visible, focus_and_select opens & mirrors picker.
        view.open_file("file:///demo/src/lib.rs", "lib.rs", "pub fn alpha() {}\n", false);
        view.sync_breadcrumbs(Some(&ws));
        assert!(view.breadcrumbs_possible());
        assert!(view.breadcrumbs_visible());
        assert!(view.focus_and_select_breadcrumbs());
        assert!(view.is_breadcrumb_picker_open());
        assert!(view.breadcrumbs.is_picker_open());

        // Disabling breadcrumbs closes picker and prevents opening hidden picker state.
        view.set_breadcrumbs_enabled(false);
        assert!(view.breadcrumbs_possible());
        assert!(!view.breadcrumbs_visible());
        assert!(!view.is_breadcrumb_picker_open());
        assert!(!view.focus_and_select_breadcrumbs());
        assert!(!view.is_breadcrumb_picker_open());
        assert!(!view.breadcrumbs.is_picker_open());

        // Re-enabling immediately allows focus_and_select_breadcrumbs to open the picker.
        view.set_breadcrumbs_enabled(true);
        assert!(view.breadcrumbs_visible());
        assert!(view.focus_and_select_breadcrumbs());
        assert!(view.is_breadcrumb_picker_open());
        assert!(view.breadcrumbs.is_picker_open());
    }

    #[test]
    fn test_locked_group_badge_does_not_overlap_tab_scroll_buttons() {
        use rustcode_platform::render::{MouseButton, MouseEvent};

        let mut view = EditorAreaView::new(EditorArea::new());
        let bounds = Rect::from_xywh(0.0, 0.0, 420.0, 400.0);
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();

        for i in 0..8 {
            view.open_file(
                &format!("file:///demo/long_filename_{i}.rs"),
                &format!("long_filename_{i}.rs"),
                "fn main() {}\n",
                false,
            );
        }
        view.lock_group(0);
        view.render(bounds, &theme, &font, &mut Scene::new());

        let (track, thumb) = view
            .tab_scrollbar_rects(0, bounds, &font)
            .expect("overflowing locked group should have a tab scrollbar");
        let lock_rect = view
            .lock_badge_rect_for_group(0, bounds)
            .expect("locked group badge rect");
        assert!(
            track.max_x() <= lock_rect.min_x(),
            "tab scrollbar ({:?}) must not overlap lock badge ({:?})",
            track,
            lock_rect
        );
        assert!(thumb.max_x() <= track.max_x() + 0.01);

        // Clicking the left end of the track scrolls back left (active tab is at far right)
        let before = view.tab_scroll_offset(0, bounds.width() - (TITLE_ACTIONS_W + LOCK_BADGE_W), &font);
        assert_eq!(
            view.handle_event(
                &InputEvent::MouseDown(MouseEvent::new(
                    Point::new(track.min_x() + 2.0, track.min_y() + 1.0),
                    MouseButton::Left,
                )),
                bounds,
            ),
            EventResult::Consumed
        );
        let after = view.tab_scroll_offset(0, bounds.width() - (TITLE_ACTIONS_W + LOCK_BADGE_W), &font);
        assert!(after < before);
    }

    #[test]
    fn test_resolve_tab_drop_target_uses_last_rendered_ui_font() {
        let mut view = EditorAreaView::new(EditorArea::new());
        let theme = WorkbenchThemeStyles::dark_default();
        let bounds = Rect::from_xywh(0.0, 0.0, 1200.0, 600.0);
        for name in [
            "first_long_tab_name.rs",
            "second_long_tab_name.rs",
            "third_long_tab_name.rs",
            "fourth_long_tab_name.rs",
        ] {
            view.open_file(&format!("file:///proj/{name}"), name, "fn main() {}\n", false);
        }

        let ui_font = FontMetrics::new("Segoe UI", 9.0);
        let mono_font = FontMetrics::default_monospace();
        view.render_with_fonts(bounds, &theme, &ui_font, &mono_font, &mut Scene::new());

        let ui_tabs = view.tab_rects_for_group(0, bounds, &ui_font);
        let mono_tabs = view.tab_rects_for_group(0, bounds, &mono_font);
        let (_, ui_tab3, _) = ui_tabs[3];
        let (_, mono_tab2, _) = mono_tabs[2];
        let probe = Point::new(ui_tab3.min_x() + 4.0, bounds.min_y() + 16.0);
        assert!(
            mono_tab2.contains(probe),
            "probe ({probe:?}) inside narrower UI tab 3 ({ui_tab3:?}) should fall inside stale monospace tab 2 ({mono_tab2:?})"
        );
        assert_eq!(
            view.resolve_tab_drop_target(bounds, probe),
            Some(TabDropZone::ReorderTab {
                group_id: 0,
                target_index: 3,
            })
        );
    }

    #[test]
    fn test_focus_editor_group_at_index_creates_next_and_uses_grid_order() {
        let mut area = EditorArea::new();
        assert_eq!(area.groups.len(), 1);

        // Ctrl+3 with only 1 group is a no-op (does not spawn multiple empty groups).
        assert!(!area.focus_editor_group_at_index(2));
        assert_eq!(area.groups.len(), 1);

        // Ctrl+2 with 1 group creates the 2nd empty group and focuses it.
        assert!(area.focus_second_editor_group());
        assert_eq!(area.groups.len(), 2);
        let second_id = area.active_group_id();
        assert_ne!(second_id, 0);
        assert!(area.current_group_ref().tabs.is_empty());

        // Ctrl+3..Ctrl+8 sequentially grow up to 8 groups.
        for idx in 2..8 {
            assert!(area.focus_editor_group_at_index(idx));
            assert_eq!(area.groups.len(), idx + 1);
        }
        assert_eq!(area.group_ids_in_grid_order().len(), 8);

        // Ctrl+1 returns to the first group in grid order; Ctrl+9 focuses the last without adding.
        assert!(area.focus_first_editor_group());
        assert_eq!(area.active_group_id(), 0);
        assert!(area.focus_last_editor_group());
        assert_eq!(
            area.active_group_id(),
            *area.group_ids_in_grid_order().last().unwrap()
        );
        assert_eq!(area.groups.len(), 8);

        // Splitting left places the new group before group 0 in GRID_APPEARANCE order.
        let mut view = EditorAreaView::default();
        view.open_file("file:///a.rs", "a.rs", "fn a() {}\n", false);
        let left_id = view.split_left();
        assert_eq!(view.model.group_ids_in_grid_order(), vec![left_id, 0]);
        assert!(view.focus_second_editor_group());
        assert_eq!(view.model.active_group_id(), 0);
        assert!(view.focus_first_editor_group());
        assert_eq!(view.model.active_group_id(), left_id);

        // View-level lazy creation seeds per-group breadcrumbs.
        assert!(view.focus_editor_group_at_index(2));
        let third_id = view.model.active_group_id();
        assert!(view.group_breadcrumbs.contains_key(&third_id));
        assert_eq!(view.last_action, Some(EditorAreaAction::GroupFocused(third_id)));
    }

    #[test]
    fn test_close_active_empty_group_collapses_split_and_keeps_last_group() {
        let mut view = EditorAreaView::default();
        // Single empty group must stay open.
        assert!(!view.close_active_empty_group());
        assert_eq!(view.group_count(), 1);

        // Open a file in group 0, then create an empty 2nd split via Ctrl+2.
        view.open_file("file:///main.rs", "main.rs", "fn main() {}\n", false);
        assert!(view.focus_second_editor_group());
        let empty_gid = view.model.active_group_id();
        assert_eq!(view.group_count(), 2);
        assert!(view.model.current_group_ref().tabs.is_empty());

        // Ctrl+W on the empty split closes it and restores focus to group 0.
        assert!(view.close_active_empty_group());
        assert_eq!(view.group_count(), 1);
        assert_eq!(view.model.active_group_id(), 0);
        assert_eq!(view.last_action, Some(EditorAreaAction::GroupClosed(empty_gid)));

        // Non-empty split group is NOT closed by close_active_empty_group.
        let _ = view.split_right();
        assert_eq!(view.group_count(), 2);
        assert!(!view.close_active_empty_group());
        assert_eq!(view.group_count(), 2);
    }

    #[test]
    fn test_spatial_group_focus_uses_geometry_not_creation_order() {
        let mut area = EditorArea::new();
        let middle = area.active_group_id();
        let right = area.split_right();
        assert!(area.focus_group(middle));
        // Created LAST, positioned FIRST (leftmost): Vec order is [middle, right, left].
        let left = area.split_left();
        assert_eq!(
            area.groups.iter().map(|g| g.id).collect::<Vec<_>>(),
            vec![middle, right, left]
        );
        assert_eq!(area.group_ids_in_grid_order(), vec![left, middle, right]);

        assert!(area.focus_group(middle));
        assert!(area.focus_left_group());
        assert_eq!(area.active_group_id(), left);
        assert!(!area.focus_left_group());

        assert!(area.focus_right_group());
        assert_eq!(area.active_group_id(), middle);
        assert!(area.focus_right_group());
        assert_eq!(area.active_group_id(), right);
        assert!(!area.focus_right_group());

        // 2x2 Grid navigation in all four directions.
        assert!(area.apply_editor_layout(EditorLayoutPreset::TwoByTwoGrid));
        let order = area.group_ids_in_grid_order();
        assert_eq!(order.len(), 4);
        let (tl, tr, bl, br) = (order[0], order[1], order[2], order[3]);
        assert!(area.focus_group(tl));
        assert!(!area.focus_left_group());
        assert!(!area.focus_up_group());
        assert!(area.focus_right_group());
        assert_eq!(area.active_group_id(), tr);
        assert!(area.focus_down_group());
        assert_eq!(area.active_group_id(), br);
        assert!(!area.focus_right_group());
        assert!(!area.focus_down_group());
        assert!(area.focus_left_group());
        assert_eq!(area.active_group_id(), bl);
        assert!(area.focus_up_group());
        assert_eq!(area.active_group_id(), tl);

        // Asymmetric T-layout: tall left pane beside top-right (30%) and bottom-right (70%).
        let mut t_area = EditorArea::new();
        let tall_left = t_area.active_group_id();
        let top_right = t_area.split_right();
        let bottom_right = t_area.split_down();
        if let EditorGridNode::Split { second, .. } = &mut t_area.grid {
            if let EditorGridNode::Split { ratio, .. } = second.as_mut() {
                *ratio = 0.3;
            }
        }
        assert!(t_area.focus_group(tall_left));
        assert!(t_area.focus_right_group());
        assert_eq!(t_area.active_group_id(), bottom_right);
        assert!(t_area.focus_left_group());
        assert_eq!(t_area.active_group_id(), tall_left);

        // Equal overlap deterministically picks top-most pane.
        if let EditorGridNode::Split { second, .. } = &mut t_area.grid {
            if let EditorGridNode::Split { ratio, .. } = second.as_mut() {
                *ratio = 0.5;
            }
        }
        assert!(t_area.focus_right_group());
        assert_eq!(t_area.active_group_id(), top_right);
    }

    #[test]
    fn test_split_directions_and_editor_layout_presets() {
        let mut view = EditorAreaView::default();
        view.open_file("file:///a.rs", "a.rs", "fn a() {}\n", false);
        view.open_file("file:///b.rs", "b.rs", "fn b() {}\n", false);
        // Active tab is b.rs (index 1); split inactive a.rs (index 0) to the left.
        let left_gid = view
            .split_tab(Some((0, 0)), GroupDirection::Left)
            .expect("split inactive tab left");
        let bounds = Rect::from_xywh(0.0, 0.0, 908.0, 600.0);
        let rects = view.model.compute_group_rects(bounds);
        let left_rect = rects.iter().find(|(id, _)| *id == left_gid).unwrap().1;
        let orig_rect = rects.iter().find(|(id, _)| *id == 0).unwrap().1;
        assert!(left_rect.max_x() < orig_rect.min_x());
        assert_eq!(
            view.model.group_by_id(0).unwrap().active_tab().unwrap().title,
            "b.rs"
        );
        assert_eq!(
            view.model.group_by_id(left_gid).unwrap().active_tab().unwrap().title,
            "a.rs"
        );
        assert!(view.editor_for_group(left_gid, "file:///a.rs").is_some());

        // Split up places the new group above the active one.
        let up_gid = view.split_up();
        let rects_up = view.model.compute_group_rects(bounds);
        let up_r = rects_up.iter().find(|(id, _)| *id == up_gid).unwrap().1;
        let below_r = rects_up.iter().find(|(id, _)| *id == left_gid).unwrap().1;
        assert!(up_r.max_y() < below_r.min_y());

        // ThreeColumns merges tabs into first group and balances columns to ~1/3 each.
        assert!(view.apply_editor_layout(EditorLayoutPreset::ThreeColumns));
        assert_eq!(view.group_count(), 3);
        let col_rects = view.model.compute_group_rects(bounds);
        assert_eq!(col_rects.len(), 3);
        let widths: Vec<f32> = col_rects.iter().map(|(_, r)| r.width()).collect();
        assert!((widths[0] - widths[1]).abs() < 4.0, "widths={widths:?}");
        assert!((widths[1] - widths[2]).abs() < 1.0, "widths={widths:?}");
        assert_eq!(view.tab_count(), 2);
        assert!(view.any_editor_for_uri("file:///a.rs").is_some());
        assert!(view.any_editor_for_uri("file:///b.rs").is_some());

        assert!(view.apply_editor_layout(EditorLayoutPreset::TwoRows));
        assert_eq!(view.group_count(), 2);
        assert!(view.apply_editor_layout(EditorLayoutPreset::Single));
        assert_eq!(view.group_count(), 1);
    }

    #[test]
    fn test_tab_navigation_mru_and_move_within_and_across_groups() {
        let mut view = EditorAreaView::default();
        assert!(!view.open_editor_at_index(0));
        assert!(!view.open_last_editor_in_group());
        assert!(!view.next_editor_in_group());

        view.open_file("file:///a.rs", "a.rs", "a", false);
        assert!(!view.next_editor_in_group());
        // Single-tab group with no neighbor must not perform a pointless split-and-collapse.
        assert!(!view.move_active_editor_to_right_group());
        assert_eq!(view.group_count(), 1);
        assert_eq!(view.model.active_group_id(), 0);

        view.open_file("file:///b.rs", "b.rs", "b", false);
        view.open_file("file:///c.rs", "c.rs", "c", false);

        // Alt+1 / Alt+0 / out-of-bounds
        assert!(view.open_editor_at_index(0));
        assert_eq!(view.model.current_group_ref().active_tab().unwrap().title, "a.rs");
        assert!(!view.open_editor_at_index(9));
        assert!(view.open_last_editor_in_group());
        assert_eq!(view.model.current_group_ref().active_tab().unwrap().title, "c.rs");

        // Next/previous wrap around in group.
        assert!(view.next_editor_in_group());
        assert_eq!(view.model.current_group_ref().active_tab().unwrap().title, "a.rs");
        assert!(view.previous_editor_in_group());
        assert_eq!(view.model.current_group_ref().active_tab().unwrap().title, "c.rs");

        // MRU order: [c, a, b] -> next_mru jumps to a, previous_mru jumps to least-recent b.
        assert!(view.next_mru_editor_in_group());
        assert_eq!(view.model.current_group_ref().active_tab().unwrap().title, "a.rs");
        assert!(view.previous_mru_editor_in_group());
        assert_eq!(view.model.current_group_ref().active_tab().unwrap().title, "b.rs");

        // Move tab left/right respects pinned boundary.
        assert_eq!(view.pin_editor(Some((0, 0))), Some(0)); // pin a.rs
        assert!(view.open_editor_at_index(1)); // b.rs
        assert!(!view.move_active_tab_left()); // blocked by pinned a.rs
        assert!(view.move_active_tab_right());
        let titles: Vec<&str> = view.model.current_group_ref().tabs.iter().map(|t| t.title.as_str()).collect();
        assert_eq!(titles, vec!["a.rs", "c.rs", "b.rs"]);

        // Moving active tab right from a multi-tab group splits a new group on the right.
        assert!(view.move_active_editor_to_right_group());
        assert_eq!(view.group_count(), 2);
        let right_gid = view.model.active_group_id();
        assert_eq!(view.model.group_by_id(right_gid).unwrap().tabs[0].title, "b.rs");

        // Moving pinned a.rs into right_gid keeps it at index 0 (pinned zone).
        assert!(view.focus_first_editor_group());
        assert!(view.open_editor_at_index(0)); // pinned a.rs
        assert!(view.move_active_editor_to_last_group());
        let right_tabs = &view.model.group_by_id(right_gid).unwrap().tabs;
        assert_eq!(right_tabs[0].title, "a.rs");
        assert!(right_tabs[0].is_pinned);
        assert_eq!(right_tabs[1].title, "b.rs");

        // Move back to first group.
        assert!(view.move_active_editor_to_first_group());
        assert_eq!(view.model.active_group_id(), 0);

        // Moving a pinned tab onto an existing unpinned tab of the same URI preserves `is_pinned`
        // (both on EditorAreaView::move_tab_to_group and EditorArea::move_active_editor_to_group).
        assert!(view.focus_group(right_gid));
        view.open_file("file:///a.rs", "a.rs", "a", false); // unpinned at index 1 after b.rs
        assert!(!view.model.group_by_id(right_gid).unwrap().tabs[1].is_pinned);
        assert!(view.focus_group(0));
        assert!(view.open_editor_at_index(0)); // pinned a.rs
        assert!(view.move_active_editor_to_last_group());
        let merged_tabs = &view.model.group_by_id(right_gid).unwrap().tabs;
        assert_eq!(merged_tabs.len(), 2);
        assert_eq!(merged_tabs[0].title, "a.rs");
        assert!(merged_tabs[0].is_pinned);
        assert_eq!(view.model.group_by_id(right_gid).unwrap().active_tab_index, Some(0));

        let mut area = EditorArea::new();
        area.current_group().open_tab("file:///x.rs", "x.rs", false);
        area.current_group().open_tab("file:///y.rs", "y.rs", false);
        let g2 = area.split_right(); // contains y.rs (unpinned)
        assert!(area.focus_group(g2));
        area.current_group().open_tab("file:///x.rs", "x.rs", false); // unpinned at index 1
        assert!(area.focus_group(0));
        assert_eq!(area.pin_editor(Some((0, 0))), Some(0)); // pin x.rs in group 0
        assert!(area.open_editor_at_index(0));
        assert!(area.move_active_editor_to_right_group());
        let g2_tabs = &area.group_by_id(g2).unwrap().tabs;
        assert_eq!(g2_tabs[0].uri, "file:///x.rs");
        assert!(g2_tabs[0].is_pinned);
        assert_eq!(area.group_by_id(g2).unwrap().active_tab_index, Some(0));
    }

    #[test]
    fn extension_page_has_no_breadcrumb_path() {
        let mut area = EditorAreaView::default();
        let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 600.0);
        area.open_file("file:///w/a.rs", "a.rs", "fn a() {}\n", false);
        assert!(area.breadcrumbs_rect(bounds).is_some());

        let detail = crate::extensions_view::ExtensionDetailView::new(
            "dracula-theme.theme-dracula",
            "Dracula Theme Official",
            "Dracula Theme",
            "2.25.1",
            "",
        );
        area.open_extension_detail(
            "extension-detail:dracula-theme.theme-dracula",
            "Extension: Dracula Theme Official",
            detail,
        );
        assert!(area.breadcrumbs_rect(bounds).is_none());
        let mut scene = Scene::new();
        area.render(bounds, &WorkbenchThemeStyles::dark_default(), &FontMetrics::default_monospace(), &mut scene);
        assert!(!scene.contains_text("extension-detail:"));
    }

    #[test]
    fn test_tab_context_menu_targeting_and_actions() {
        let mut view = EditorAreaView::default();
        let bounds = Rect::from_xywh(0.0, 0.0, 900.0, 400.0);
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();

        view.open_file("file:///proj/p.rs", "p.rs", "p", false);
        view.open_file("file:///proj/a.rs", "a.rs", "a", false);
        view.open_file("file:///proj/b.rs", "b.rs", "b", false);
        view.open_file("file:///proj/c.rs", "c.rs", "c", true); // preview & active
        assert_eq!(view.pin_editor(Some((0, 0))), Some(0));
        view.model.groups[0].set_dirty(2, true); // b.rs dirty

        view.render(bounds, &theme, &font, &mut Scene::new());
        let tab_rects = view.tab_rects_for_group(0, bounds, &font);
        let a_rect = tab_rects[1].1;

        // Right-clicking inactive tab a.rs captures target without changing active tab (c.rs).
        let res = view.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(
                Point::new(a_rect.min_x() + 12.0, a_rect.min_y() + 14.0),
                MouseButton::Right,
            )),
            bounds,
        );
        assert_eq!(res, EventResult::Consumed);
        assert_eq!(view.context_menu_tab, Some((0, 1)));
        assert_eq!(view.model.current_group_ref().active_tab().unwrap().title, "c.rs");

        // Explicit target resolves inactive tab path; None still resolves active tab path.
        let target_path = view.active_or_target_tab_path(Some((0, 1))).unwrap();
        assert!(target_path.to_string_lossy().ends_with("a.rs"));
        let active_path = view.active_or_target_tab_path(None).unwrap();
        assert!(active_path.to_string_lossy().ends_with("c.rs"));

        // Keep open promotes preview tab c.rs (do this before opening untitled so c.rs isn't replaced).
        assert!(view.tab_is_preview(Some((0, 3))));
        assert!(view.keep_editor_open(Some((0, 3))));
        assert!(!view.tab_is_preview(Some((0, 3))));

        // Untitled and virtual tabs return None for file path.
        view.model.groups[0].open_tab("untitled:Untitled-1", "Untitled-1", false);
        let untitled_idx = view.model.groups[0].tabs.len() - 1;
        assert_eq!(untitled_idx, 4);
        assert_eq!(view.active_or_target_tab_path(Some((0, untitled_idx))), None);
        view.model.groups[0].close_tab(untitled_idx);
        assert!(view.open_editor_at_index(3)); // restore c.rs active

        // tabs_to_close_other / tabs_to_close_right skip pinned p.rs.
        let (others, keep) = view.tabs_to_close_other(Some((0, 1)));
        assert_eq!(keep, Some((0, "file:///proj/a.rs".to_string())));
        assert_eq!(
            others,
            vec![
                (0, "file:///proj/b.rs".to_string()),
                (0, "file:///proj/c.rs".to_string()),
            ]
        );
        let (right, keep_r) = view.tabs_to_close_right(Some((0, 1)));
        assert_eq!(keep_r, Some((0, "file:///proj/a.rs".to_string())));
        assert_eq!(right.len(), 2);

        // When the active tab to the right of anchor is pinned, keep_active stays on it (not shifted).
        view.model.groups[0].open_tab("file:///proj/p2.rs", "p2.rs", false);
        let p2_pinned_idx = view.pin_editor(Some((0, 4))).unwrap();
        assert_eq!(p2_pinned_idx, 1);
        assert!(view.open_editor_at_index(1)); // active = p2.rs (pinned, right of p.rs at 0)
        let (right_pinned, keep_pinned) = view.tabs_to_close_right(Some((0, 0)));
        assert_eq!(keep_pinned, Some((0, "file:///proj/p2.rs".to_string())));
        assert!(!right_pinned.iter().any(|(_, u)| u == "file:///proj/p2.rs"));
        assert!(view.close_tab_in_group(0, 1)); // remove p2.rs so remaining indices stay [p, a, b, c]

        // Close saved skips pinned p.rs and dirty b.rs, closing a.rs and c.rs.
        assert_eq!(view.close_saved_editors_in_group(0), 2);
        let remaining: Vec<&str> = view.model.groups[0]
            .tabs
            .iter()
            .map(|t| t.title.as_str())
            .collect();
        assert_eq!(remaining, vec!["p.rs", "b.rs"]);

        // Toggle pin unpins p.rs.
        assert!(view.tab_is_pinned(Some((0, 0))));
        assert_eq!(view.toggle_pin_editor(Some((0, 0))), Some(0));
        assert!(!view.tab_is_pinned(Some((0, 0))));

        // Close to the right from p.rs removes b.rs.
        assert_eq!(view.close_editors_to_the_right(Some((0, 0))), 1);
        assert_eq!(view.model.groups[0].tabs.len(), 1);
    }

    #[test]
    fn test_tab_trailing_icon_matrix_and_hover_rendering() {
        use rustcode_platform::render::MouseMoveEvent;

        // Unpinned clean
        assert_eq!(tab_trailing_icon(false, false, false, false, false), "");
        assert_eq!(tab_trailing_icon(true, false, false, false, false), "$(close)");
        assert_eq!(tab_trailing_icon(false, false, false, true, false), "$(close)");
        assert_eq!(tab_trailing_icon(true, false, false, true, true), "$(close)");

        // Unpinned dirty
        assert_eq!(tab_trailing_icon(false, true, false, false, false), "$(circle-filled)");
        assert_eq!(tab_trailing_icon(true, true, false, false, false), "$(circle-filled)");
        assert_eq!(tab_trailing_icon(false, true, false, true, false), "$(close)");
        assert_eq!(tab_trailing_icon(true, true, false, true, true), "$(close)");

        // Pinned clean
        assert_eq!(tab_trailing_icon(false, false, true, false, false), "$(pinned)");
        assert_eq!(tab_trailing_icon(true, false, true, true, false), "$(pinned)");
        assert_eq!(tab_trailing_icon(false, false, true, true, true), "$(unpin)");

        // Pinned dirty (preserves pinned-dirty at rest & tab-body hover; unpin on pin-button hover)
        assert_eq!(tab_trailing_icon(false, true, true, false, false), "$(pinned-dirty)");
        assert_eq!(tab_trailing_icon(true, true, true, true, false), "$(pinned-dirty)");
        assert_eq!(tab_trailing_icon(false, true, true, true, true), "$(unpin)");

        let mut view = EditorAreaView::default();
        let bounds = Rect::from_xywh(0.0, 0.0, 900.0, 400.0);
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();

        view.open_file("file:///pinned_dirty.rs", "pinned_dirty.rs", "p", false);
        view.open_file("file:///inactive.rs", "inactive.rs", "i", false);
        view.open_file("file:///active.rs", "active.rs", "a", false);
        assert_eq!(view.pin_tab_in_group(0, 0), Some(0));
        view.model.groups[0].set_dirty(0, true);

        let count_glyph = |scene: &Scene, ch: char| -> usize {
            scene
                .glyph_runs()
                .into_iter()
                .filter(|g| g.text.contains(ch))
                .count()
        };

        // Unhovered: only active.rs draws close ('\u{ea76}'); pinned_dirty draws '\u{ebb2}'.
        let mut s0 = Scene::new();
        view.render(bounds, &theme, &font, &mut s0);
        assert_eq!(count_glyph(&s0, '\u{ea76}'), 1);
        assert_eq!(count_glyph(&s0, '\u{ebb2}'), 1);
        assert_eq!(count_glyph(&s0, '\u{ec9e}'), 0);

        let rects = view.tab_rects_for_group(0, bounds, &font);
        let (_, pinned_rect, pinned_close_x) = rects[0];
        let (_, inactive_rect, _) = rects[1];

        // Hover over inactive.rs body -> close button appears on both active and hovered tabs.
        let r1 = view.handle_event(
            &InputEvent::MouseMove(MouseMoveEvent {
                position: Point::new(inactive_rect.min_x() + 10.0, inactive_rect.min_y() + 15.0),
            }),
            bounds,
        );
        assert_eq!(r1, EventResult::Consumed);
        assert_eq!(view.hovered_tab, Some((0, 1)));
        assert_eq!(view.hovered_close_button, None);
        let mut s1 = Scene::new();
        view.render(bounds, &theme, &font, &mut s1);
        assert_eq!(count_glyph(&s1, '\u{ea76}'), 2);

        // Hover over pinned_dirty.rs pin button -> shows unpin glyph ('\u{ec9e}').
        let r2 = view.handle_event(
            &InputEvent::MouseMove(MouseMoveEvent {
                position: Point::new(pinned_close_x + 4.0, pinned_rect.min_y() + 15.0),
            }),
            bounds,
        );
        assert_eq!(r2, EventResult::Consumed);
        assert_eq!(view.hovered_tab, Some((0, 0)));
        assert_eq!(view.hovered_close_button, Some((0, 0)));
        let mut s2 = Scene::new();
        view.render(bounds, &theme, &font, &mut s2);
        assert_eq!(count_glyph(&s2, '\u{ec9e}'), 1);

        // Out-of-bounds MouseMove clears both hover targets (prevents stuck hover).
        let r3 = view.handle_event(
            &InputEvent::MouseMove(MouseMoveEvent {
                position: Point::new(-10.0, -10.0),
            }),
            bounds,
        );
        assert_eq!(r3, EventResult::Consumed);
        assert!(!view.has_hover());
        assert!(!view.clear_hover());
    }

    #[test]
    fn test_tab_label_default_disambiguates_duplicate_filenames_and_clears_on_close() {
        let sep = std::path::MAIN_SEPARATOR;
        let mut view = EditorAreaView::default();
        assert_eq!(view.editor_label_format, EditorLabelFormat::Default);
        view.workspace_root = Some(PathBuf::from("/repo"));

        view.open_file(
            "file:///repo/crates/rustcode-workbench/src/explorer/mod.rs",
            "mod.rs",
            "// explorer\n",
            false,
        );
        // Unique filename has no description in default mode.
        assert_eq!(view.tab_description(0, 0), None);

        view.open_file(
            "file:///repo/crates/rustcode-workbench/src/scm/mod.rs",
            "mod.rs",
            "// scm\n",
            false,
        );
        view.open_file(
            "file:///repo/crates/rustcode-workbench/src/lib.rs",
            "lib.rs",
            "// lib\n",
            false,
        );

        assert_eq!(
            view.tab_description(0, 0).as_deref(),
            Some(format!("\u{2026}{sep}explorer").as_str())
        );
        assert_eq!(
            view.tab_description(0, 1).as_deref(),
            Some(format!("\u{2026}{sep}scm").as_str())
        );
        assert_eq!(view.tab_description(0, 2), None);

        // Closing one duplicate tab removes the disambiguation description from the remaining tab.
        assert!(view.close_tab_in_group(0, 1));
        assert_eq!(view.tab_description(0, 0), None);
        assert_eq!(view.tab_description(0, 1), None);

        // Also disambiguates without an open workspace.
        let mut no_ws_view = EditorAreaView::default();
        no_ws_view.open_file(
            "file:///crates/rustcode-workbench/src/explorer/mod.rs",
            "mod.rs",
            "",
            false,
        );
        no_ws_view.open_file(
            "file:///crates/rustcode-workbench/src/scm/mod.rs",
            "mod.rs",
            "",
            false,
        );
        assert_eq!(
            no_ws_view.tab_description(0, 0).as_deref(),
            Some(format!("\u{2026}{sep}explorer").as_str())
        );
        assert_eq!(
            no_ws_view.tab_description(0, 1).as_deref(),
            Some(format!("\u{2026}{sep}scm").as_str())
        );

        // Workspace-root file colliding with nested file shows `.\` / `./` vs parent folder.
        let mut root_view = EditorAreaView {
            workspace_root: Some(PathBuf::from("/repo")),
            ..EditorAreaView::default()
        };
        root_view.open_file("file:///repo/mod.rs", "mod.rs", "", false);
        root_view.open_file("file:///repo/src/mod.rs", "mod.rs", "", false);
        assert_eq!(
            root_view.tab_description(0, 0).as_deref(),
            Some(format!(".{sep}").as_str())
        );
        assert_eq!(root_view.tab_description(0, 1).as_deref(), Some("src"));

        // File-backed diff tabs with duplicate titles disambiguate too; untitled tabs stay clean.
        let mut diff_view = EditorAreaView::default();
        diff_view.open_diff(
            "diff://crates/rustcode-workbench/src/explorer/mod.rs",
            "mod.rs (Working Tree)",
            "a\n",
            "b\n",
        );
        diff_view.open_diff(
            "diff://crates/rustcode-workbench/src/scm/mod.rs",
            "mod.rs (Working Tree)",
            "c\n",
            "d\n",
        );
        diff_view.open_file("untitled:Untitled-1", "Untitled-1", "", false);
        assert_eq!(
            diff_view.tab_description(0, 0).as_deref(),
            Some(format!("\u{2026}{sep}explorer").as_str())
        );
        assert_eq!(
            diff_view.tab_description(0, 1).as_deref(),
            Some(format!("\u{2026}{sep}scm").as_str())
        );
        assert_eq!(diff_view.tab_description(0, 2), None);
    }

    #[test]
    fn test_tab_label_shorten_disambiguates_deeper_collisions_and_groups() {
        let sep = std::path::MAIN_SEPARATOR;

        // Same immediate parent folder name at deeper level (`pkg_a/src/mod.rs` vs `pkg_b/src/mod.rs`).
        let mut view = EditorAreaView {
            workspace_root: Some(PathBuf::from("/repo")),
            ..EditorAreaView::default()
        };
        view.open_file("file:///repo/pkg_a/src/mod.rs", "mod.rs", "", false);
        view.open_file("file:///repo/pkg_b/src/mod.rs", "mod.rs", "", false);
        assert_eq!(
            view.tab_description(0, 0).as_deref(),
            Some(format!("pkg_a{sep}\u{2026}").as_str())
        );
        assert_eq!(
            view.tab_description(0, 1).as_deref(),
            Some(format!("pkg_b{sep}\u{2026}").as_str())
        );

        // Shared prefix and shared immediate parent (`crates/pkg_a/src/mod.rs` vs `crates/pkg_b/src/mod.rs`).
        let mut nested = EditorAreaView {
            workspace_root: Some(PathBuf::from("/repo")),
            ..EditorAreaView::default()
        };
        nested.open_file("file:///repo/crates/pkg_a/src/mod.rs", "mod.rs", "", false);
        nested.open_file("file:///repo/crates/pkg_b/src/mod.rs", "mod.rs", "", false);
        assert_eq!(
            nested.tab_description(0, 0).as_deref(),
            Some(format!("\u{2026}{sep}pkg_a{sep}\u{2026}").as_str())
        );
        assert_eq!(
            nested.tab_description(0, 1).as_deref(),
            Some(format!("\u{2026}{sep}pkg_b{sep}\u{2026}").as_str())
        );

        // Direct parent vs nested folder with the same name (`src/mod.rs` vs `nested/src/mod.rs`).
        let mut direct_vs_nested = EditorAreaView {
            workspace_root: Some(PathBuf::from("/repo")),
            ..EditorAreaView::default()
        };
        direct_vs_nested.open_file("file:///repo/src/mod.rs", "mod.rs", "", false);
        direct_vs_nested.open_file("file:///repo/nested/src/mod.rs", "mod.rs", "", false);
        assert_eq!(direct_vs_nested.tab_description(0, 0).as_deref(), Some("src"));
        assert_eq!(
            direct_vs_nested.tab_description(0, 1).as_deref(),
            Some(format!("nested{sep}\u{2026}").as_str())
        );

        // Multi-root workspace prepends workspace folder name to disambiguate identical subpaths.
        let mut multi_ws_view = EditorAreaView::default();
        let ws = Workspace::from_folders(vec![PathBuf::from("/ws/app"), PathBuf::from("/ws/lib")]);
        multi_ws_view.set_workspace(Some(&ws));
        multi_ws_view.open_file("file:///ws/app/src/mod.rs", "mod.rs", "", false);
        multi_ws_view.open_file("file:///ws/lib/src/mod.rs", "mod.rs", "", false);
        assert_eq!(
            multi_ws_view.tab_description(0, 0).as_deref(),
            Some(format!("app{sep}\u{2026}").as_str())
        );
        assert_eq!(
            multi_ws_view.tab_description(0, 1).as_deref(),
            Some(format!("lib{sep}\u{2026}").as_str())
        );

        // Duplicate file names across separate editor groups do not disambiguate each other.
        let mut split_view = EditorAreaView::default();
        split_view.open_file("file:///repo/a/mod.rs", "mod.rs", "", false);
        assert!(split_view.focus_second_editor_group());
        let right_gid = split_view.model.active_group_id();
        split_view.open_file("file:///repo/b/mod.rs", "mod.rs", "", false);
        assert_eq!(split_view.group_count(), 2);
        assert_eq!(split_view.tab_description(0, 0), None);
        assert_eq!(split_view.tab_description(right_gid, 0), None);
    }

    #[test]
    fn test_tab_label_format_short_medium_long_modes() {
        let sep = std::path::MAIN_SEPARATOR;
        assert_eq!(EditorLabelFormat::from_str_lossy("default"), EditorLabelFormat::Default);
        assert_eq!(EditorLabelFormat::from_str_lossy("short"), EditorLabelFormat::Short);
        assert_eq!(EditorLabelFormat::from_str_lossy("MEDIUM"), EditorLabelFormat::Medium);
        assert_eq!(EditorLabelFormat::from_str_lossy(" long "), EditorLabelFormat::Long);
        assert_eq!(EditorLabelFormat::from_str_lossy("unknown"), EditorLabelFormat::Default);

        let mut view = EditorAreaView {
            workspace_root: Some(PathBuf::from("/repo")),
            ..EditorAreaView::default()
        };
        view.open_file(
            "file:///repo/crates/rustcode-workbench/src/explorer/mod.rs",
            "mod.rs",
            "",
            false,
        );
        view.open_file("file:///repo/Cargo.toml", "Cargo.toml", "", false);
        view.open_file("file:///external/tools/notes.txt", "notes.txt", "", false);
        view.open_file("untitled:Untitled-1", "Untitled-1", "", false);
        view.model.groups[0].open_tab("rustcode://settings", "Settings", false);

        // Default: no duplicates -> all None.
        assert_eq!(
            view.compute_group_tab_descriptions(&view.model.groups[0]),
            vec![None, None, None, None, None]
        );

        // Short: immediate parent folder name for file-backed tabs even without duplicates.
        view.editor_label_format = EditorLabelFormat::Short;
        assert_eq!(view.tab_description(0, 0).as_deref(), Some("explorer"));
        assert_eq!(view.tab_description(0, 1).as_deref(), Some("repo"));
        assert_eq!(view.tab_description(0, 2).as_deref(), Some("tools"));
        assert_eq!(view.tab_description(0, 3), None);
        assert_eq!(view.tab_description(0, 4), None);

        // Medium: workspace-relative parent directory, empty for root-level file, full path outside workspace.
        view.editor_label_format = EditorLabelFormat::Medium;
        assert_eq!(
            view.tab_description(0, 0).as_deref(),
            Some(format!("crates{sep}rustcode-workbench{sep}src{sep}explorer").as_str())
        );
        assert_eq!(view.tab_description(0, 1), None);
        assert_eq!(
            view.tab_description(0, 2).as_deref(),
            Some(format!("{sep}external{sep}tools").as_str())
        );
        assert_eq!(view.tab_description(0, 3), None);
        assert_eq!(view.tab_description(0, 4), None);

        // Long: full parent directory path regardless of workspace root.
        view.editor_label_format = EditorLabelFormat::Long;
        assert_eq!(
            view.tab_description(0, 0).as_deref(),
            Some(format!("{sep}repo{sep}crates{sep}rustcode-workbench{sep}src{sep}explorer").as_str())
        );
        assert_eq!(
            view.tab_description(0, 1).as_deref(),
            Some(format!("{sep}repo").as_str())
        );
        assert_eq!(
            view.tab_description(0, 2).as_deref(),
            Some(format!("{sep}external{sep}tools").as_str())
        );
        assert_eq!(view.tab_description(0, 3), None);
        assert_eq!(view.tab_description(0, 4), None);
    }

    #[test]
    fn test_tab_description_sizing_rendering_muted_color_and_close_button_bounds() {
        let sep = std::path::MAIN_SEPARATOR;
        let bounds = Rect::from_xywh(0.0, 0.0, 900.0, 400.0);
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();

        let mut view = EditorAreaView {
            workspace_root: Some(PathBuf::from("/repo")),
            ..EditorAreaView::default()
        };
        view.open_file(
            "file:///repo/crates/rustcode-workbench/src/explorer/mod.rs",
            "mod.rs",
            "// explorer\n",
            false,
        );
        let single_rects = view.tab_rects_for_group(0, bounds, &font);
        let single_tab_w = single_rects[0].1.width();

        view.open_file(
            "file:///repo/crates/rustcode-workbench/src/scm/mod.rs",
            "mod.rs",
            "// scm\n",
            false,
        );
        let dup_rects = view.tab_rects_for_group(0, bounds, &font);
        assert!(
            dup_rects[0].1.width() > single_tab_w,
            "duplicate tab width ({}) should grow to include folder description (single={})",
            dup_rects[0].1.width(),
            single_tab_w
        );
        assert!(
            dup_rects[1].1.width() > single_tab_w,
            "second duplicate tab width ({}) should grow to include folder description (single={})",
            dup_rects[1].1.width(),
            single_tab_w
        );

        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);

        let expected_desc_0 = format!("\u{2026}{sep}explorer");
        let expected_desc_1 = format!("\u{2026}{sep}scm");
        for (tab_idx, expected_desc) in [(0usize, expected_desc_0), (1usize, expected_desc_1)] {
            let (_, tab_rect, hit_close_x) = dup_rects[tab_idx];
            let close_glyph_x = tab_rect.max_x() - 20.0;
            let tab_runs: Vec<_> = scene
                .glyph_runs()
                .into_iter()
                .filter(|g| {
                    g.origin.y >= tab_rect.min_y()
                        && g.origin.y < tab_rect.max_y()
                        && g.origin.x >= tab_rect.min_x()
                        && g.origin.x < tab_rect.max_x()
                })
                .collect();

            let title_run = tab_runs
                .iter()
                .find(|g| g.text == "mod.rs")
                .expect("tab title glyph run should be rendered");
            let desc_run = tab_runs
                .iter()
                .find(|g| g.text == expected_desc)
                .expect("tab disambiguation description glyph run should be rendered");

            assert_ne!(
                desc_run.color, title_run.color,
                "tab {tab_idx} description color must be muted and distinct from title color"
            );
            assert!(
                desc_run.origin.x > title_run.origin.x,
                "tab {tab_idx} description must render to the right of title"
            );
            assert!(
                desc_run.bounds.max_x() < hit_close_x && desc_run.bounds.max_x() < close_glyph_x,
                "tab {tab_idx} description bounds ({:?}) must not overlap close button (hit={hit_close_x}, glyph={close_glyph_x})",
                desc_run.bounds
            );
            let measured_desc_w = font.text_width_sized(&desc_run.text, desc_run.font_size);
            assert!(
                desc_run.origin.x + measured_desc_w <= close_glyph_x - 3.5,
                "tab {tab_idx} measured description right edge ({}) must stay clear of close button ({close_glyph_x})",
                desc_run.origin.x + measured_desc_w
            );
        }

        // Fixed narrow tab sizing: description truncates cleanly without colliding with close button.
        view.tab_sizing = TabSizingMode::Fixed;
        view.fixed_tab_width = 140.0;
        let fixed_rects = view.tab_rects_for_group(0, bounds, &font);
        let mut fixed_scene = Scene::new();
        view.render(bounds, &theme, &font, &mut fixed_scene);
        for (tab_idx, tab_rect, hit_close_x) in fixed_rects {
            let close_glyph_x = tab_rect.max_x() - 20.0;
            let text_runs: Vec<_> = fixed_scene
                .glyph_runs()
                .into_iter()
                .filter(|g| {
                    g.font_family == font.font_family
                        && g.origin.y >= tab_rect.min_y()
                        && g.origin.y < tab_rect.max_y()
                        && g.origin.x >= tab_rect.min_x()
                        && g.origin.x < hit_close_x
                })
                .collect();
            let trunc_desc = text_runs
                .iter()
                .find(|g| g.text != "mod.rs")
                .expect("narrow fixed tab should render a truncated description");
            assert!(
                trunc_desc.text.ends_with('\u{2026}'),
                "fixed tab {tab_idx} description {:?} should be truncated with ellipsis",
                trunc_desc.text
            );
            for run in text_runs {
                assert!(
                    run.bounds.max_x() < hit_close_x && run.bounds.max_x() < close_glyph_x,
                    "fixed tab {tab_idx} run {:?} bounds ({:?}) overlapped close button",
                    run.text,
                    run.bounds
                );
                let measured_w = font.text_width_sized(&run.text, run.font_size);
                assert!(
                    run.origin.x + measured_w <= close_glyph_x - 3.5,
                    "fixed tab {tab_idx} run {:?} right edge ({}) overlapped close button ({close_glyph_x})",
                    run.text,
                    run.origin.x + measured_w
                );
            }
        }

        // Very tight fixed tab width omits description so title stays readable without close overlap.
        view.fixed_tab_width = 72.0;
        let tight_rects = view.tab_rects_for_group(0, bounds, &font);
        let mut tight_scene = Scene::new();
        view.render(bounds, &theme, &font, &mut tight_scene);
        for (tab_idx, tab_rect, hit_close_x) in tight_rects {
            let label_runs: Vec<_> = tight_scene
                .glyph_runs()
                .into_iter()
                .filter(|g| {
                    g.font_family == font.font_family
                        && g.origin.y >= tab_rect.min_y()
                        && g.origin.y < tab_rect.max_y()
                        && g.origin.x >= tab_rect.min_x()
                        && g.origin.x < hit_close_x
                })
                .collect();
            assert_eq!(
                label_runs.len(),
                1,
                "tight fixed tab {tab_idx} should render only title without crowding description: {label_runs:?}"
            );
            assert!(label_runs[0].bounds.max_x() < hit_close_x);
        }
    }
}

