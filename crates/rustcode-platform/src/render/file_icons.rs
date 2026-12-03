//! File icons in lists, tabs and breadcrumbs (`workbench.iconTheme`, default `vs-seti`).

use crate::render::codicons::SETI_FONT_FAMILY;
use crate::render::color::Rgba;
use crate::render::geometry::{Point, Rect};
use crate::render::scene::{GlyphRun, Scene};
use crate::theme::IconTheme;
use std::sync::{Arc, OnceLock};

/// Horizontal space taken by a file icon, including the gap before the label.
pub const FILE_ICON_ADVANCE: f32 = 20.0;

fn builtin_seti() -> Arc<IconTheme> {
    static SETI: OnceLock<Arc<IconTheme>> = OnceLock::new();
    SETI.get_or_init(|| Arc::new(IconTheme::builtin_seti()))
        .clone()
}

/// The icon theme a view draws with. Only font icons of the bundled `seti` font are drawn;
/// image based icon themes show no icon.
#[derive(Debug, Clone)]
pub struct FileIcons {
    theme: Option<Arc<IconTheme>>,
    light: bool,
}

impl Default for FileIcons {
    fn default() -> Self {
        Self {
            theme: Some(builtin_seti()),
            light: false,
        }
    }
}

impl FileIcons {
    /// Icons for the configured `workbench.iconTheme`; `None` (setting `null`) disables them.
    pub fn for_theme(id: Option<&str>, light: bool) -> Self {
        Self {
            theme: id.filter(|id| *id == "vs-seti").map(|_| builtin_seti()),
            light,
        }
    }

    pub fn enabled(&self) -> bool {
        self.theme.is_some()
    }

    /// Glyph and colour for `file_name`.
    pub fn resolve(&self, file_name: &str) -> Option<(char, Option<Rgba>)> {
        let theme = self.theme.as_deref()?;
        let (id, def) = theme.resolve_file(file_name, None)?;
        let light_def = if self.light {
            theme.icon_definitions.get(&format!("{id}_light"))
        } else {
            None
        };
        let def = light_def.or(def)?;
        let color = def.font_color.as_deref().and_then(Rgba::from_hex);
        Some((def.glyph()?, color))
    }

    /// Draw the icon for `file_name` with its box starting at `origin`. Returns the advance
    /// (`FILE_ICON_ADVANCE`, or `0.0` when nothing was drawn).
    pub fn push(
        &self,
        scene: &mut Scene,
        file_name: &str,
        origin: Point,
        row_height: f32,
        font_size: f32,
        fallback: Rgba,
    ) -> f32 {
        let Some((glyph, color)) = self.resolve(file_name) else {
            return 0.0;
        };
        let size = font_size * 1.3;
        if !origin.x.is_finite() || !origin.y.is_finite() || !size.is_finite() || size <= 0.0 {
            return 0.0;
        }
        let rect = Rect::from_xywh(origin.x, origin.y, FILE_ICON_ADVANCE, row_height.max(1.0));
        scene.push_finite_text(
            GlyphRun::new(
                glyph.to_string(),
                origin,
                rect,
                color.unwrap_or(fallback),
                size,
            )
            .with_font_family(SETI_FONT_FAMILY),
        );
        FILE_ICON_ADVANCE
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_file_icons_draw_seti_glyph_and_can_be_disabled() {
        let icons = FileIcons::default();
        let mut scene = Scene::new();
        let advance = icons.push(
            &mut scene,
            "main.rs",
            Point::new(0.0, 0.0),
            22.0,
            13.0,
            Rgba::new(1.0, 1.0, 1.0, 1.0),
        );
        assert_eq!(advance, FILE_ICON_ADVANCE);
        assert_eq!(scene.glyph_runs()[0].font_family, SETI_FONT_FAMILY);

        assert!(!FileIcons::for_theme(None, false).enabled());
        assert!(FileIcons::for_theme(Some("vs-seti"), true).resolve("a.json").is_some());
    }
}
