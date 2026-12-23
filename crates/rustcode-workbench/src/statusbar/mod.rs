//! Status bar item management, sorting, standard VS Code items, interactive pickers,
//! right-click hide/show context menu, and GPUI StatusBarView component.

pub mod pickers;

pub use pickers::{
    builtin_language_entries, language_display_name, EncodingPickerMode, LanguageModeEntry,
    LineEnding, StatusBarContextMenu, StatusBarContextMenuEntry, StatusBarPicker,
    StatusBarPickerItem, StatusBarPickerKind, StatusBarPickerResult,
};

use crate::hover::{is_hovered, push_status_item_hover, HoverTarget, TooltipPlacement};
use parking_lot::RwLock;
use rustcode_editor::document::TextEncoding;
use rustcode_platform::render::{
    measure_label_width, push_label_glyph_runs, CursorShape, Edges, EventResult, FontMetrics,
    InputEvent, KeyCode, MouseButton, Point, Quad, Rect, Scene, View, WorkbenchThemeStyles,
};
use rustcode_platform::Localizer;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

pub const STATUS_GIT_BRANCH_ID: &str = "workbench.status.gitBranch";
pub const STATUS_GIT_SYNC_ID: &str = "workbench.status.gitSync";
pub const STATUS_GIT_BLAME_ID: &str = "workbench.status.gitBlame";
pub const STATUS_TASKS_ID: &str = "workbench.status.tasks";
pub const STATUS_PROBLEMS_ID: &str = "workbench.status.problems";
pub const STATUS_CURSOR_POSITION_ID: &str = "workbench.status.cursorPosition";
pub const STATUS_INDENTATION_ID: &str = "workbench.status.indentation";
pub const STATUS_ENCODING_ID: &str = "workbench.status.encoding";
pub const STATUS_EOL_ID: &str = "workbench.status.eol";
pub const STATUS_LANGUAGE_MODE_ID: &str = "workbench.status.languageMode";
pub const STATUS_NOTIFICATIONS_ID: &str = "workbench.status.notifications";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum StatusBarAlignment {
    Left,
    Right,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatusBarItem {
    pub id: String,
    pub text: String,
    pub tooltip: Option<String>,
    pub command: Option<String>,
    pub alignment: StatusBarAlignment,
    pub priority: i32,
}

#[derive(Default, Clone)]
pub struct StatusBar {
    items: Vec<StatusBarItem>,
    hidden_items: HashSet<String>,
}

impl StatusBar {
    pub fn new() -> Self {
        Self {
            items: Vec::new(),
            hidden_items: HashSet::new(),
        }
    }

    pub fn set_item(&mut self, item: StatusBarItem) {
        if let Some(existing) = self.items.iter_mut().find(|i| i.id == item.id) {
            *existing = item;
        } else {
            self.items.push(item);
        }
    }

    pub fn remove_item(&mut self, id: &str) {
        self.items.retain(|i| i.id != id);
    }

    pub fn item(&self, id: &str) -> Option<&StatusBarItem> {
        self.items.iter().find(|i| i.id == id)
    }

    /// Returns all registered items (including those hidden via right-click context menu).
    pub fn all_items(&self) -> &[StatusBarItem] {
        &self.items
    }

    pub fn hide_item(&mut self, id: &str) {
        self.hidden_items.insert(id.to_string());
    }

    pub fn show_item(&mut self, id: &str) {
        self.hidden_items.remove(id);
    }

    /// Toggle visibility of a status bar item; returns `true` if now visible, `false` if hidden.
    pub fn toggle_item_visibility(&mut self, id: &str) -> bool {
        if self.hidden_items.remove(id) {
            true
        } else {
            self.hidden_items.insert(id.to_string());
            false
        }
    }

    pub fn is_item_hidden(&self, id: &str) -> bool {
        self.hidden_items.contains(id)
    }

    /// Sorted list of hidden item IDs suitable for persisting in workbench state/settings.
    pub fn hidden_item_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = self.hidden_items.iter().cloned().collect();
        ids.sort();
        ids
    }

    /// Restore persisted hidden item IDs.
    pub fn set_hidden_item_ids(&mut self, ids: impl IntoIterator<Item = String>) {
        self.hidden_items = ids.into_iter().collect();
    }

    /// Updates or removes the built-in Git branch status bar item (`"workbench.status.gitBranch"`).
    pub fn set_git_branch(&mut self, branch: Option<&str>, dirty: bool) {
        if let Some(name) = branch.map(str::trim).filter(|s| !s.is_empty()) {
            let suffix = if dirty { "*" } else { "" };
            self.set_item(StatusBarItem {
                id: STATUS_GIT_BRANCH_ID.to_string(),
                text: format!("$(git-branch) {}{}", name, suffix),
                tooltip: Some(format!("Git Branch: {} (Click to Checkout)", name)),
                command: Some("git.checkout".to_string()),
                alignment: StatusBarAlignment::Left,
                priority: 200,
            });
        } else {
            self.remove_item(STATUS_GIT_BRANCH_ID);
        }
    }

    /// Formats the count suffix for the Git Sync status bar item, matching VS Code's
    /// `syncLabel` (`extensions/git/src/repository.ts`):
    /// - When `read_only_remote` is `true`, shows `"{behind}↓"` when `behind > 0`, or empty when `0`.
    /// - When `ahead == 0 && behind == 0`, returns an empty string so only `$(sync)` is shown.
    /// - Otherwise returns `"{behind}↓ {ahead}↑"` (number before arrow).
    pub fn format_git_sync_label(ahead: usize, behind: usize, read_only_remote: bool) -> String {
        if read_only_remote {
            if behind > 0 {
                format!("{behind}↓")
            } else {
                String::new()
            }
        } else if ahead == 0 && behind == 0 {
            String::new()
        } else {
            format!("{behind}↓ {ahead}↑")
        }
    }

    /// Formats the tooltip for the Git Sync status bar item, matching VS Code's
    /// `syncTooltip` (`extensions/git/src/repository.ts:3373-3393`):
    /// - When `behind > 0` and `ahead == 0` (or `read_only_remote` is `true`):
    ///   `"Pull 1 commit from {upstream}"` / `"Pull {behind} commits from {upstream}"`
    /// - When `behind == 0` and `ahead > 0` (and `!read_only_remote`):
    ///   `"Push 1 commit to {upstream}"` / `"Push {ahead} commits to {upstream}"`
    /// - When `behind > 0` and `ahead > 0` (and `!read_only_remote`):
    ///   `"Pull {behind} and push {ahead} commits between {upstream}"`
    /// - When `behind == 0` and (`ahead == 0` or `read_only_remote`), or when `upstream` is
    ///   absent/empty: `"Synchronize Changes"`.
    pub fn format_git_sync_tooltip(
        ahead: usize,
        behind: usize,
        read_only_remote: bool,
        upstream: Option<&str>,
    ) -> String {
        let effective_ahead = if read_only_remote { 0 } else { ahead };
        let upstream = upstream
            .map(str::trim)
            .map(|s| s.strip_prefix("refs/remotes/").unwrap_or(s))
            .filter(|s| !s.is_empty());
        let Some(upstream) = upstream else {
            return "Synchronize Changes".to_string();
        };
        match (behind, effective_ahead) {
            (0, 0) => "Synchronize Changes".to_string(),
            (1, 0) => format!("Pull 1 commit from {upstream}"),
            (b, 0) => format!("Pull {b} commits from {upstream}"),
            (0, 1) => format!("Push 1 commit to {upstream}"),
            (0, a) => format!("Push {a} commits to {upstream}"),
            (b, a) => format!("Pull {b} and push {a} commits between {upstream}"),
        }
    }

    /// Updates or removes the Git Sync / Publish Branch status bar item (`"workbench.status.gitSync"`).
    /// When `has_upstream` is `false`, renders `$(cloud-upload) Publish Branch` (`git.publish`);
    /// when `syncing` is `true`, renders `$(sync~spin)`; when up-to-date (`ahead == 0 && behind == 0`),
    /// renders `$(sync)`; otherwise renders `$(sync) N↓ M↑` (`git.sync`).
    pub fn set_git_sync(
        &mut self,
        active_repo: bool,
        ahead: usize,
        behind: usize,
        has_upstream: bool,
        syncing: bool,
    ) {
        self.set_git_sync_with_upstream(
            active_repo,
            ahead,
            behind,
            has_upstream,
            syncing,
            false,
            None,
        );
    }

    /// Updates or removes the Git Sync / Publish Branch status bar item with optional read-only
    /// remote handling (where only incoming `{behind}↓` counts are shown).
    pub fn set_git_sync_with_remote(
        &mut self,
        active_repo: bool,
        ahead: usize,
        behind: usize,
        has_upstream: bool,
        syncing: bool,
        read_only_remote: bool,
    ) {
        self.set_git_sync_with_upstream(
            active_repo,
            ahead,
            behind,
            has_upstream,
            syncing,
            read_only_remote,
            None,
        );
    }

    /// Updates or removes the Git Sync / Publish Branch status bar item with read-only remote
    /// handling and optional upstream tracking branch name (e.g. `"origin/main"`) for VS Code
    /// parity sync tooltips.
    #[allow(clippy::too_many_arguments)]
    pub fn set_git_sync_with_upstream(
        &mut self,
        active_repo: bool,
        ahead: usize,
        behind: usize,
        has_upstream: bool,
        syncing: bool,
        read_only_remote: bool,
        upstream: Option<&str>,
    ) {
        if !active_repo {
            self.remove_item(STATUS_GIT_SYNC_ID);
            return;
        }
        if !has_upstream {
            self.set_item(StatusBarItem {
                id: STATUS_GIT_SYNC_ID.to_string(),
                text: "$(cloud-upload) Publish Branch".to_string(),
                tooltip: Some("Publish Branch to Remote".to_string()),
                command: Some("git.publish".to_string()),
                alignment: StatusBarAlignment::Left,
                priority: 195,
            });
        } else if syncing {
            self.set_item(StatusBarItem {
                id: STATUS_GIT_SYNC_ID.to_string(),
                text: "$(sync~spin)".to_string(),
                tooltip: Some("Synchronizing Changes...".to_string()),
                command: Some("git.sync".to_string()),
                alignment: StatusBarAlignment::Left,
                priority: 195,
            });
        } else {
            let sync_label = Self::format_git_sync_label(ahead, behind, read_only_remote);
            let text = if sync_label.is_empty() {
                "$(sync)".to_string()
            } else {
                format!("$(sync) {sync_label}")
            };
            let tooltip =
                Self::format_git_sync_tooltip(ahead, behind, read_only_remote, upstream);
            self.set_item(StatusBarItem {
                id: STATUS_GIT_SYNC_ID.to_string(),
                text,
                tooltip: Some(tooltip),
                command: Some("git.sync".to_string()),
                alignment: StatusBarAlignment::Left,
                priority: 195,
            });
        }
    }

    /// Updates or removes the built-in Git blame status bar item (`"workbench.status.gitBlame"`).
    pub fn set_git_blame(&mut self, text: Option<&str>, tooltip: Option<&str>) {
        if let Some(summary) = text.map(str::trim).filter(|s| !s.is_empty()) {
            self.set_item(StatusBarItem {
                id: STATUS_GIT_BLAME_ID.to_string(),
                text: summary.to_string(),
                tooltip: tooltip.map(str::to_string),
                command: Some("git.toggleInlineBlame".to_string()),
                alignment: StatusBarAlignment::Right,
                priority: 150,
            });
        } else {
            self.remove_item(STATUS_GIT_BLAME_ID);
        }
    }

    /// Updates or removes the running tasks counter (`"workbench.status.tasks"`).
    pub fn set_running_tasks(&mut self, count: usize) {
        if count > 0 {
            let suffix = if count == 1 { "task" } else { "tasks" };
            self.set_item(StatusBarItem {
                id: STATUS_TASKS_ID.to_string(),
                text: format!("$(tools) {} {}", count, suffix),
                tooltip: Some(format!("{} running {} (Click to terminate)", count, suffix)),
                command: Some("workbench.action.tasks.terminate".to_string()),
                alignment: StatusBarAlignment::Left,
                priority: 180,
            });
        } else {
            self.remove_item(STATUS_TASKS_ID);
        }
    }

    /// Updates the Cursor Position & Selection readout (`"workbench.status.cursorPosition"`).
    /// - Single cursor: `"Ln X, Col Y"`
    /// - Single-line selection: `"Ln X, Col Y (N selected)"`
    /// - Multi-line selection: `"Ln X, Col Y (M lines, N characters selected)"`
    /// - Multi-cursor: `"N selections"` or `"N selections (M characters selected)"`
    pub fn set_cursor_position(
        &mut self,
        line_1based: usize,
        column_1based: usize,
        selected_chars: usize,
        selected_lines: usize,
        selection_count: usize,
    ) {
        let text = if selection_count > 1 {
            if selected_chars > 0 {
                format!("{selection_count} selections ({selected_chars} characters selected)")
            } else {
                format!("{selection_count} selections")
            }
        } else if selected_chars > 0 {
            if selected_lines > 1 {
                format!(
                    "Ln {line_1based}, Col {column_1based} ({selected_lines} lines, {selected_chars} characters selected)"
                )
            } else {
                format!("Ln {line_1based}, Col {column_1based} ({selected_chars} selected)")
            }
        } else {
            format!("Ln {line_1based}, Col {column_1based}")
        };
        self.set_item(StatusBarItem {
            id: STATUS_CURSOR_POSITION_ID.to_string(),
            text,
            tooltip: Some("Go to Line/Column".to_string()),
            command: Some("workbench.action.gotoLine".to_string()),
            alignment: StatusBarAlignment::Right,
            priority: 100,
        });
    }

    pub fn clear_cursor_position(&mut self) {
        self.remove_item(STATUS_CURSOR_POSITION_ID);
    }

    /// Updates the Indentation status item (`"Spaces: 4"` or `"Tab Size: 4"`).
    pub fn set_indentation(&mut self, insert_spaces: bool, tab_size: usize) {
        let size = tab_size.max(1);
        let text = if insert_spaces {
            format!("Spaces: {size}")
        } else {
            format!("Tab Size: {size}")
        };
        self.set_item(StatusBarItem {
            id: STATUS_INDENTATION_ID.to_string(),
            text,
            tooltip: Some("Select Indentation".to_string()),
            command: Some("editor.action.changeIndentation".to_string()),
            alignment: StatusBarAlignment::Right,
            priority: 90,
        });
    }

    /// Updates the Encoding status item (`"UTF-8"`, `"UTF-16 LE"`, etc. from `TextEncoding`).
    pub fn set_encoding(&mut self, encoding: TextEncoding) {
        self.set_item(StatusBarItem {
            id: STATUS_ENCODING_ID.to_string(),
            text: encoding.label().to_string(),
            tooltip: Some("Select Encoding".to_string()),
            command: Some("workbench.action.editor.changeEncoding".to_string()),
            alignment: StatusBarAlignment::Right,
            priority: 80,
        });
    }

    /// Updates the End-of-Line status item (`"LF"` / `"CRLF"`).
    pub fn set_eol(&mut self, eol: LineEnding) {
        self.set_item(StatusBarItem {
            id: STATUS_EOL_ID.to_string(),
            text: eol.label().to_string(),
            tooltip: Some("Select End of Line Sequence".to_string()),
            command: Some("workbench.action.editor.changeEOL".to_string()),
            alignment: StatusBarAlignment::Right,
            priority: 70,
        });
    }

    /// Updates the Language Mode status item (`"Rust"`, `"TypeScript React"`, etc.).
    pub fn set_language_mode(&mut self, language_id: &str, display_name: Option<&str>) {
        let label = display_name
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| language_display_name(language_id));
        self.set_item(StatusBarItem {
            id: STATUS_LANGUAGE_MODE_ID.to_string(),
            text: label,
            tooltip: Some("Select Language Mode".to_string()),
            command: Some("workbench.action.editor.changeLanguageMode".to_string()),
            alignment: StatusBarAlignment::Right,
            priority: 60,
        });
    }

    /// Updates the Notifications Bell status item with unread count and Do Not Disturb icon.
    pub fn set_notifications(&mut self, unread_count: usize, do_not_disturb: bool) {
        let (text, tooltip) = if do_not_disturb {
            if unread_count > 0 {
                (
                    format!("$(bell-slash-dot) {unread_count}"),
                    format!("Do Not Disturb — {unread_count} unread notifications"),
                )
            } else {
                (
                    "$(bell-slash)".to_string(),
                    "Notifications — Do Not Disturb".to_string(),
                )
            }
        } else if unread_count > 0 {
            (
                format!("$(bell-dot) {unread_count}"),
                format!("{unread_count} New Notifications"),
            )
        } else {
            ("$(bell)".to_string(), "No Notifications".to_string())
        };
        self.set_item(StatusBarItem {
            id: STATUS_NOTIFICATIONS_ID.to_string(),
            text,
            tooltip: Some(tooltip),
            command: Some("notifications.showList".to_string()),
            alignment: StatusBarAlignment::Right,
            priority: i32::MIN,
        });
    }

    /// Returns visible left-aligned items sorted by priority (higher priority first).
    pub fn left_items(&self) -> Vec<&StatusBarItem> {
        let mut left: Vec<_> = self
            .items
            .iter()
            .filter(|i| {
                i.alignment == StatusBarAlignment::Left && !self.hidden_items.contains(&i.id)
            })
            .collect();
        left.sort_by_key(|a| std::cmp::Reverse(a.priority));
        left
    }

    /// Returns visible right-aligned items sorted by priority (higher priority first).
    pub fn right_items(&self) -> Vec<&StatusBarItem> {
        let mut right: Vec<_> = self
            .items
            .iter()
            .filter(|i| {
                i.alignment == StatusBarAlignment::Right && !self.hidden_items.contains(&i.id)
            })
            .collect();
        right.sort_by_key(|a| std::cmp::Reverse(a.priority));
        right
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StatusBarAction {
    ExecuteCommand(String),
}

pub struct StatusBarView {
    pub model: StatusBar,
    pub last_action: Option<StatusBarAction>,
    pub localizer: Localizer,
    /// Open interactive Status Bar picker (Indentation / Encoding / EOL / Language Mode).
    pub active_picker: Option<StatusBarPicker>,
    /// Last concrete picker result produced by confirming an interactive picker.
    pub last_picker_result: Option<StatusBarPickerResult>,
    /// Open right-click hide/show context menu.
    pub context_menu: Option<StatusBarContextMenu>,
    /// Optional extra extension-contributed languages included in the Language Mode picker.
    pub extra_languages: Vec<LanguageModeEntry>,
    /// Whether the Status Bar currently holds keyboard focus (e.g. via `F6` part cycling).
    pub is_focused: bool,
    /// Index of the keyboard-focused item within visual left-to-right `ordered_visible_items()`.
    pub focused_item_index: Option<usize>,
    /// Items keep the Modern UI's padding (`workbench.experimental.modernUI`).
    pub modern: bool,
    /// Pointer position while it rests over the status bar.
    pub hover_pos: Option<Point>,
    last_font: RwLock<FontMetrics>,
}

impl Default for StatusBarView {
    fn default() -> Self {
        Self::new(StatusBar::new())
    }
}

impl StatusBarView {
    pub fn new(model: StatusBar) -> Self {
        Self {
            model,
            last_action: None,
            localizer: Localizer::default(),
            active_picker: None,
            last_picker_result: None,
            context_menu: None,
            extra_languages: Vec::new(),
            is_focused: false,
            focused_item_index: None,
            modern: false,
            hover_pos: None,
            last_font: RwLock::new(FontMetrics::default_monospace()),
        }
    }

    /// The area VS Code highlights for an item: its text plus 5 px padding, full bar height.
    pub fn item_hover_rect(rect: Rect, bounds: Rect) -> Rect {
        Rect::from_xywh(
            (rect.min_x() - 5.0).max(bounds.min_x()),
            bounds.min_y(),
            rect.width() + 10.0,
            bounds.height(),
        )
        .clamp_to_bounds(bounds)
    }

    /// The item under `pos` with its tooltip.
    pub fn hover_target_at(
        &self,
        pos: Point,
        bounds: Rect,
        font: &FontMetrics,
    ) -> Option<HoverTarget> {
        if !bounds.contains(pos) {
            return None;
        }
        self.item_rects(bounds, font)
            .into_iter()
            .map(|(item, rect)| (item, Self::item_hover_rect(rect, bounds)))
            .find(|(_, r)| r.contains(pos))
            .map(|(item, rect)| {
                let mut target = HoverTarget::new(format!("status:{}", item.id), rect);
                if let Some(tip) = self.localized_item_tooltip(&item) {
                    target = target.with_tooltip(tip, TooltipPlacement::Above);
                }
                target
            })
    }

    /// Update keyboard focus state (`F6` / `Shift+F6`), initializing or clearing the focused item.
    pub fn set_focused(&mut self, focused: bool) {
        self.is_focused = focused;
        if focused {
            let count = self.ordered_visible_items().len();
            if count == 0 {
                self.focused_item_index = None;
            } else {
                let idx = self.focused_item_index.unwrap_or(0).min(count - 1);
                self.focused_item_index = Some(idx);
            }
        } else {
            self.focused_item_index = None;
        }
    }

    /// Visible items ordered visually left-to-right (left-aligned, then right-aligned).
    pub fn ordered_visible_items(&self) -> Vec<StatusBarItem> {
        let mut out: Vec<StatusBarItem> = self.model.left_items().into_iter().cloned().collect();
        out.extend(self.model.right_items().into_iter().cloned());
        out
    }

    pub fn take_picker_result(&mut self) -> Option<StatusBarPickerResult> {
        self.last_picker_result.take()
    }

    pub fn has_overlay_open(&self) -> bool {
        self.active_picker.is_some() || self.context_menu.is_some()
    }

    pub fn close_overlays(&mut self) {
        self.active_picker = None;
        self.context_menu = None;
    }

    /// Open the appropriate interactive picker for a standard Status Bar command ID.
    /// Returns `true` if a built-in Status Bar picker was opened.
    pub fn open_picker_for_command(&mut self, command_id: &str) -> bool {
        self.context_menu = None;
        match command_id {
            "editor.action.changeIndentation" => {
                self.active_picker = Some(StatusBarPicker::indentation());
                true
            }
            "workbench.action.editor.changeEncoding" => {
                self.active_picker = Some(StatusBarPicker::encoding_action());
                true
            }
            "workbench.action.editor.changeEOL" => {
                self.active_picker = Some(StatusBarPicker::eol());
                true
            }
            "workbench.action.editor.changeLanguageMode" => {
                self.active_picker = Some(StatusBarPicker::language_mode(&self.extra_languages));
                true
            }
            _ => false,
        }
    }

    /// Open the right-click context menu allowing the user to hide/show individual items.
    pub fn open_context_menu(&mut self, anchor: Point) {
        self.active_picker = None;
        let entries = self
            .model
            .all_items()
            .iter()
            .map(|item| {
                let label = Self::friendly_item_name(item);
                StatusBarContextMenuEntry {
                    item_id: item.id.clone(),
                    label,
                    visible: !self.model.is_item_hidden(&item.id),
                }
            })
            .collect();
        self.context_menu = Some(StatusBarContextMenu {
            anchor,
            entries,
            hovered_index: None,
        });
    }

    fn friendly_item_name(item: &StatusBarItem) -> String {
        match item.id.as_str() {
            STATUS_GIT_BRANCH_ID => "Git Branch".to_string(),
            STATUS_GIT_SYNC_ID => "Git Sync".to_string(),
            STATUS_GIT_BLAME_ID => "Git Blame".to_string(),
            STATUS_TASKS_ID => "Running Tasks".to_string(),
            STATUS_PROBLEMS_ID => "Problems".to_string(),
            STATUS_CURSOR_POSITION_ID => "Editor Selection".to_string(),
            STATUS_INDENTATION_ID => "Editor Indentation".to_string(),
            STATUS_ENCODING_ID => "Editor Encoding".to_string(),
            STATUS_EOL_ID => "Editor End of Line".to_string(),
            STATUS_LANGUAGE_MODE_ID => "Editor Language".to_string(),
            STATUS_NOTIFICATIONS_ID => "Notifications".to_string(),
            _ => item
                .tooltip
                .clone()
                .filter(|t| !t.trim().is_empty())
                .unwrap_or_else(|| item.id.clone()),
        }
    }

    pub fn localized_item_tooltip(&self, item: &StatusBarItem) -> Option<String> {
        let raw = item.tooltip.as_deref()?;
        if item.id == STATUS_PROBLEMS_ID && raw.eq_ignore_ascii_case("No problems") {
            return Some(self.localizer.t("statusBar.noProblems", raw));
        }
        if item.id == STATUS_GIT_BRANCH_ID {
            if let Some(branch) = raw.strip_prefix("Git Branch: ") {
                return Some(
                    self.localizer
                        .localize("statusBar.gitBranch", "Git Branch: {0}", &[branch]),
                );
            }
        }
        Some(raw.to_string())
    }

    pub fn localized_item_text(&self, item: &StatusBarItem) -> String {
        if item.id == STATUS_PROBLEMS_ID && item.text == "$(error) 0  $(warning) 0" {
            let translated = self.localizer.t("statusBar.noProblems", "");
            if !translated.is_empty() {
                return translated;
            }
        }
        item.text.clone()
    }

    pub fn item_rects(&self, bounds: Rect, font: &FontMetrics) -> Vec<(StatusBarItem, Rect)> {
        let mut result = Vec::new();
        let item_font_size = (font.font_size * 0.9).max(1.0);
        let edge = if self.modern { 18.0 } else { 8.0 };

        // Left items
        let mut cur_x = bounds.min_x() + edge;
        for item in self.model.left_items() {
            let mut localized = item.clone();
            localized.text = self.localized_item_text(item);
            let w = measure_label_width(&localized.text, font, item_font_size);
            let rect = Rect::from_xywh(cur_x, bounds.min_y(), w, bounds.height());
            result.push((localized, rect));
            cur_x += w + 14.0;
        }

        // Right items: higher priority goes further LEFT in both alignments (VS Code parity),
        // so we lay out lowest priority at the far right edge and step leftward, then reverse
        // to preserve visual left-to-right order in the returned list.
        let mut right_x = bounds.max_x() - edge;
        let mut right_rects = Vec::new();
        for item in self.model.right_items().into_iter().rev() {
            let mut localized = item.clone();
            localized.text = self.localized_item_text(item);
            let w = measure_label_width(&localized.text, font, item_font_size);
            right_x -= w;
            let rect = Rect::from_xywh(right_x, bounds.min_y(), w, bounds.height());
            right_rects.push((localized, rect));
            right_x -= 14.0;
        }
        right_rects.reverse();
        result.extend(right_rects);

        result
    }

    pub fn cursor_shape_at(&self, pos: Point, bounds: Rect) -> CursorShape {
        if !bounds.is_finite_positive() || !bounds.contains(pos) {
            return CursorShape::Default;
        }
        let font = self.last_font.read().clone();
        for (item, rect) in self.item_rects(bounds, &font) {
            if item.command.is_some() && rect.contains(pos) {
                return CursorShape::Pointer;
            }
        }
        CursorShape::Default
    }

    /// Render any open interactive Status Bar picker or right-click context menu overlay.
    pub fn render_overlay(
        &self,
        window_bounds: Rect,
        theme: &WorkbenchThemeStyles,
        font: &FontMetrics,
        scene: &mut Scene,
    ) {
        if let Some(picker) = &self.active_picker {
            picker.render(window_bounds, theme, font, scene);
        }
        if let Some(menu) = &self.context_menu {
            menu.render(window_bounds, theme, font, scene);
        }
    }

    /// Dispatch input events across open pickers, right-click hide/show context menu, and the bar.
    pub fn handle_event_with_overlay(
        &mut self,
        event: &InputEvent,
        bar_bounds: Rect,
        window_bounds: Rect,
    ) -> EventResult {
        if let Some(menu) = &mut self.context_menu {
            match event {
                InputEvent::KeyDown(k) if k.key == KeyCode::Escape => {
                    self.context_menu = None;
                    return EventResult::Consumed;
                }
                InputEvent::MouseMove(mm) => {
                    menu.hovered_index = menu.row_index_at(mm.position, window_bounds);
                    return EventResult::Consumed;
                }
                InputEvent::MouseDown(mouse) => {
                    if let Some(idx) = menu.row_index_at(mouse.position, window_bounds) {
                        if let Some(entry) = menu.entries.get_mut(idx) {
                            let now_visible = self.model.toggle_item_visibility(&entry.item_id);
                            entry.visible = now_visible;
                        }
                        return EventResult::Consumed;
                    }
                    self.context_menu = None;
                    return EventResult::Consumed;
                }
                _ => {}
            }
        }

        if let Some(picker) = &mut self.active_picker {
            match event {
                InputEvent::KeyDown(k) => match k.key {
                    KeyCode::Escape => {
                        self.active_picker = None;
                        return EventResult::Consumed;
                    }
                    KeyCode::ArrowDown => {
                        picker.move_selection(1);
                        return EventResult::Consumed;
                    }
                    KeyCode::ArrowUp => {
                        picker.move_selection(-1);
                        return EventResult::Consumed;
                    }
                    KeyCode::Backspace => {
                        picker.pop_filter_char();
                        return EventResult::Consumed;
                    }
                    KeyCode::Enter => {
                        if let Some(result) = picker.confirm_selected() {
                            self.last_picker_result = Some(result);
                            self.active_picker = None;
                        }
                        return EventResult::Consumed;
                    }
                    KeyCode::Space if !k.modifiers.ctrl && !k.modifiers.alt && !k.modifiers.meta => {
                        picker.push_filter_char(' ');
                        return EventResult::Consumed;
                    }
                    KeyCode::Char(c) if !k.modifiers.ctrl && !k.modifiers.alt && !k.modifiers.meta => {
                        if let Some(text) = k.text.as_deref().filter(|s| !s.is_empty()) {
                            for ch in text.chars() {
                                picker.push_filter_char(ch);
                            }
                        } else {
                            picker.push_filter_char(c);
                        }
                        return EventResult::Consumed;
                    }
                    _ => return EventResult::Consumed,
                },
                InputEvent::MouseMove(mm) => {
                    let rect = picker.bounds(window_bounds);
                    if rect.contains(mm.position) {
                        let rel_y = mm.position.y - (rect.min_y() + StatusBarPicker::HEADER_H + 2.0);
                        if rel_y >= 0.0 {
                            let row = (rel_y / StatusBarPicker::ROW_H).floor() as usize;
                            let idx = picker.scroll_offset + row;
                            if idx < picker.filtered_indices().len() {
                                picker.selected_index = idx;
                            }
                        }
                        return EventResult::Consumed;
                    }
                }
                InputEvent::MouseDown(mouse) if mouse.button == MouseButton::Left => {
                    let rect = picker.bounds(window_bounds);
                    if rect.contains(mouse.position) {
                        let rel_y =
                            mouse.position.y - (rect.min_y() + StatusBarPicker::HEADER_H + 2.0);
                        if rel_y >= 0.0 {
                            let row = (rel_y / StatusBarPicker::ROW_H).floor() as usize;
                            let idx = picker.scroll_offset + row;
                            if idx < picker.filtered_indices().len() {
                                picker.selected_index = idx;
                                if let Some(result) = picker.confirm_selected() {
                                    self.last_picker_result = Some(result);
                                    self.active_picker = None;
                                }
                            }
                        }
                        return EventResult::Consumed;
                    }
                    self.active_picker = None;
                    return EventResult::Consumed;
                }
                _ => {}
            }
        }

        self.handle_event(event, bar_bounds)
    }
}

impl View for StatusBarView {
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

        // Status bar background quad + `statusBar.border` (or `contrastBorder`) top edge
        // The Modern UI puts the bar on the shell without a line above it.
        let modern = theme.modern;
        scene.push_quad(Quad::new(bounds).with_background(theme.statusbar_bg));
        if let Some(border) = theme.statusbar_border.filter(|_| !modern.enabled) {
            scene.push_quad(
                Quad::new(bounds).with_border_edges(border, Edges::new(1.0, 0.0, 0.0, 0.0)),
            );
        }

        let focused_id = if self.is_focused {
            let ordered = self.ordered_visible_items();
            self.focused_item_index
                .and_then(|idx| ordered.get(idx))
                .or_else(|| ordered.first())
                .map(|item| item.id.clone())
        } else {
            None
        };
        let item_font_size = font.font_size * 0.9;
        let rects = self.item_rects(bounds, font);
        for (item, rect) in rects {
            let text_y = rect.min_y() + (bounds.height() - font.line_height) / 2.0;
            let mut color = theme.statusbar_fg;
            if item.id == "workbench.status.remoteIndicator" {
                scene.push_finite_quad(
                    Quad::new(rect)
                        .with_background(theme.chrome.status_remote_bg)
                        .with_corner_radius(modern.item_radius()),
                );
                color = theme.chrome.status_remote_fg;
            }
            let hover_rect = Self::item_hover_rect(rect, bounds);
            if item.command.is_some() && is_hovered(self.hover_pos, hover_rect) {
                push_status_item_hover(scene, hover_rect, theme);
            }
            if focused_id.as_deref() == Some(item.id.as_str()) {
                let focus_rect = Rect::from_xywh(
                    (rect.min_x() - 3.0).max(bounds.min_x()),
                    bounds.min_y() + 1.0,
                    (rect.width() + 6.0).min(bounds.width()),
                    (bounds.height() - 2.0).max(1.0),
                );
                scene.push_finite_quad(
                    Quad::new(focus_rect)
                        .with_border_edges(theme.statusbar_fg, Edges::all(1.0)),
                );
            }
            let _ = push_label_glyph_runs(
                scene,
                &item.text,
                Point::new(rect.min_x(), text_y),
                rect,
                font,
                item_font_size,
                color,
                false,
                false,
                false,
            );
        }
    }

    fn handle_event(&mut self, event: &InputEvent, bounds: Rect) -> EventResult {
        match event {
            InputEvent::MouseDown(mouse) => {
                if !bounds.contains(mouse.position) {
                    return EventResult::Ignored;
                }
                if mouse.button == MouseButton::Right {
                    self.open_context_menu(mouse.position);
                    return EventResult::Consumed;
                }
                let font = self.last_font.read().clone();
                let rects = self.item_rects(bounds, &font);

                for (item, rect) in rects {
                    if rect.contains(mouse.position) {
                        if let Some(cmd) = item.command {
                            let _ = self.open_picker_for_command(&cmd);
                            self.last_action = Some(StatusBarAction::ExecuteCommand(cmd));
                            return EventResult::Consumed;
                        }
                    }
                }
                EventResult::Ignored
            }
            InputEvent::KeyDown(key) if self.is_focused => {
                let items = self.ordered_visible_items();
                if items.is_empty() {
                    return EventResult::Ignored;
                }
                let count = items.len();
                let cur = self.focused_item_index.unwrap_or(0).min(count - 1);
                match key.key {
                    KeyCode::ArrowRight => {
                        self.focused_item_index = Some((cur + 1) % count);
                        EventResult::Consumed
                    }
                    KeyCode::ArrowLeft => {
                        self.focused_item_index = Some((cur + count - 1) % count);
                        EventResult::Consumed
                    }
                    KeyCode::Home => {
                        self.focused_item_index = Some(0);
                        EventResult::Consumed
                    }
                    KeyCode::End => {
                        self.focused_item_index = Some(count - 1);
                        EventResult::Consumed
                    }
                    KeyCode::Enter | KeyCode::Char(' ') => {
                        if let Some(cmd) = items[cur].command.clone() {
                            let _ = self.open_picker_for_command(&cmd);
                            self.last_action = Some(StatusBarAction::ExecuteCommand(cmd));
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
    use rustcode_platform::keybindings::Modifiers;
    use rustcode_platform::render::{KeyEvent, MouseEvent, Rgba};

    fn top_border_colors(scene: &Scene, bounds: Rect) -> Vec<Rgba> {
        scene
            .quads()
            .into_iter()
            .filter(|q| q.bounds == bounds && q.border_width.top > 0.0)
            .filter_map(|q| q.border_color)
            .collect()
    }

    #[test]
    fn test_status_bar_draws_theme_top_border_only_when_set() {
        let themes = rustcode_platform::ThemeService::new();
        let font = FontMetrics::default_monospace();
        let bounds = Rect::from_xywh(0.0, 578.0, 800.0, 22.0);

        let modern =
            WorkbenchThemeStyles::from_theme(themes.get_theme("Default Dark Modern").unwrap());
        let mut scene = Scene::new();
        StatusBarView::new(StatusBar::new()).render(bounds, &modern, &font, &mut scene);
        assert_eq!(
            top_border_colors(&scene, bounds),
            vec![Rgba::from_hex("#2B2B2B").unwrap()]
        );

        let plus =
            WorkbenchThemeStyles::from_theme(themes.get_theme("Default Dark+").unwrap());
        let mut scene = Scene::new();
        StatusBarView::new(StatusBar::new()).render(bounds, &plus, &font, &mut scene);
        assert!(top_border_colors(&scene, bounds).is_empty());
    }

    #[test]
    fn test_status_bar_priority_ordering() {
        let mut bar = StatusBar::new();

        bar.set_item(StatusBarItem {
            id: "git".to_string(),
            text: "main*".to_string(),
            tooltip: None,
            command: None,
            alignment: StatusBarAlignment::Left,
            priority: 100,
        });

        bar.set_item(StatusBarItem {
            id: "errors".to_string(),
            text: "0 errors".to_string(),
            tooltip: None,
            command: None,
            alignment: StatusBarAlignment::Left,
            priority: 200,
        });

        let left = bar.left_items();
        assert_eq!(left[0].id, "errors"); // Higher priority comes first
        assert_eq!(left[1].id, "git");
    }

    #[test]
    fn test_status_bar_view_render_and_click() {
        let mut bar = StatusBar::new();
        bar.set_item(StatusBarItem {
            id: "git".to_string(),
            text: "main*".to_string(),
            tooltip: None,
            command: Some("git.checkout".to_string()),
            alignment: StatusBarAlignment::Left,
            priority: 100,
        });
        bar.set_item(StatusBarItem {
            id: "encoding".to_string(),
            text: "UTF-8".to_string(),
            tooltip: None,
            command: None,
            alignment: StatusBarAlignment::Right,
            priority: 50,
        });

        let mut view = StatusBarView::new(bar);
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();
        let bounds = Rect::from_xywh(0.0, 578.0, 800.0, 22.0);
        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);

        assert!(scene.contains_text("main*"));
        assert!(scene.contains_text("UTF-8"));

        // Click git item
        let click_ev = InputEvent::MouseDown(MouseEvent::new(
            Point::new(12.0, 585.0),
            MouseButton::Left,
        ));
        let res = view.handle_event(&click_ev, bounds);
        assert_eq!(res, EventResult::Consumed);
        assert_eq!(
            view.last_action,
            Some(StatusBarAction::ExecuteCommand("git.checkout".to_string()))
        );
    }

    #[test]
    fn test_status_bar_git_branch_helper() {
        let mut bar = StatusBar::new();
        assert!(bar.item(STATUS_GIT_BRANCH_ID).is_none());

        bar.set_git_branch(Some("main"), false);
        let item = bar.item(STATUS_GIT_BRANCH_ID).unwrap();
        assert_eq!(item.text, "$(git-branch) main");
        assert_eq!(item.alignment, StatusBarAlignment::Left);
        assert_eq!(item.command.as_deref(), Some("git.checkout"));

        bar.set_git_blame(Some("Alice, 2 hours ago • Fix parser"), Some("Commit abc123"));
        assert_eq!(
            bar.item(STATUS_GIT_BLAME_ID).unwrap().text,
            "Alice, 2 hours ago • Fix parser"
        );
        bar.set_git_blame(None, None);
        assert!(bar.item(STATUS_GIT_BLAME_ID).is_none());

        bar.set_running_tasks(2);
        let tasks_item = bar.item(STATUS_TASKS_ID).unwrap();
        assert_eq!(tasks_item.text, "$(tools) 2 tasks");
        assert_eq!(
            tasks_item.command.as_deref(),
            Some("workbench.action.tasks.terminate")
        );
        bar.set_running_tasks(0);
        assert!(bar.item(STATUS_TASKS_ID).is_none());

        bar.set_git_branch(Some("feature/m5"), true);
        assert_eq!(
            bar.item(STATUS_GIT_BRANCH_ID).unwrap().text,
            "$(git-branch) feature/m5*"
        );

        bar.set_git_branch(None, false);
        assert!(bar.item(STATUS_GIT_BRANCH_ID).is_none());
    }

    #[test]
    fn test_status_bar_standard_items_formatting() {
        let mut bar = StatusBar::new();

        bar.set_cursor_position(12, 5, 0, 0, 1);
        assert_eq!(bar.item(STATUS_CURSOR_POSITION_ID).unwrap().text, "Ln 12, Col 5");
        assert_eq!(
            bar.item(STATUS_CURSOR_POSITION_ID).unwrap().command.as_deref(),
            Some("workbench.action.gotoLine")
        );

        bar.set_cursor_position(12, 5, 9, 1, 1);
        assert_eq!(
            bar.item(STATUS_CURSOR_POSITION_ID).unwrap().text,
            "Ln 12, Col 5 (9 selected)"
        );

        bar.set_cursor_position(12, 5, 42, 3, 1);
        assert_eq!(
            bar.item(STATUS_CURSOR_POSITION_ID).unwrap().text,
            "Ln 12, Col 5 (3 lines, 42 characters selected)"
        );

        bar.set_cursor_position(12, 5, 0, 0, 4);
        assert_eq!(bar.item(STATUS_CURSOR_POSITION_ID).unwrap().text, "4 selections");

        bar.set_indentation(true, 4);
        assert_eq!(bar.item(STATUS_INDENTATION_ID).unwrap().text, "Spaces: 4");
        bar.set_indentation(false, 2);
        assert_eq!(bar.item(STATUS_INDENTATION_ID).unwrap().text, "Tab Size: 2");

        bar.set_encoding(TextEncoding::Utf16Le);
        assert_eq!(bar.item(STATUS_ENCODING_ID).unwrap().text, "UTF-16 LE");

        bar.set_eol(LineEnding::CrLf);
        assert_eq!(bar.item(STATUS_EOL_ID).unwrap().text, "CRLF");

        bar.set_language_mode("typescriptreact", None);
        assert_eq!(
            bar.item(STATUS_LANGUAGE_MODE_ID).unwrap().text,
            "TypeScript React"
        );

        bar.set_notifications(3, false);
        assert_eq!(bar.item(STATUS_NOTIFICATIONS_ID).unwrap().text, "$(bell-dot) 3");
        bar.set_notifications(0, true);
        assert_eq!(bar.item(STATUS_NOTIFICATIONS_ID).unwrap().text, "$(bell-slash)");

        bar.set_git_sync(true, 2, 1, true, false);
        assert_eq!(bar.item(STATUS_GIT_SYNC_ID).unwrap().text, "$(sync) 1↓ 2↑");
        assert_eq!(bar.item(STATUS_GIT_SYNC_ID).unwrap().command.as_deref(), Some("git.sync"));

        bar.set_git_sync(true, 0, 0, false, false);
        assert_eq!(
            bar.item(STATUS_GIT_SYNC_ID).unwrap().text,
            "$(cloud-upload) Publish Branch"
        );
        assert_eq!(
            bar.item(STATUS_GIT_SYNC_ID).unwrap().command.as_deref(),
            Some("git.publish")
        );
    }

    #[test]
    fn test_status_bar_interactive_pickers_encoding_43_and_languages_58() {
        let mut view = StatusBarView::default();
        let bar_bounds = Rect::from_xywh(0.0, 578.0, 1000.0, 22.0);
        let win_bounds = Rect::from_xywh(0.0, 0.0, 1000.0, 600.0);

        // 1. Encoding picker: step 1 Reopen -> step 2 lists all 43 TextEncoding values
        assert!(view.open_picker_for_command("workbench.action.editor.changeEncoding"));
        let enter = InputEvent::KeyDown(KeyEvent::new(KeyCode::Enter, Modifiers::none()));
        view.handle_event_with_overlay(&enter, bar_bounds, win_bounds);
        let enc_picker = view.active_picker.as_ref().unwrap();
        assert_eq!(enc_picker.items.len(), 43);
        view.active_picker.as_mut().unwrap().set_filter("utf16le");
        view.handle_event_with_overlay(&enter, bar_bounds, win_bounds);
        assert_eq!(
            view.take_picker_result(),
            Some(StatusBarPickerResult::ReopenWithEncoding(TextEncoding::Utf16Le))
        );

        // 2. Language Mode picker: Auto Detect + 58 built-in languages = 59+ items
        assert!(view.open_picker_for_command("workbench.action.editor.changeLanguageMode"));
        assert!(view.active_picker.as_ref().unwrap().items.len() >= 59);
        view.active_picker.as_mut().unwrap().set_filter("typescriptreact");
        view.handle_event_with_overlay(&enter, bar_bounds, win_bounds);
        assert_eq!(
            view.take_picker_result(),
            Some(StatusBarPickerResult::ChangeLanguageMode(Some(
                "typescriptreact".to_string()
            )))
        );

        // 3. Indentation picker: Indent Using Spaces -> select width 2
        assert!(view.open_picker_for_command("editor.action.changeIndentation"));
        view.handle_event_with_overlay(&enter, bar_bounds, win_bounds);
        let up = InputEvent::KeyDown(KeyEvent::new(KeyCode::ArrowUp, Modifiers::none()));
        view.handle_event_with_overlay(&up, bar_bounds, win_bounds); // 4 -> 3
        view.handle_event_with_overlay(&up, bar_bounds, win_bounds); // 3 -> 2
        view.handle_event_with_overlay(&enter, bar_bounds, win_bounds);
        assert_eq!(
            view.take_picker_result(),
            Some(StatusBarPickerResult::IndentUsingSpaces(2))
        );

        // 4. EOL picker: select CRLF
        assert!(view.open_picker_for_command("workbench.action.editor.changeEOL"));
        let down = InputEvent::KeyDown(KeyEvent::new(KeyCode::ArrowDown, Modifiers::none()));
        view.handle_event_with_overlay(&down, bar_bounds, win_bounds);
        view.handle_event_with_overlay(&enter, bar_bounds, win_bounds);
        assert_eq!(
            view.take_picker_result(),
            Some(StatusBarPickerResult::ChangeEol(LineEnding::CrLf))
        );
    }

    #[test]
    fn test_status_bar_right_click_hide_show_persistence() {
        let mut bar = StatusBar::new();
        bar.set_indentation(true, 4);
        bar.set_encoding(TextEncoding::Utf8);
        bar.set_eol(LineEnding::Lf);

        let mut view = StatusBarView::new(bar);
        let bar_bounds = Rect::from_xywh(0.0, 578.0, 1000.0, 22.0);
        let win_bounds = Rect::from_xywh(0.0, 0.0, 1000.0, 600.0);

        // Right-click on status bar opens hide/show context menu
        let rclick = InputEvent::MouseDown(MouseEvent::new(
            Point::new(500.0, 588.0),
            MouseButton::Right,
        ));
        assert_eq!(
            view.handle_event_with_overlay(&rclick, bar_bounds, win_bounds),
            EventResult::Consumed
        );
        let menu_bounds = view.context_menu.as_ref().unwrap().bounds(win_bounds);
        let first_id = view.context_menu.as_ref().unwrap().entries[0].item_id.clone();

        // Click first menu item -> hides it
        let click_first = InputEvent::MouseDown(MouseEvent::new(
            Point::new(menu_bounds.min_x() + 16.0, menu_bounds.min_y() + 12.0),
            MouseButton::Left,
        ));
        view.handle_event_with_overlay(&click_first, bar_bounds, win_bounds);
        assert!(view.model.is_item_hidden(&first_id));
        assert!(view.model.right_items().iter().all(|i| i.id != first_id));

        // Hidden item IDs round-trip cleanly for persistence
        let persisted = view.model.hidden_item_ids();
        assert_eq!(persisted, vec![first_id.clone()]);
        let mut restored = StatusBar::new();
        restored.set_indentation(true, 4);
        restored.set_hidden_item_ids(persisted);
        assert!(restored.is_item_hidden(&first_id));
    }

    #[test]
    fn test_status_bar_right_items_order_and_hit_testing() {
        let mut bar = StatusBar::new();
        bar.set_git_branch(Some("main"), false);
        bar.set_git_blame(Some("Alice, 1h ago"), None);
        bar.set_cursor_position(1, 1, 0, 0, 1);
        bar.set_indentation(true, 4);
        bar.set_encoding(TextEncoding::Utf8);
        bar.set_eol(LineEnding::CrLf);
        bar.set_language_mode("markdown", None);
        bar.set_item(StatusBarItem {
            id: "ext.defaultPriority".to_string(),
            text: "Ext".to_string(),
            tooltip: None,
            command: Some("ext.action".to_string()),
            alignment: StatusBarAlignment::Right,
            priority: 0,
        });
        bar.set_notifications(0, false);

        let mut view = StatusBarView::new(bar);
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();
        let bounds = Rect::from_xywh(0.0, 578.0, 1200.0, 22.0);
        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);

        // Visual left-to-right order of right-aligned items:
        // <blame> Ln 1, Col 1 Spaces: 4 UTF-8 CRLF Markdown Ext 🔔
        let rects = view.item_rects(bounds, &font);
        let right_rects: Vec<(String, Rect)> = rects
            .into_iter()
            .filter(|(item, _)| item.alignment == StatusBarAlignment::Right)
            .map(|(item, rect)| (item.id, rect))
            .collect();
        let right_ids: Vec<&str> = right_rects.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(
            right_ids,
            vec![
                STATUS_GIT_BLAME_ID,
                STATUS_CURSOR_POSITION_ID,
                STATUS_INDENTATION_ID,
                STATUS_ENCODING_ID,
                STATUS_EOL_ID,
                STATUS_LANGUAGE_MODE_ID,
                "ext.defaultPriority",
                STATUS_NOTIFICATIONS_ID,
            ]
        );

        // X coordinates strictly increase from left to right, with bell at the far right edge
        for pair in right_rects.windows(2) {
            assert!(
                pair[0].1.max_x() < pair[1].1.min_x(),
                "expected {} ({:?}) to be left of {} ({:?})",
                pair[0].0,
                pair[0].1,
                pair[1].0,
                pair[1].1
            );
        }
        let bell_rect = right_rects.last().unwrap().1;
        assert!(
            (bell_rect.max_x() - (bounds.max_x() - 8.0)).abs() < 0.01,
            "notifications bell should sit at the far right edge"
        );

        // ordered_visible_items() matches visual left-to-right order (left group, then right group)
        let ordered_ids: Vec<String> = view
            .ordered_visible_items()
            .into_iter()
            .map(|i| i.id)
            .collect();
        assert_eq!(
            ordered_ids,
            vec![
                STATUS_GIT_BRANCH_ID.to_string(),
                STATUS_GIT_BLAME_ID.to_string(),
                STATUS_CURSOR_POSITION_ID.to_string(),
                STATUS_INDENTATION_ID.to_string(),
                STATUS_ENCODING_ID.to_string(),
                STATUS_EOL_ID.to_string(),
                STATUS_LANGUAGE_MODE_ID.to_string(),
                "ext.defaultPriority".to_string(),
                STATUS_NOTIFICATIONS_ID.to_string(),
            ]
        );

        // Click hit-testing matches rendered rects for right-side items
        let expected_commands = [
            (STATUS_GIT_BLAME_ID, "git.toggleInlineBlame"),
            (STATUS_CURSOR_POSITION_ID, "workbench.action.gotoLine"),
            (STATUS_INDENTATION_ID, "editor.action.changeIndentation"),
            (STATUS_ENCODING_ID, "workbench.action.editor.changeEncoding"),
            (STATUS_EOL_ID, "workbench.action.editor.changeEOL"),
            (
                STATUS_LANGUAGE_MODE_ID,
                "workbench.action.editor.changeLanguageMode",
            ),
            ("ext.defaultPriority", "ext.action"),
            (STATUS_NOTIFICATIONS_ID, "notifications.showList"),
        ];
        for (id, expected_cmd) in expected_commands {
            let rect = right_rects.iter().find(|(rid, _)| rid == id).unwrap().1;
            view.close_overlays();
            view.last_action = None;
            let click = InputEvent::MouseDown(MouseEvent::new(
                Point::new(rect.min_x() + rect.width() * 0.5, rect.min_y() + 10.0),
                MouseButton::Left,
            ));
            assert_eq!(view.handle_event(&click, bounds), EventResult::Consumed);
            assert_eq!(
                view.last_action,
                Some(StatusBarAction::ExecuteCommand(expected_cmd.to_string())),
                "clicking status bar item {id} should invoke {expected_cmd}"
            );
        }
    }

    #[test]
    fn test_status_bar_git_sync_label_formatting() {
        let mut bar = StatusBar::new();

        // Up to date (0 behind, 0 ahead) -> omit counts entirely
        bar.set_git_sync(true, 0, 0, true, false);
        assert_eq!(bar.item(STATUS_GIT_SYNC_ID).unwrap().text, "$(sync)");
        assert_eq!(
            bar.item(STATUS_GIT_SYNC_ID).unwrap().tooltip.as_deref(),
            Some("Synchronize Changes")
        );

        // Ahead and behind -> number before arrow: {behind}↓ {ahead}↑
        bar.set_git_sync(true, 3, 2, true, false);
        assert_eq!(bar.item(STATUS_GIT_SYNC_ID).unwrap().text, "$(sync) 2↓ 3↑");

        // Only ahead
        bar.set_git_sync(true, 4, 0, true, false);
        assert_eq!(bar.item(STATUS_GIT_SYNC_ID).unwrap().text, "$(sync) 0↓ 4↑");

        // Only behind
        bar.set_git_sync(true, 0, 5, true, false);
        assert_eq!(bar.item(STATUS_GIT_SYNC_ID).unwrap().text, "$(sync) 5↓ 0↑");

        // Read-only remote: omits ahead, shows only {behind}↓ or empty when behind == 0
        bar.set_git_sync_with_remote(true, 3, 0, true, false, true);
        assert_eq!(bar.item(STATUS_GIT_SYNC_ID).unwrap().text, "$(sync)");

        bar.set_git_sync_with_remote(true, 3, 2, true, false, true);
        assert_eq!(bar.item(STATUS_GIT_SYNC_ID).unwrap().text, "$(sync) 2↓");

        // Syncing & no upstream & inactive repo
        bar.set_git_sync(true, 1, 1, true, true);
        assert_eq!(bar.item(STATUS_GIT_SYNC_ID).unwrap().text, "$(sync~spin)");

        bar.set_git_sync(true, 0, 0, false, false);
        assert_eq!(
            bar.item(STATUS_GIT_SYNC_ID).unwrap().text,
            "$(cloud-upload) Publish Branch"
        );

        bar.set_git_sync(false, 0, 0, true, false);
        assert!(bar.item(STATUS_GIT_SYNC_ID).is_none());
    }

    #[test]
    fn test_status_bar_git_sync_tooltip_vscode_parity() {
        let mut bar = StatusBar::new();

        // 0 ahead, 0 behind -> "Synchronize Changes"
        bar.set_git_sync_with_upstream(true, 0, 0, true, false, false, Some("origin/main"));
        assert_eq!(bar.item(STATUS_GIT_SYNC_ID).unwrap().text, "$(sync)");
        assert_eq!(
            bar.item(STATUS_GIT_SYNC_ID).unwrap().tooltip.as_deref(),
            Some("Synchronize Changes")
        );

        // Singular / plural pull only
        bar.set_git_sync_with_upstream(true, 0, 1, true, false, false, Some("origin/main"));
        assert_eq!(bar.item(STATUS_GIT_SYNC_ID).unwrap().text, "$(sync) 1↓ 0↑");
        assert_eq!(
            bar.item(STATUS_GIT_SYNC_ID).unwrap().tooltip.as_deref(),
            Some("Pull 1 commit from origin/main")
        );

        bar.set_git_sync_with_upstream(true, 0, 5, true, false, false, Some("origin/main"));
        assert_eq!(bar.item(STATUS_GIT_SYNC_ID).unwrap().text, "$(sync) 5↓ 0↑");
        assert_eq!(
            bar.item(STATUS_GIT_SYNC_ID).unwrap().tooltip.as_deref(),
            Some("Pull 5 commits from origin/main")
        );

        // Singular / plural push only
        bar.set_git_sync_with_upstream(true, 1, 0, true, false, false, Some("origin/main"));
        assert_eq!(bar.item(STATUS_GIT_SYNC_ID).unwrap().text, "$(sync) 0↓ 1↑");
        assert_eq!(
            bar.item(STATUS_GIT_SYNC_ID).unwrap().tooltip.as_deref(),
            Some("Push 1 commit to origin/main")
        );

        bar.set_git_sync_with_upstream(true, 4, 0, true, false, false, Some("origin/main"));
        assert_eq!(bar.item(STATUS_GIT_SYNC_ID).unwrap().text, "$(sync) 0↓ 4↑");
        assert_eq!(
            bar.item(STATUS_GIT_SYNC_ID).unwrap().tooltip.as_deref(),
            Some("Push 4 commits to origin/main")
        );

        // Pull and push combined (always plural "commits", matching VS Code repository.ts)
        bar.set_git_sync_with_upstream(true, 1, 1, true, false, false, Some("origin/main"));
        assert_eq!(bar.item(STATUS_GIT_SYNC_ID).unwrap().text, "$(sync) 1↓ 1↑");
        assert_eq!(
            bar.item(STATUS_GIT_SYNC_ID).unwrap().tooltip.as_deref(),
            Some("Pull 1 and push 1 commits between origin/main")
        );

        bar.set_git_sync_with_upstream(true, 3, 2, true, false, false, Some("origin/main"));
        assert_eq!(bar.item(STATUS_GIT_SYNC_ID).unwrap().text, "$(sync) 2↓ 3↑");
        assert_eq!(
            bar.item(STATUS_GIT_SYNC_ID).unwrap().tooltip.as_deref(),
            Some("Pull 2 and push 3 commits between origin/main")
        );

        // Read-only remote omits push from both label and tooltip
        bar.set_git_sync_with_upstream(true, 3, 0, true, false, true, Some("origin/main"));
        assert_eq!(bar.item(STATUS_GIT_SYNC_ID).unwrap().text, "$(sync)");
        assert_eq!(
            bar.item(STATUS_GIT_SYNC_ID).unwrap().tooltip.as_deref(),
            Some("Synchronize Changes")
        );

        bar.set_git_sync_with_upstream(true, 3, 1, true, false, true, Some("origin/main"));
        assert_eq!(bar.item(STATUS_GIT_SYNC_ID).unwrap().text, "$(sync) 1↓");
        assert_eq!(
            bar.item(STATUS_GIT_SYNC_ID).unwrap().tooltip.as_deref(),
            Some("Pull 1 commit from origin/main")
        );

        bar.set_git_sync_with_upstream(true, 3, 2, true, false, true, Some("origin/main"));
        assert_eq!(bar.item(STATUS_GIT_SYNC_ID).unwrap().text, "$(sync) 2↓");
        assert_eq!(
            bar.item(STATUS_GIT_SYNC_ID).unwrap().tooltip.as_deref(),
            Some("Pull 2 commits from origin/main")
        );

        // Upstream ref normalization (`refs/remotes/` prefix stripped, whitespace trimmed)
        bar.set_git_sync_with_upstream(
            true,
            1,
            2,
            true,
            false,
            false,
            Some("  refs/remotes/upstream/feature/sync  "),
        );
        assert_eq!(
            bar.item(STATUS_GIT_SYNC_ID).unwrap().tooltip.as_deref(),
            Some("Pull 2 and push 1 commits between upstream/feature/sync")
        );

        // Missing or empty upstream falls back cleanly to "Synchronize Changes"
        bar.set_git_sync_with_upstream(true, 2, 1, true, false, false, None);
        assert_eq!(
            bar.item(STATUS_GIT_SYNC_ID).unwrap().tooltip.as_deref(),
            Some("Synchronize Changes")
        );

        bar.set_git_sync_with_upstream(true, 2, 1, true, false, false, Some("   "));
        assert_eq!(
            bar.item(STATUS_GIT_SYNC_ID).unwrap().tooltip.as_deref(),
            Some("Synchronize Changes")
        );

        bar.set_git_sync_with_upstream(true, 2, 1, true, false, false, Some("refs/remotes/"));
        assert_eq!(
            bar.item(STATUS_GIT_SYNC_ID).unwrap().tooltip.as_deref(),
            Some("Synchronize Changes")
        );
    }
}
