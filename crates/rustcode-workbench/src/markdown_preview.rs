//! Native GPU Rich Markdown Preview & Release Notes editor view.
//!
//! Powered by the shared [`rustcode_platform::render::render_markdown`] engine,
//! supporting wrapped headings/paragraphs, inline emphasis/code/strikethrough,
//! clickable links (`https://`, `command:...`), syntax-highlighted fenced code blocks,
//! GFM tables, blockquotes, nested lists, inline SVG/PNG images, and vertical scrolling.

use parking_lot::RwLock;
use rustcode_platform::render::{
    render_markdown, CursorShape, EventResult, FontMetrics, InputEvent, KeyCode,
    MarkdownRenderOptions, MarkdownSurfaceState, MouseButton, Point, Quad, Rect, Scene, View,
    WorkbenchThemeStyles,
};
use rustcode_platform::theme::ColorTheme;
use std::path::PathBuf;

pub const RELEASE_NOTES_URI: &str = "rustcode://release-notes";
pub const MARKDOWN_PREVIEW_SCHEME: &str = "markdown-preview:";

/// Returns `true` when `uri` should open inside [`MarkdownPreviewView`].
pub fn is_markdown_preview_uri(uri: &str) -> bool {
    uri == RELEASE_NOTES_URI || uri.starts_with(MARKDOWN_PREVIEW_SCHEME)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MarkdownPreviewAction {
    OpenUrl(String),
}

#[derive(Debug)]
pub struct MarkdownPreviewView {
    pub uri: String,
    pub title: String,
    pub markdown: String,
    pub base_dir: Option<PathBuf>,
    pub color_theme: Option<ColorTheme>,
    pub surface: RwLock<MarkdownSurfaceState>,
    pub last_action: Option<MarkdownPreviewAction>,
}

impl MarkdownPreviewView {
    pub fn new(
        uri: impl Into<String>,
        title: impl Into<String>,
        markdown: impl Into<String>,
    ) -> Self {
        Self {
            uri: uri.into(),
            title: title.into(),
            markdown: markdown.into(),
            base_dir: None,
            color_theme: None,
            surface: RwLock::new(MarkdownSurfaceState::default()),
            last_action: None,
        }
    }

    pub fn with_base_dir(mut self, base_dir: Option<PathBuf>) -> Self {
        self.base_dir = base_dir;
        self
    }

    pub fn with_color_theme(mut self, color_theme: Option<ColorTheme>) -> Self {
        self.color_theme = color_theme;
        self
    }

    pub fn set_markdown(&mut self, markdown: impl Into<String>) {
        self.markdown = markdown.into();
    }

    pub fn set_theme(&mut self, theme: ColorTheme) {
        self.color_theme = Some(theme);
    }

    pub fn take_last_action(&mut self) -> Option<MarkdownPreviewAction> {
        self.last_action.take()
    }

    pub fn cursor_shape_at(&self, pos: Point) -> CursorShape {
        self.surface.read().cursor_shape_at(pos)
    }
}

impl View for MarkdownPreviewView {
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
        scene.push_finite_quad(Quad::new(bounds).with_background(theme.editor_background));

        let (scroll_top, hovered_point) = {
            let s = self.surface.read();
            (s.scroll_top, s.hovered_point)
        };
        let opts = MarkdownRenderOptions {
            scroll_top,
            padding: 24.0,
            scale_factor: 1.0,
            base_dir: self.base_dir.as_deref(),
            color_theme: self.color_theme.as_ref(),
            monospace_font: None,
            hovered_point,
            default_foreground: Some(theme.editor_foreground),
            draw_scrollbar: true,
            clip_to_bounds: true,
            remote_images: None,
        };
        let result = render_markdown(&self.markdown, bounds, theme, font, &opts, scene);
        self.surface.write().record_render(bounds, result);
    }

    fn handle_event(&mut self, event: &InputEvent, bounds: Rect) -> EventResult {
        if !bounds.is_finite_positive() {
            return EventResult::Ignored;
        }
        match event {
            InputEvent::MouseMove(mouse) => {
                self.surface.write().hovered_point =
                    bounds.contains(mouse.position).then_some(mouse.position);
                EventResult::Ignored
            }
            InputEvent::MouseDown(mouse) => {
                if mouse.button != MouseButton::Left || !bounds.contains(mouse.position) {
                    return EventResult::Ignored;
                }
                let hit_url = self
                    .surface
                    .read()
                    .link_at(mouse.position)
                    .map(|hit| hit.url.clone());
                if let Some(url) = hit_url {
                    self.last_action = Some(MarkdownPreviewAction::OpenUrl(url));
                }
                EventResult::Consumed
            }
            InputEvent::ScrollWheel(scroll) => {
                if !bounds.contains(scroll.position) || !scroll.delta_y.is_finite() {
                    return EventResult::Ignored;
                }
                self.surface.write().scroll_by(-scroll.delta_y);
                EventResult::Consumed
            }
            InputEvent::KeyDown(key) => {
                let page = (bounds.height() * 0.85).max(80.0);
                let mut surface = self.surface.write();
                match key.key {
                    KeyCode::PageDown => {
                        surface.scroll_by(page);
                        EventResult::Consumed
                    }
                    KeyCode::PageUp => {
                        surface.scroll_by(-page);
                        EventResult::Consumed
                    }
                    KeyCode::Home => {
                        surface.scroll_top = 0.0;
                        EventResult::Consumed
                    }
                    KeyCode::End => {
                        surface.scroll_top = surface.last_result.max_scroll.max(0.0);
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
    use rustcode_platform::render::{MouseEvent, ScrollEvent};
    use rustcode_platform::theme::ThemeService;

    #[test]
    fn test_markdown_preview_renders_release_notes_tables_code_scroll_and_links() {
        let mut md = String::from(concat!(
            "# RustCode Release Notes\n\n",
            "Highlights include **SVG icons**, *semantic themes*, ~~legacy stub~~, and ",
            "[Open Settings](command:workbench.action.openSettings).\n\n",
            "| Area | Status |\n",
            "| :--- | ---: |\n",
            "| Icons | Complete |\n",
            "| Markdown | Complete |\n\n",
            "> Powered by the shared GPU Markdown renderer.\n\n",
            "```rust\nfn release() -> &'static str { \"ok\" }\n```\n\n"
        ));
        for i in 0..25 {
            md.push_str(&format!("- Release item {} with enough detail to scroll\n", i));
        }

        let mut view = MarkdownPreviewView::new(RELEASE_NOTES_URI, "Release Notes", md)
            .with_color_theme(Some(ThemeService::new().current().clone()));
        let bounds = Rect::from_xywh(0.0, 0.0, 720.0, 320.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_ui();

        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);

        assert!(scene.contains_text("RustCode Release Notes"));
        assert!(scene.contains_text("SVG icons"));
        assert!(scene.glyph_runs().iter().any(|r| r.text.contains("SVG") && r.bold));
        assert!(scene.glyph_runs().iter().any(|r| r.text.contains("legacy") && r.strikethrough));
        assert!(scene.contains_text("Area"));
        assert!(scene.contains_text("Complete"));

        // Clickable link hit-testing and pointer cursor.
        let link_hit = view
            .surface
            .read()
            .last_result
            .link_hits
            .iter()
            .find(|h| h.url == "command:workbench.action.openSettings")
            .cloned()
            .expect("expected clickable command link");
        let pt = Point::new(link_hit.rect.min_x() + 2.0, link_hit.rect.min_y() + 2.0);
        assert_eq!(view.cursor_shape_at(pt), CursorShape::Pointer);
        assert_eq!(
            view.handle_event(
                &InputEvent::MouseDown(MouseEvent::new(pt, MouseButton::Left)),
                bounds
            ),
            EventResult::Consumed
        );
        assert_eq!(
            view.take_last_action(),
            Some(MarkdownPreviewAction::OpenUrl(
                "command:workbench.action.openSettings".to_string()
            ))
        );

        // Scrolling advances scroll_top when content exceeds viewport.
        assert!(view.surface.read().last_result.max_scroll > 0.0);
        assert_eq!(
            view.handle_event(
                &InputEvent::ScrollWheel(ScrollEvent::new(Point::new(100.0, 100.0), 0.0, -120.0)),
                bounds
            ),
            EventResult::Consumed
        );
        assert!(view.surface.read().scroll_top > 0.0);
    }
}
