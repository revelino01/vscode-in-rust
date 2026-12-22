//! Check box drawing shared by views that show VS Code's `Checkbox` widget (Settings,
//! Breakpoints).

use rustcode_platform::render::{
    measure_label_width, push_label_glyph_runs, FontMetrics, Point, Quad, Rect, Scene,
    WorkbenchThemeStyles,
};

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
    let check_size = (rect.height() - 2.0).max(8.0);
    let check_w = measure_label_width("$(check)", font, check_size);
    let check_x = rect.min_x() + ((rect.width() - check_w) * 0.5).max(0.0);
    let line_h = font.line_height * check_size / font.font_size.max(1.0);
    let check_y = rect.min_y() + ((rect.height() - line_h) * 0.5);
    let _ = push_label_glyph_runs(
        scene,
        "$(check)",
        Point::new(check_x, check_y),
        rect,
        font,
        check_size,
        theme.sidebar_fg,
        false,
        false,
        false,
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
}
