//! Check box drawing shared by views that show VS Code's `Checkbox` widget (Settings,
//! Breakpoints).

use rustcode_platform::render::{FontMetrics, Quad, Rect, Scene, WorkbenchThemeStyles};

/// Side of a check box in logical pixels at a given font size (18px at the default 13px).
pub(crate) fn checkbox_size(font: &FontMetrics) -> f32 {
    (font.font_size + 5.0).max(12.0)
}

/// Draw a check box in `rect`: the `checkbox.background` / `checkbox.border` square, with the
/// `check` codicon inside when `checked`.
pub(crate) fn push_checkbox(
    scene: &mut Scene,
    rect: Rect,
    checked: bool,
    theme: &WorkbenchThemeStyles,
    font: &FontMetrics,
) {
    if !rect.is_finite_positive() || rect.width() <= 2.0 || rect.height() <= 2.0 {
        return;
    }
    scene.push_finite_quad(
        Quad::new(rect)
            .with_background(theme.chrome.checkbox_bg)
            .with_border(theme.chrome.checkbox_border, 1.0)
            .with_corner_radius(3.0),
    );
    if !checked {
        return;
    }
    // The check sits in a line box exactly as tall as the box, so it is centred on the box's
    // real pixel centre instead of hanging from the text baseline.
    let check_size = (rect.height() - 2.0).max(8.0);
    crate::hover::push_centered_codicon(
        scene,
        "$(check)",
        rect,
        check_size,
        theme.sidebar_fg,
        font,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustcode_platform::render::codicon;

    #[test]
    fn checked_box_draws_the_check_icon_and_no_text_brackets() {
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();
        let check = codicon("check").unwrap().to_string();

        let mut scene = Scene::new();
        push_checkbox(&mut scene, Rect::from_xywh(0.0, 0.0, 18.0, 18.0), true, &theme, &font);
        assert!(scene.glyph_runs().iter().any(|r| r.text.contains(&check)));

        let mut scene = Scene::new();
        push_checkbox(&mut scene, Rect::from_xywh(0.0, 0.0, 18.0, 18.0), false, &theme, &font);
        assert!(!scene.glyph_runs().iter().any(|r| r.text.contains(&check)));
        assert!(!scene.glyph_runs().iter().any(|r| r.text.contains('[')));
    }

    /// Hand-test note P8: the tick is centred in its box and does not poke out of the top.
    #[test]
    fn check_is_centred_inside_the_box() {
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_ui();
        let check = codicon("check").unwrap().to_string();
        let rect = Rect::from_xywh(10.0, 40.0, 18.0, 18.0);
        let mut scene = Scene::new();
        push_checkbox(&mut scene, rect, true, &theme, &font);
        let run = scene
            .glyph_runs()
            .into_iter()
            .find(|r| r.text.contains(&check))
            .cloned()
            .expect("check");
        assert!(run.origin.y >= rect.min_y() - 0.01);
        let line_h = run.line_height.expect("line box");
        assert!((run.origin.y + line_h * 0.5 - (rect.min_y() + rect.height() * 0.5)).abs() < 0.51);
    }
}
