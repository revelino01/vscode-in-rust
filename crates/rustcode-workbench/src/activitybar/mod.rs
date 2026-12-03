//! Activity Bar icon strip, view containers, and GPUI ActivityBarView component.

use rustcode_platform::render::{
    CursorShape, Edges, EventResult, FontMetrics, GlyphRun, InputEvent, Point, Quad, Rect, Scene,
    View, WorkbenchThemeStyles,
};
use rustcode_platform::Localizer;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActivityBarItem {
    pub id: String,
    pub title: String,
    pub icon: String,
    pub view_container_id: String,
    pub badge: Option<u32>,
}

#[derive(Debug, Clone)]
pub struct ActivityBar {
    pub items: Vec<ActivityBarItem>,
    pub active_item_index: usize,
}

impl Default for ActivityBar {
    fn default() -> Self {
        Self::new()
    }
}

impl ActivityBar {
    pub fn new() -> Self {
        Self {
            items: vec![
                ActivityBarItem {
                    id: "workbench.view.explorer".to_string(),
                    title: "Explorer".to_string(),
                    icon: "files".to_string(),
                    view_container_id: "explorer".to_string(),
                    badge: None,
                },
                ActivityBarItem {
                    id: "workbench.view.search".to_string(),
                    title: "Search".to_string(),
                    icon: "search".to_string(),
                    view_container_id: "search".to_string(),
                    badge: None,
                },
                ActivityBarItem {
                    id: "workbench.view.scm".to_string(),
                    title: "Source Control".to_string(),
                    icon: "source-control".to_string(),
                    view_container_id: "scm".to_string(),
                    badge: None,
                },
                ActivityBarItem {
                    id: "workbench.view.debug".to_string(),
                    title: "Run and Debug".to_string(),
                    icon: "debug".to_string(),
                    view_container_id: "debug".to_string(),
                    badge: None,
                },
                ActivityBarItem {
                    id: "workbench.view.extensions".to_string(),
                    title: "Extensions".to_string(),
                    icon: "extensions".to_string(),
                    view_container_id: "extensions".to_string(),
                    badge: None,
                },
                ActivityBarItem {
                    id: "workbench.view.testing".to_string(),
                    title: "Testing".to_string(),
                    icon: "beaker".to_string(),
                    view_container_id: "testing".to_string(),
                    badge: None,
                },
            ],
            active_item_index: 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActivityBarAction {
    SelectView(String),
    ToggleSidebar,
}

pub struct ActivityBarView {
    pub model: ActivityBar,
    pub last_action: Option<ActivityBarAction>,
    pub localizer: Localizer,
}

impl Default for ActivityBarView {
    fn default() -> Self {
        Self::new(ActivityBar::new())
    }
}

impl ActivityBarView {
    pub fn new(model: ActivityBar) -> Self {
        Self {
            model,
            last_action: None,
            localizer: Localizer::default(),
        }
    }

    pub fn localized_title(&self, item: &ActivityBarItem) -> String {
        let key = match item.view_container_id.as_str() {
            "explorer" => Some("activityBar.explorer"),
            "search" => Some("activityBar.search"),
            "scm" => Some("activityBar.scm"),
            "debug" => Some("activityBar.debug"),
            "extensions" => Some("activityBar.extensions"),
            "testing" => Some("activityBar.testing"),
            _ => None,
        };
        match key {
            Some(k) => self.localizer.t(k, &item.title),
            None => item.title.clone(),
        }
    }

    pub fn active_item(&self) -> Option<&ActivityBarItem> {
        self.model.items.get(self.model.active_item_index)
    }

    pub fn set_active_index(&mut self, index: usize) {
        if index < self.model.items.len() {
            self.model.active_item_index = index;
        }
    }

    pub fn set_badge(&mut self, item_id: &str, badge: Option<u32>) {
        if let Some(item) = self.model.items.iter_mut().find(|i| i.id == item_id) {
            item.badge = badge;
        }
    }

    pub fn cursor_shape_at(&self, pos: Point, bounds: Rect) -> CursorShape {
        if !bounds.is_finite_positive() || !bounds.contains(pos) {
            return CursorShape::Default;
        }
        let slot_h = 48.0;
        let idx = ((pos.y - bounds.min_y()) / slot_h).floor() as isize;
        if idx >= 0 && (idx as usize) < self.model.items.len() {
            CursorShape::Pointer
        } else {
            CursorShape::Default
        }
    }
}

impl View for ActivityBarView {
    fn render(
        &self,
        bounds: Rect,
        theme: &WorkbenchThemeStyles,
        font: &FontMetrics,
        scene: &mut Scene,
    ) {
        // Background + optional High Contrast right edge border
        scene.push_quad(Quad::new(bounds).with_background(theme.activity_bar_bg));
        theme.push_contrast_edges(scene, bounds, Edges::new(0.0, 1.0, 0.0, 0.0));

        let slot_h = 48.0;
        for (idx, item) in self.model.items.iter().enumerate() {
            let slot_y = bounds.min_y() + idx as f32 * slot_h;
            if slot_y + slot_h > bounds.max_y() {
                break;
            }

            let is_active = idx == self.model.active_item_index;

            if is_active {
                // Active indicator on the left
                let bar_rect = Rect::from_xywh(bounds.min_x(), slot_y, 2.0, slot_h);
                scene.push_quad(Quad::new(bar_rect).with_background(theme.activity_bar_active_border));
            }

            // Short abbreviation / icon label
            let icon_str = match item.view_container_id.as_str() {
                "explorer" => "EXP",
                "search" => "SRC",
                "scm" => "SCM",
                "debug" => "DBG",
                "extensions" => "EXT",
                "testing" => "TST",
                _ => &item.title[..item.title.len().min(3)],
            };

            let text_color = if is_active {
                theme.activity_bar_fg
            } else {
                theme.activity_bar_inactive_fg
            };

            let text_w = font.text_width(icon_str);
            let text_x = bounds.min_x() + (bounds.width() - text_w) / 2.0;
            let text_y = slot_y + (slot_h - font.line_height) / 2.0;

            scene.push_text(
                GlyphRun::new(
                    icon_str.to_string(),
                    Point::new(text_x, text_y),
                    Rect::from_xywh(text_x, text_y, text_w, font.line_height),
                    text_color,
                    font.font_size,
                )
                .with_font_metrics(font),
            );

            // Badge indicator if present
            if let Some(badge) = item.badge {
                let badge_str = badge.to_string();
                let badge_size = font.font_size * 0.8;
                let b_w = (font.text_width_sized(&badge_str, badge_size) + 8.0).max(16.0);
                let b_h = 14.0;
                let b_x = bounds.max_x() - b_w - 4.0;
                let b_y = slot_y + 4.0;

                scene.push_quad(
                    Quad::new(Rect::from_xywh(b_x, b_y, b_w, b_h))
                        .with_background(theme.activity_bar_badge_bg)
                        .with_corner_radius(4.0),
                );

                scene.push_text(
                    GlyphRun::new(
                        badge_str,
                        Point::new(b_x + 4.0, b_y),
                        Rect::from_xywh(b_x + 4.0, b_y, b_w - 8.0, b_h),
                        theme.activity_bar_badge_fg,
                        badge_size,
                    )
                    .with_font_metrics(font),
                );
            }
        }
    }

    fn handle_event(&mut self, event: &InputEvent, bounds: Rect) -> EventResult {
        if let InputEvent::MouseDown(mouse) = event {
            if !bounds.contains(mouse.position) {
                return EventResult::Ignored;
            }
            let slot_h = 48.0;
            let idx = ((mouse.position.y - bounds.min_y()) / slot_h).floor() as usize;
            if idx < self.model.items.len() {
                if idx == self.model.active_item_index {
                    self.last_action = Some(ActivityBarAction::ToggleSidebar);
                } else {
                    self.model.active_item_index = idx;
                    let v_id = self.model.items[idx].view_container_id.clone();
                    self.last_action = Some(ActivityBarAction::SelectView(v_id));
                }
                EventResult::Consumed
            } else {
                EventResult::Ignored
            }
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
    fn test_activity_bar_view_render_and_click() {
        let mut view = ActivityBarView::default();
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();

        let bounds = Rect::from_xywh(0.0, 0.0, 48.0, 600.0);
        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);

        assert!(!scene.quads().is_empty());
        assert!(scene.contains_text("EXP"));

        // Click search icon (slot 1)
        let click_ev = InputEvent::MouseDown(MouseEvent::new(
            Point::new(24.0, 48.0 + 20.0),
            rustcode_platform::render::MouseButton::Left,
        ));
        let res = view.handle_event(&click_ev, bounds);
        assert_eq!(res, EventResult::Consumed);
        assert_eq!(view.model.active_item_index, 1);
        assert_eq!(
            view.last_action,
            Some(ActivityBarAction::SelectView("search".to_string()))
        );

        // Click active search icon again -> ToggleSidebar
        let res2 = view.handle_event(&click_ev, bounds);
        assert_eq!(res2, EventResult::Consumed);
        assert_eq!(view.last_action, Some(ActivityBarAction::ToggleSidebar));
    }

    #[test]
    fn test_activity_bar_testing_index_5_and_badge() {
        let mut view = ActivityBarView::default();
        assert_eq!(view.model.items.len(), 6);
        assert_eq!(view.model.items[4].id, "workbench.view.extensions");
        assert_eq!(view.model.items[5].id, "workbench.view.testing");
        assert_eq!(view.model.items[5].title, "Testing");

        view.set_badge("workbench.view.testing", Some(3));
        assert_eq!(view.model.items[5].badge, Some(3));

        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();
        let bounds = Rect::from_xywh(0.0, 0.0, 48.0, 600.0);
        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);
        assert!(scene.contains_text("TST"));
        assert!(scene.contains_text("3"));

        let click_testing = InputEvent::MouseDown(MouseEvent::new(
            Point::new(24.0, 5.0 * 48.0 + 20.0),
            rustcode_platform::render::MouseButton::Left,
        ));
        assert_eq!(view.handle_event(&click_testing, bounds), EventResult::Consumed);
        assert_eq!(view.model.active_item_index, 5);
        assert_eq!(
            view.last_action,
            Some(ActivityBarAction::SelectView("testing".to_string()))
        );
    }
}
