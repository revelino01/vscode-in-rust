//! Section headers ("pane headers") and count badges shared by every side bar view, so that
//! Explorer, Source Control, Run and Debug, Extensions and the rest look the same.

use rustcode_platform::render::{
    push_label_glyph_runs, Edges, FontMetrics, GlyphRun, Point, Quad, Rect, Rgba, Scene,
    WorkbenchThemeStyles,
};

const BADGE_H: f32 = 16.0;
/// Space a header keeps free on its right for the badge or actions.
const RIGHT_PAD: f32 = 8.0;

fn badge_font_size(font: &FontMetrics) -> f32 {
    (font.font_size * 0.8).max(9.0)
}

/// Width of the badge [`push_count_badge`] draws for `count`.
pub fn badge_width(count: usize, font: &FontMetrics) -> f32 {
    (font.text_width_sized(&count.to_string(), badge_font_size(font)) + 8.0).max(BADGE_H)
}

/// Draw VS Code's round count badge, ending at `right` and centred on `center_y`.
pub fn push_count_badge(
    scene: &mut Scene,
    count: usize,
    right: f32,
    center_y: f32,
    theme: &WorkbenchThemeStyles,
    font: &FontMetrics,
) {
    let w = badge_width(count, font);
    let size = badge_font_size(font);
    let rect = Rect::from_xywh(right - w, center_y - BADGE_H * 0.5, w, BADGE_H);
    let text = count.to_string();
    let text_w = font.text_width_sized(&text, size);
    scene.push_finite_quad(
        Quad::new(rect)
            .with_background(theme.chrome.badge_bg)
            .with_corner_radius(BADGE_H * 0.5),
    );
    scene.push_finite_text(
        GlyphRun::new(
            text,
            Point::new(rect.min_x() + (w - text_w) * 0.5, rect.min_y()),
            rect,
            theme.chrome.badge_fg,
            size,
        )
        .with_font_metrics(&font.clone().with_line_height(BADGE_H)),
    );
}

/// Draw the expand/collapse arrow of a tree row, centred in `rect`.
pub fn push_twistie(scene: &mut Scene, rect: Rect, expanded: bool, color: Rgba, font: &FontMetrics) {
    let size = font.font_size.max(10.0);
    let icon = if expanded {
        "$(chevron-down)"
    } else {
        "$(chevron-right)"
    };
    let _ = push_label_glyph_runs(
        scene,
        icon,
        Point::new(
            rect.min_x() + ((rect.width() - size) * 0.5).max(0.0),
            rect.min_y() + ((rect.height() - font.line_height) * 0.5).max(0.0),
        ),
        rect,
        font,
        size,
        color,
        false,
        false,
        false,
    );
}

