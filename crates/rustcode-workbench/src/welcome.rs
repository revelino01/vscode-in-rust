//! The Welcome (Get Started) page: start actions, recently opened folders,
//! and interactive rich-Markdown Walkthroughs.

use parking_lot::RwLock;
use rustcode_platform::render::{
    measure_markdown, push_label_glyph_runs, render_markdown, CursorShape, EventResult,
    FontMetrics, InputEvent, MarkdownRenderOptions, MouseButton, Point, Quad, Rect, Rgba, Scene,
    View, WorkbenchThemeStyles,
};
use rustcode_platform::theme::ColorTheme;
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WalkthroughStep {
    pub id: String,
    pub title: String,
    pub description_md: String,
    pub completed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Walkthrough {
    pub id: String,
    pub title: String,
    pub description: String,
    pub steps: Vec<WalkthroughStep>,
}

impl Walkthrough {
    pub fn default_get_started() -> Self {
        Self {
            id: "rustcode.getStarted".to_string(),
            title: "Get Started with RustCode".to_string(),
            description: "Customize themes, explore commands, and preview rich Markdown."
                .to_string(),
            steps: vec![
                WalkthroughStep {
                    id: "pickTheme".to_string(),
                    title: "Choose your Color & Icon Themes".to_string(),
                    description_md: concat!(
                        "Personalize your workspace with **Color Themes**, **SVG File Icons**, ",
                        "and **Product Icon Themes**.\n\n",
                        "- [Choose Color Theme](command:workbench.action.selectTheme)\n",
                        "- [Choose File Icon Theme](command:workbench.action.selectIconTheme)\n",
                        "- [Choose Product Icon Theme](command:workbench.action.selectProductIconTheme)"
                    )
                    .to_string(),
                    completed: false,
                },
                WalkthroughStep {
                    id: "commands".to_string(),
                    title: "Find & Run Commands".to_string(),
                    description_md: concat!(
                        "Use the Command Palette (`Ctrl+Shift+P`) to invoke any workbench ",
                        "or extension command.\n\n",
                        "- [Show All Commands](command:workbench.action.showCommands)\n",
                        "- [Keyboard Shortcuts](command:workbench.action.openGlobalKeybindings)"
                    )
                    .to_string(),
                    completed: false,
                },
                WalkthroughStep {
                    id: "markdownAndNotebooks".to_string(),
                    title: "Preview Markdown & Notebooks".to_string(),
                    description_md: concat!(
                        "Open `.ipynb` notebooks or preview Markdown files side-by-side.\n\n",
                        "```rust\nfn main() { println!(\"Welcome to RustCode\"); }\n```\n\n",
                        "- [Open Folder](command:workbench.action.files.openFolder)"
                    )
                    .to_string(),
                    completed: false,
                },
            ],
        }
    }
}

pub struct WelcomeView {
    recent: Vec<PathBuf>,
    pub walkthrough: Walkthrough,
    pub contributed_walkthroughs: Vec<Walkthrough>,
    pub active_walkthrough_index: usize,
    pub active_step: usize,
    pub color_theme: Option<ColorTheme>,
    hovered_point: Option<Point>,
    hit_targets: RwLock<Vec<(Rect, WelcomeAction)>>,
    step_targets: RwLock<Vec<(Rect, usize)>>,
    walkthrough_targets: RwLock<Vec<(Rect, usize)>>,
    last_action: Option<WelcomeAction>,
}

impl Default for WelcomeView {
    fn default() -> Self {
        Self::new(Vec::new())
    }
}

impl WelcomeView {
    pub fn new(mut recent: Vec<PathBuf>) -> Self {
        recent.truncate(MAX_RECENT);
        Self {
            recent,
            walkthrough: Walkthrough::default_get_started(),
            contributed_walkthroughs: Vec::new(),
            active_walkthrough_index: 0,
            active_step: 0,
            color_theme: None,
            hovered_point: None,
            hit_targets: RwLock::new(Vec::new()),
            step_targets: RwLock::new(Vec::new()),
            walkthrough_targets: RwLock::new(Vec::new()),
            last_action: None,
        }
    }

    pub fn set_contributed_walkthroughs(&mut self, walkthroughs: Vec<Walkthrough>) {
        self.contributed_walkthroughs = walkthroughs;
        let total = 1 + self.contributed_walkthroughs.len();
        if self.active_walkthrough_index >= total {
            self.active_walkthrough_index = 0;
            self.active_step = 0;
        }
    }

    pub fn all_walkthroughs(&self) -> Vec<&Walkthrough> {
        let mut all = Vec::with_capacity(1 + self.contributed_walkthroughs.len());
        all.push(&self.walkthrough);
        for wt in &self.contributed_walkthroughs {
            all.push(wt);
        }
        all
    }

    pub fn active_walkthrough(&self) -> &Walkthrough {
        if self.active_walkthrough_index == 0 {
            &self.walkthrough
        } else {
            self.contributed_walkthroughs
                .get(self.active_walkthrough_index - 1)
                .unwrap_or(&self.walkthrough)
        }
    }

    pub fn select_walkthrough(&mut self, id: &str) -> bool {
        if self.walkthrough.id == id {
            self.active_walkthrough_index = 0;
            self.active_step = 0;
            return true;
        }
        if let Some(pos) = self.contributed_walkthroughs.iter().position(|w| w.id == id) {
            self.active_walkthrough_index = pos + 1;
            self.active_step = 0;
            return true;
        }
        false
    }

    pub fn set_theme(&mut self, theme: ColorTheme) {
        self.color_theme = Some(theme);
    }

    pub fn take_last_action(&mut self) -> Option<WelcomeAction> {
        self.last_action.take()
    }

    /// Rects of the links drawn by the last render.
    pub fn link_targets(&self) -> Vec<(Rect, WelcomeAction)> {
        self.hit_targets.read().clone()
    }

    pub fn cursor_shape_at(&self, pos: Point) -> CursorShape {
        if self.hit_targets.read().iter().any(|(r, _)| r.contains(pos))
            || self.step_targets.read().iter().any(|(r, _)| r.contains(pos))
            || self.walkthrough_targets.read().iter().any(|(r, _)| r.contains(pos))
        {
            CursorShape::Pointer
        } else {
            CursorShape::Default
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_walkthrough(
        &self,
        origin: Point,
        col_w: f32,
        max_y: f32,
        theme: &WorkbenchThemeStyles,
        font: &FontMetrics,
        scene: &mut Scene,
        targets: &mut Vec<(Rect, WelcomeAction)>,
        step_targets: &mut Vec<(Rect, usize)>,
    ) -> f32 {
        let heading_size = font.font_size * 1.4;
        let mut y = origin.y;
        let x = origin.x;

        let heading = line(
            scene,
            "Walkthroughs",
            Point::new(x, y),
            col_w,
            font,
            heading_size,
            theme.editor_foreground,
        );
        y += heading.height() + 4.0;

        let active_wt = self.active_walkthrough();
        let mut wt_targets = Vec::new();
        if !self.contributed_walkthroughs.is_empty() {
            let mut pill_x = x;
            let pill_h = (font.line_height + 4.0).max(20.0);
            for (wt_idx, wt) in self.all_walkthroughs().into_iter().enumerate() {
                let pill_w = (font.text_width(&wt.title) + 14.0).min(col_w);
                if pill_x > x && pill_x + pill_w > x + col_w {
                    pill_x = x;
                    y += pill_h + 4.0;
                }
                let pill_rect = Rect::from_xywh(pill_x, y, pill_w, pill_h);
                let is_sel = wt_idx == self.active_walkthrough_index;
                scene.push_finite_quad(
                    Quad::new(pill_rect)
                        .with_background(if is_sel {
                            theme.interactive.welcome_tile_hover_bg
                        } else {
                            theme.interactive.welcome_tile_bg
                        })
                        .with_border(
                            if is_sel {
                                theme.activity_bar_active_border
                            } else {
                                theme.panel_border
                            },
                            1.0,
                        )
                        .with_corner_radius(3.0),
                );
                let _ = push_label_glyph_runs(
                    scene,
                    &wt.title,
                    Point::new(pill_x + 7.0, y + 2.0),
                    Rect::from_xywh(pill_x + 7.0, y, (pill_w - 14.0).max(8.0), pill_h),
                    font,
                    font.font_size * 0.9,
                    theme.editor_foreground,
                    is_sel,
                    false,
                    false,
                );
                wt_targets.push((pill_rect, wt_idx));
                pill_x += pill_w + 6.0;
            }
            y += pill_h + 8.0;
        }
        *self.walkthrough_targets.write() = wt_targets;

        let title_r = line(
            scene,
            &format!("$(star-empty) {}", active_wt.title),
            Point::new(x, y),
            col_w,
            font,
            font.font_size * 1.08,
            theme.editor_foreground,
        );
        y += title_r.height();

        let total_steps = active_wt.steps.len().max(1);
        let done_steps = active_wt.steps.iter().filter(|s| s.completed).count();
        let progress_ratio = (done_steps as f32 / total_steps as f32).clamp(0.0, 1.0);
        let bar_rect = Rect::from_xywh(x, y + 2.0, col_w, 4.0);
        scene.push_finite_quad(
            Quad::new(bar_rect)
                .with_background(theme.panel_border)
                .with_corner_radius(2.0),
        );
        if progress_ratio > 0.0 {
            scene.push_finite_quad(
                Quad::new(Rect::from_xywh(
                    x,
                    y + 2.0,
                    (col_w * progress_ratio).max(4.0),
                    4.0,
                ))
                .with_background(theme.interactive.welcome_progress_fg)
                .with_corner_radius(2.0),
            );
        }
        y += 14.0;

        for (idx, step) in active_wt.steps.iter().enumerate() {
            if y >= max_y {
                break;
            }
            let is_active = idx == self.active_step;
            let header_h = (font.line_height * 1.75).max(28.0);
            let md_opts = MarkdownRenderOptions {
                scroll_top: 0.0,
                padding: 8.0,
                scale_factor: 1.0,
                base_dir: None,
                color_theme: self.color_theme.as_ref(),
                monospace_font: None,
                hovered_point: self.hovered_point,
                default_foreground: Some(theme.editor_foreground),
                draw_scrollbar: false,
                clip_to_bounds: true,
            };
            let body_h = if is_active {
                measure_markdown(
                    &step.description_md,
                    (col_w - 16.0).max(80.0),
                    theme,
                    font,
                    &md_opts,
                )
                .max(font.line_height + 12.0)
            } else {
                0.0
            };
            let tile_h = header_h + if is_active { body_h + 6.0 } else { 0.0 };
            let tile_rect = Rect::from_xywh(x, y, col_w, tile_h);
            let header_rect = Rect::from_xywh(x, y, col_w, header_h);
            let is_hovered = self
                .hovered_point
                .is_some_and(|p| header_rect.contains(p));
            let tile_bg = if is_hovered {
                theme.interactive.welcome_tile_hover_bg
            } else {
                theme.interactive.welcome_tile_bg
            };
            let border = if is_active {
                theme.activity_bar_active_border
            } else {
                theme.panel_border
            };
            scene.push_finite_quad(
                Quad::new(tile_rect)
                    .with_background(tile_bg)
                    .with_border(border, 1.0)
                    .with_corner_radius(4.0),
            );

            let check_icon = if step.completed { "$(pass-filled)" } else { "$(circle-large)" };
            let step_label = format!("{} {}", check_icon, step.title);
            let text_y = y + (header_h - font.line_height) * 0.5;
            let _ = push_label_glyph_runs(
                scene,
                &step_label,
                Point::new(x + 10.0, text_y),
                Rect::from_xywh(x + 10.0, y, (col_w - 20.0).max(20.0), header_h),
                font,
                font.font_size,
                theme.editor_foreground,
                is_active,
                false,
                false,
            );
            step_targets.push((header_rect, idx));

            if is_active && body_h > 0.0 {
                let body_rect = Rect::from_xywh(
                    x + 8.0,
                    y + header_h,
                    (col_w - 16.0).max(80.0),
                    body_h,
                );
                let result = render_markdown(
                    &step.description_md,
                    body_rect,
                    theme,
                    font,
                    &md_opts,
                    scene,
                );
                for hit in result.link_hits {
                    if let Some(cmd) = hit.url.strip_prefix("command:") {
                        let cmd_id = cmd.split('?').next().unwrap_or(cmd).trim();
                        if !cmd_id.is_empty() {
                            targets.push((hit.rect, WelcomeAction::Command(cmd_id.to_string())));
                        }
                    }
                }
            }

            y += tile_h + 8.0;
        }
        y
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
        let mut step_targets = Vec::new();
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

        let two_column = width >= 540.0;
        let left_w = if two_column {
            ((width - 36.0) * 0.44).clamp(200.0, 340.0)
        } else {
            width
        };
        let columns_top_y = y;

        for (heading, links) in [("Start", START_LINKS), ("Help", HELP_LINKS)] {
            let rect = line(
                scene,
                heading,
                Point::new(x, y),
                left_w,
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
                    left_w.min(320.0),
                    font,
                    font.font_size,
                    link,
                );
                targets.push((rect, WelcomeAction::Command(command.to_string())));
                y += rect.height();
            }
            y += 16.0;
        }

        // Render Walkthroughs before pushing Recent hit targets so `link_targets().pop()`
        // keeps returning the last Recent entry for callers/tests expecting Recent last.
        if two_column {
            let right_x = x + left_w + 36.0;
            let right_w = (x + width - right_x).max(180.0);
            self.render_walkthrough(
                Point::new(right_x, columns_top_y),
                right_w,
                bounds.max_y() - 16.0,
                theme,
                font,
                scene,
                &mut targets,
                &mut step_targets,
            );
        }

        let rect = line(
            scene,
            "Recent",
            Point::new(x, y),
            left_w,
            font,
            heading_size,
            theme.editor_foreground,
        );
        y += rect.height() + 4.0;
        if self.recent.is_empty() {
            let empty_r = line(
                scene,
                "You have no recent folders.",
                Point::new(x, y),
                left_w,
                font,
                font.font_size,
                theme.chrome.description_fg,
            );
            y += empty_r.height() + 12.0;
        }
        let mut recent_targets = Vec::new();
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
                left_w,
                font,
                font.font_size,
                link,
            );
            recent_targets.push((rect, WelcomeAction::OpenRecent(path.clone())));
            y += rect.height();
        }

        if !two_column {
            y += 16.0;
            self.render_walkthrough(
                Point::new(x, y),
                width,
                bounds.max_y() - 16.0,
                theme,
                font,
                scene,
                &mut targets,
                &mut step_targets,
            );
        }

        targets.extend(recent_targets);

        scene.pop_clip();
        *self.hit_targets.write() = targets;
        *self.step_targets.write() = step_targets;
    }

    fn handle_event(&mut self, event: &InputEvent, bounds: Rect) -> EventResult {
        match event {
            InputEvent::MouseMove(mouse) => {
                self.hovered_point = bounds.contains(mouse.position).then_some(mouse.position);
                EventResult::Ignored
            }
            InputEvent::MouseDown(mouse) => {
                if mouse.button != MouseButton::Left || !bounds.contains(mouse.position) {
                    return EventResult::Ignored;
                }
                if let Some(wt_idx) = self
                    .walkthrough_targets
                    .read()
                    .iter()
                    .find(|(rect, _)| rect.contains(mouse.position))
                    .map(|(_, idx)| *idx)
                {
                    self.active_walkthrough_index = wt_idx;
                    self.active_step = 0;
                    return EventResult::Consumed;
                }
                if let Some(step_idx) = self
                    .step_targets
                    .read()
                    .iter()
                    .find(|(rect, _)| rect.contains(mouse.position))
                    .map(|(_, idx)| *idx)
                {
                    self.active_step = step_idx;
                    return EventResult::Consumed;
                }
                let action = self
                    .hit_targets
                    .read()
                    .iter()
                    .find(|(rect, _)| rect.contains(mouse.position))
                    .map(|(_, action)| action.clone());
                match action {
                    Some(action) => {
                        if let WelcomeAction::Command(cmd) = &action {
                            let active_wt = if self.active_walkthrough_index == 0 {
                                &mut self.walkthrough
                            } else {
                                self.contributed_walkthroughs
                                    .get_mut(self.active_walkthrough_index - 1)
                                    .unwrap_or(&mut self.walkthrough)
                            };
                            if let Some(step) = active_wt.steps.get_mut(self.active_step) {
                                if step.description_md.contains(cmd.as_str()) {
                                    step.completed = true;
                                }
                            }
                        }
                        self.last_action = Some(action);
                        EventResult::Consumed
                    }
                    None => EventResult::Ignored,
                }
            }
            _ => EventResult::Ignored,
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

    #[test]
    fn test_welcome_walkthrough_renders_rich_markdown_and_dispatches_command_links() {
        let mut view = WelcomeView::new(Vec::new());
        let bounds = Rect::from_xywh(0.0, 0.0, 960.0, 720.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_ui();

        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);

        assert!(scene.contains_text("Walkthroughs"));
        assert!(scene.contains_text("Get Started with RustCode"));
        assert!(scene.contains_text("Color Themes"));
        assert!(scene
            .glyph_runs()
            .iter()
            .any(|r| r.text.contains("Themes") && r.bold));

        // Clicking a walkthrough Markdown command link dispatches that command and marks the step complete.
        let icon_theme_rect = view
            .link_targets()
            .into_iter()
            .find_map(|(rect, act)| match act {
                WelcomeAction::Command(cmd) if cmd == "workbench.action.selectIconTheme" => {
                    Some(rect)
                }
                _ => None,
            })
            .expect("walkthrough should expose clickable selectIconTheme link");
        let click_pt = Point::new(icon_theme_rect.min_x() + 2.0, icon_theme_rect.min_y() + 2.0);
        assert_eq!(view.cursor_shape_at(click_pt), CursorShape::Pointer);
        assert_eq!(
            view.handle_event(
                &InputEvent::MouseDown(MouseEvent::new(click_pt, MouseButton::Left)),
                bounds
            ),
            EventResult::Consumed
        );
        assert_eq!(
            view.take_last_action(),
            Some(WelcomeAction::Command(
                "workbench.action.selectIconTheme".to_string()
            ))
        );
        assert!(view.walkthrough.steps[0].completed);

        // Clicking step 2 header switches active step and renders its rich Markdown code block.
        let step2_rect = view
            .step_targets
            .read()
            .iter()
            .find(|(_, idx)| *idx == 2)
            .map(|(r, _)| *r)
            .expect("expected step 2 header target");
        assert_eq!(
            view.handle_event(
                &InputEvent::MouseDown(MouseEvent::new(
                    Point::new(step2_rect.min_x() + 4.0, step2_rect.min_y() + 4.0),
                    MouseButton::Left
                )),
                bounds
            ),
            EventResult::Consumed
        );
        assert_eq!(view.active_step, 2);
        let mut scene2 = Scene::new();
        view.render(bounds, &theme, &font, &mut scene2);
        assert!(scene2.contains_text("Welcome to RustCode"));
    }
}
