//! The Welcome (Get Started) page: start actions and recently opened folders.

use parking_lot::RwLock;
use rustcode_platform::render::{
    push_label_glyph_runs, EventResult, FontMetrics, InputEvent, MouseButton, Point, Quad, Rect,
    Rgba, Scene, View, WorkbenchThemeStyles,
};
use std::path::PathBuf;

pub const WELCOME_URI: &str = "rustcode://welcome";

const MAX_RECENT: usize = 8;

/// Link label and command of the Start and Help sections.
const START_LINKS: [(&str, &str); 3] = [
    ("$(new-file) New File...", "workbench.action.files.newUntitledFile"),
    ("$(go-to-file) Open File...", "workbench.action.files.openFile"),
    ("$(folder-opened) Open Folder...", "workbench.action.files.openFolder"),
];
const HELP_LINKS: [(&str, &str); 3] = [
    ("$(terminal) Show All Commands", "workbench.action.showCommands"),
    ("$(keyboard) Keyboard Shortcuts", "workbench.action.openGlobalKeybindings"),
    ("$(symbol-color) Color Theme", "workbench.action.selectTheme"),
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WelcomeAction {
    Command(String),
    OpenRecent(PathBuf),
}

#[derive(Default)]
pub struct WelcomeView {
    recent: Vec<PathBuf>,
    hit_targets: RwLock<Vec<(Rect, WelcomeAction)>>,
    last_action: Option<WelcomeAction>,
}

impl WelcomeView {
    pub fn new(mut recent: Vec<PathBuf>) -> Self {
        recent.truncate(MAX_RECENT);
        Self {
            recent,
            ..Self::default()
        }
    }

    pub fn take_last_action(&mut self) -> Option<WelcomeAction> {
        self.last_action.take()
    }

    /// Rects of the links drawn by the last render.
    pub fn link_targets(&self) -> Vec<(Rect, WelcomeAction)> {
        self.hit_targets.read().clone()
    }
}

/// Draw one line of text and return the rect it occupies.
fn line(
    scene: &mut Scene,
    text: &str,
    origin: Point,
    width: f32,
    font: &FontMetrics,
    size: f32,
    color: Rgba,
) -> Rect {
    let height = (size * 1.8).round();
    let rect = Rect::from_xywh(origin.x, origin.y, width, height);
    let _ = push_label_glyph_runs(
        scene, text, origin, rect, font, size, color, false, false, false,
    );
    rect
}

impl View for WelcomeView {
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
        let mut targets = Vec::new();
        scene.push_clip(bounds);
        scene.push_finite_quad(Quad::new(bounds).with_background(theme.editor_background));

        let x = bounds.min_x() + 40.0;
        let width = (bounds.width() - 80.0).max(120.0);
        let mut y = bounds.min_y() + 32.0;
        let title_size = font.font_size * 2.2;
        let heading_size = font.font_size * 1.4;
        let link = theme.chrome.link_fg;

        let title = line(
            scene,
            "RustCode",
            Point::new(x, y),
            width,
            font,
            title_size,
            theme.editor_foreground,
        );
        y += title.height() + 16.0;

        for (heading, links) in [("Start", START_LINKS), ("Help", HELP_LINKS)] {
            let rect = line(
                scene,
                heading,
                Point::new(x, y),
                width,
                font,
                heading_size,
                theme.editor_foreground,
            );
            y += rect.height() + 4.0;
            for (label, command) in links {
                let rect = line(
                    scene,
                    label,
                    Point::new(x, y),
                    width.min(320.0),
                    font,
                    font.font_size,
                    link,
                );
                targets.push((rect, WelcomeAction::Command(command.to_string())));
                y += rect.height();
            }
            y += 16.0;
        }

        let rect = line(
            scene,
            "Recent",
            Point::new(x, y),
            width,
            font,
            heading_size,
            theme.editor_foreground,
        );
        y += rect.height() + 4.0;
        if self.recent.is_empty() {
            line(
                scene,
                "You have no recent folders.",
                Point::new(x, y),
                width,
                font,
                font.font_size,
                theme.chrome.description_fg,
            );
        }
        for path in &self.recent {
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.display().to_string());
            let text = format!("{name}   {}", path.display());
            let rect = line(
                scene,
                &text,
                Point::new(x, y),
                width,
                font,
                font.font_size,
                link,
            );
            targets.push((rect, WelcomeAction::OpenRecent(path.clone())));
            y += rect.height();
        }
        scene.pop_clip();
        *self.hit_targets.write() = targets;
    }

    fn handle_event(&mut self, event: &InputEvent, bounds: Rect) -> EventResult {
        let InputEvent::MouseDown(mouse) = event else {
            return EventResult::Ignored;
        };
        if mouse.button != MouseButton::Left || !bounds.contains(mouse.position) {
            return EventResult::Ignored;
        }
        let action = self
            .hit_targets
            .read()
            .iter()
            .find(|(rect, _)| rect.contains(mouse.position))
            .map(|(_, action)| action.clone());
        match action {
            Some(action) => {
                self.last_action = Some(action);
                EventResult::Consumed
            }
            None => EventResult::Ignored,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustcode_platform::render::MouseEvent;

    #[test]
    fn test_welcome_lists_recent_folders_and_reports_clicks() {
        let mut view = WelcomeView::new(vec![PathBuf::from("/work/demo")]);
        let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 700.0);
        let mut scene = Scene::new();
        view.render(
            bounds,
            &WorkbenchThemeStyles::dark_default(),
            &FontMetrics::default_ui(),
            &mut scene,
        );
        assert!(scene.contains_text("Recent"));
        let (rect, action) = view.link_targets().pop().unwrap();
        assert_eq!(action, WelcomeAction::OpenRecent(PathBuf::from("/work/demo")));

        let click = InputEvent::MouseDown(MouseEvent::new(
            Point::new(rect.min_x() + 2.0, rect.min_y() + 2.0),
            MouseButton::Left,
        ));
        assert_eq!(view.handle_event(&click, bounds), EventResult::Consumed);
        assert_eq!(view.take_last_action(), Some(action));
    }
}