/// Draw a collapsible section header: chevron, bold title and an optional count badge.
///
/// The Modern UI keeps the title's casing and separates sections with a line inset from the
/// side bar edges; the classic look uses upper case on `sideBarSectionHeader.background`.
/// `first` leaves the line out above the topmost section.
#[allow(clippy::too_many_arguments)]
pub fn push_section_header(
    scene: &mut Scene,
    rect: Rect,
    collapsed: bool,
    first: bool,
    title: &str,
    count: Option<usize>,
    theme: &WorkbenchThemeStyles,
    font: &FontMetrics,
) {
    if theme.modern.enabled {
        let inset = 4.0;
        if !first {
            scene.push_finite_quad(
                Quad::new(Rect::from_xywh(
                    rect.min_x() + inset,
                    rect.min_y(),
                    (rect.width() - inset * 2.0).max(0.0),
                    1.0,
                ))
                .with_background(theme.chrome.side_section_border),
            );
        }
    } else {
        scene.push_finite_quad(
            Quad::new(rect)
                .with_background(theme.chrome.side_section_bg)
                .with_border_edges(
                    theme.chrome.side_section_border,
                    Edges::new(1.0, 0.0, 0.0, 0.0),
                ),
        );
    }
    let chevron = if collapsed {
        "$(chevron-right)"
    } else {
        "$(chevron-down)"
    };
    let badge = count.filter(|n| *n > 0);
    let reserve = badge.map_or(RIGHT_PAD, |n| badge_width(n, font) + RIGHT_PAD * 2.0);
    let scale = if theme.modern.enabled { 0.92 } else { 0.82 };
    let text_y = rect.min_y() + ((rect.height() - font.line_height) * 0.5).max(0.0);
    let clip = Rect::from_xywh(
        rect.min_x() + 8.0,
        rect.min_y(),
        (rect.width() - 8.0 - reserve).max(0.0),
        rect.height(),
    );
    let _ = push_label_glyph_runs(
        scene,
        &format!("{chevron} {}", theme.modern.header_case(title)),
        Point::new(rect.min_x() + 8.0, text_y),
        clip,
        font,
        (font.font_size * scale).max(10.0),
        theme.chrome.side_section_fg,
        true,
        false,
        false,
    );
    if let Some(n) = badge {
        push_count_badge(
            scene,
            n,
            rect.max_x() - RIGHT_PAD,
            rect.min_y() + rect.height() * 0.5,
            theme,
            font,
        );
    }
}

/// Split `text` at spaces into lines no wider than `width`.
pub fn wrap_words(text: &str, width: f32, font: &FontMetrics, font_size: f32) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for word in text.split_whitespace() {
        if let Some(line) = lines.last_mut() {
            let joined = format!("{line} {word}");
            if font.text_width_sized(&joined, font_size) <= width {
                *line = joined;
                continue;
            }
        }
        lines.push(word.to_string());
    }
    lines
}

/// A full-width button of a view's welcome content.
pub fn push_welcome_button(
    scene: &mut Scene,
    rect: Rect,
    label: &str,
    theme: &WorkbenchThemeStyles,
    font: &FontMetrics,
) {
    scene.push_finite_quad(
        Quad::new(rect)
            .with_background(theme.widgets.button_bg)
            .with_corner_radius(if theme.modern.enabled { 4.0 } else { 2.0 }),
    );
    let label = crate::editor_area::truncate_plain_text_to_width(
        label,
        (rect.width() - 12.0).max(0.0),
        font,
        font.font_size,
    );
    let w = font.text_width_sized(&label, font.font_size);
    scene.push_finite_text(
        GlyphRun::new(
            label,
            Point::new(rect.min_x() + ((rect.width() - w) * 0.5).max(0.0), rect.min_y()),
            rect,
            theme.chrome.button_fg,
            font.font_size,
        )
        .with_font_metrics(&font.clone().with_line_height(rect.height())),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustcode_platform::render::WorkbenchThemeStyles;

    fn header(theme: &WorkbenchThemeStyles) -> Scene {
        let mut scene = Scene::new();
        push_section_header(
            &mut scene,
            Rect::from_xywh(0.0, 0.0, 240.0, 24.0),
            false,
            false,
            "Open Editors",
            Some(28),
            theme,
            &FontMetrics::default_monospace(),
        );
        scene
    }

    #[test]
    fn section_title_casing_follows_the_modern_ui_settings() {
        let mut theme = WorkbenchThemeStyles::dark_default();
        assert!(header(&theme).contains_text("OPEN EDITORS"));
        theme.modern.enabled = true;
        assert!(header(&theme).contains_text("Open Editors"));
        theme.modern.uppercase_headers = true;
        assert!(header(&theme).contains_text("OPEN EDITORS"));
    }

    #[test]
    fn section_count_is_a_badge_not_part_of_the_title() {
        let scene = header(&WorkbenchThemeStyles::dark_default());
        assert!(scene.glyph_runs().iter().any(|run| run.text == "28"));
        assert!(!scene.contains_text("(28)"));
    }
}
