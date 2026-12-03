//! Status bar item management, sorting, and GPUI StatusBarView component.

use parking_lot::RwLock;
use rustcode_platform::render::{
    measure_label_width, push_label_glyph_runs, CursorShape, Edges, EventResult, FontMetrics,
    InputEvent, Point, Quad, Rect, Scene, View, WorkbenchThemeStyles,
};
use rustcode_platform::Localizer;
use serde::{Deserialize, Serialize};

pub const STATUS_GIT_BRANCH_ID: &str = "workbench.status.gitBranch";
pub const STATUS_GIT_BLAME_ID: &str = "workbench.status.gitBlame";
pub const STATUS_TASKS_ID: &str = "workbench.status.tasks";
pub const STATUS_PROBLEMS_ID: &str = "workbench.status.problems";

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
}

impl StatusBar {
    pub fn new() -> Self {
        Self { items: Vec::new() }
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

    /// Returns left-aligned items sorted by priority (higher priority first).
    pub fn left_items(&self) -> Vec<&StatusBarItem> {
        let mut left: Vec<_> = self
            .items
            .iter()
            .filter(|i| i.alignment == StatusBarAlignment::Left)
            .collect();
        left.sort_by_key(|a| std::cmp::Reverse(a.priority));
        left
    }

    /// Returns right-aligned items sorted by priority (higher priority first).
    pub fn right_items(&self) -> Vec<&StatusBarItem> {
        let mut right: Vec<_> = self
            .items
            .iter()
            .filter(|i| i.alignment == StatusBarAlignment::Right)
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
            last_font: RwLock::new(FontMetrics::default_monospace()),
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

        // Left items
        let mut cur_x = bounds.min_x() + 8.0;
        for item in self.model.left_items() {
            let mut localized = item.clone();
            localized.text = self.localized_item_text(item);
            let w = measure_label_width(&localized.text, font, item_font_size);
            let rect = Rect::from_xywh(cur_x, bounds.min_y(), w, bounds.height());
            result.push((localized, rect));
            cur_x += w + 14.0;
        }

        // Right items
        let mut right_x = bounds.max_x() - 8.0;
        for item in self.model.right_items() {
            let mut localized = item.clone();
            localized.text = self.localized_item_text(item);
            let w = measure_label_width(&localized.text, font, item_font_size);
            right_x -= w;
            let rect = Rect::from_xywh(right_x, bounds.min_y(), w, bounds.height());
            result.push((localized, rect));
            right_x -= 14.0;
        }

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

        // Status bar background quad + optional High Contrast top edge border
        scene.push_quad(Quad::new(bounds).with_background(theme.statusbar_bg));
        theme.push_contrast_edges(scene, bounds, Edges::new(1.0, 0.0, 0.0, 0.0));

        let item_font_size = font.font_size * 0.9;
        let rects = self.item_rects(bounds, font);
        for (item, rect) in rects {
            let text_y = rect.min_y() + (bounds.height() - font.line_height) / 2.0;
            let mut color = theme.statusbar_fg;
            if item.id == "workbench.status.remoteIndicator" {
                scene.push_finite_quad(
                    Quad::new(rect).with_background(theme.chrome.status_remote_bg),
                );
                color = theme.chrome.status_remote_fg;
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
        if let InputEvent::MouseDown(mouse) = event {
            if !bounds.contains(mouse.position) {
                return EventResult::Ignored;
            }
            let font = self.last_font.read().clone();
            let rects = self.item_rects(bounds, &font);

            for (item, rect) in rects {
                if rect.contains(mouse.position) {
                    if let Some(cmd) = item.command {
                        self.last_action = Some(StatusBarAction::ExecuteCommand(cmd));
                        return EventResult::Consumed;
                    }
                }
            }
            EventResult::Ignored
        } else {
            EventResult::Ignored
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustcode_platform::render::MouseEvent;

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
            rustcode_platform::render::MouseButton::Left,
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
        assert_eq!(bar.item(STATUS_GIT_BRANCH_ID).unwrap().text, "$(git-branch) feature/m5*");

        bar.set_git_branch(None, false);
        assert!(bar.item(STATUS_GIT_BRANCH_ID).is_none());
    }
}
