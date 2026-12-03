//! Maps VS Code `ColorTheme` colors into strongly typed `WorkbenchThemeStyles` with GPUI `Rgba`.

use crate::render::color::Rgba;
use crate::render::event::ImeComposition;
use crate::render::font::FontMetrics;
use crate::render::geometry::{Edges, Point, Rect};
use crate::render::scene::{GlyphRun, Quad, Scene};
use crate::theme::ColorTheme;
use serde::{Deserialize, Serialize};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkbenchThemeStyles {
    // Editor styles
    pub editor_background: Rgba,
    pub editor_foreground: Rgba,
    pub editor_line_number: Rgba,
    pub editor_line_number_active: Rgba,
    pub editor_cursor: Rgba,
    pub editor_selection: Rgba,
    pub editor_current_line: Rgba,
    pub editor_gutter_background: Rgba,
    pub editor_gutter_border: Rgba,
    pub editor_error_foreground: Rgba,
    pub editor_warning_foreground: Rgba,
    pub editor_info_foreground: Rgba,
    pub editor_hint_foreground: Rgba,

    // Activity bar styles
    pub activity_bar_bg: Rgba,
    pub activity_bar_fg: Rgba,
    pub activity_bar_inactive_fg: Rgba,
    pub activity_bar_active_border: Rgba,
    pub activity_bar_badge_bg: Rgba,
    pub activity_bar_badge_fg: Rgba,

    // Sidebar styles
    pub sidebar_bg: Rgba,
    pub sidebar_fg: Rgba,
    pub sidebar_border: Rgba,
    pub sidebar_header_fg: Rgba,

    // Status bar styles
    pub statusbar_bg: Rgba,
    pub statusbar_fg: Rgba,
    pub statusbar_item_hover_bg: Rgba,

    // Tabs styles
    pub tab_active_bg: Rgba,
    pub tab_active_fg: Rgba,
    pub tab_inactive_bg: Rgba,
    pub tab_inactive_fg: Rgba,
    pub tab_border: Rgba,

    // Command palette styles
    pub command_palette_bg: Rgba,
    pub command_palette_fg: Rgba,
    pub command_palette_border: Rgba,
    pub command_palette_selected_bg: Rgba,

    // List and general UI styles
    pub list_hover_bg: Rgba,
    pub list_active_selection_bg: Rgba,
    pub panel_bg: Rgba,
    pub panel_border: Rgba,
    pub sash_hover: Rgba,

    // Minimap & Breadcrumb styles
    pub minimap_background: Rgba,
    pub minimap_slider_bg: Rgba,
    pub minimap_slider_hover_bg: Rgba,
    pub breadcrumb_bg: Rgba,
    pub breadcrumb_fg: Rgba,
    pub breadcrumb_focus_fg: Rgba,

    // Accessibility / High Contrast border & focus tokens
    #[serde(default)]
    pub activity_bar_border: Rgba,
    #[serde(default)]
    pub statusbar_border: Option<Rgba>,
    #[serde(default)]
    pub titlebar_border: Option<Rgba>,
    #[serde(default)]
    pub focus_border: Rgba,
    #[serde(default)]
    pub contrast_border: Option<Rgba>,
    #[serde(default)]
    pub contrast_active_border: Option<Rgba>,
}

impl Default for WorkbenchThemeStyles {
    fn default() -> Self {
        Self::dark_default()
    }
}

impl WorkbenchThemeStyles {
    pub fn dark_default() -> Self {
        Self {
            editor_background: Rgba::from_hex("#1e1e1e").unwrap(),
            editor_foreground: Rgba::from_hex("#d4d4d4").unwrap(),
            editor_line_number: Rgba::from_hex("#858585").unwrap(),
            editor_line_number_active: Rgba::from_hex("#c6c6c6").unwrap(),
            editor_cursor: Rgba::from_hex("#aeafad").unwrap(),
            editor_selection: Rgba::from_hex("#264f78").unwrap(),
            editor_current_line: Rgba::from_hex("#282828").unwrap(),
            editor_gutter_background: Rgba::from_hex("#1e1e1e").unwrap(),
            editor_gutter_border: Rgba::from_hex("#2d2d2d").unwrap(),
            editor_error_foreground: Rgba::from_hex("#f14c4c").unwrap(),
            editor_warning_foreground: Rgba::from_hex("#cca700").unwrap(),
            editor_info_foreground: Rgba::from_hex("#3794ff").unwrap(),
            editor_hint_foreground: Rgba::from_hex("#6c6c6c").unwrap(),

            activity_bar_bg: Rgba::from_hex("#333333").unwrap(),
            activity_bar_fg: Rgba::from_hex("#ffffff").unwrap(),
            activity_bar_inactive_fg: Rgba::from_hex("#888888").unwrap(),
            activity_bar_active_border: Rgba::from_hex("#007acc").unwrap(),
            activity_bar_badge_bg: Rgba::from_hex("#007acc").unwrap(),
            activity_bar_badge_fg: Rgba::from_hex("#ffffff").unwrap(),

            sidebar_bg: Rgba::from_hex("#252526").unwrap(),
            sidebar_fg: Rgba::from_hex("#cccccc").unwrap(),
            sidebar_border: Rgba::from_hex("#333333").unwrap(),
            sidebar_header_fg: Rgba::from_hex("#bbbbbb").unwrap(),

            statusbar_bg: Rgba::from_hex("#007acc").unwrap(),
            statusbar_fg: Rgba::from_hex("#ffffff").unwrap(),
            statusbar_item_hover_bg: Rgba::from_hex("#ffffff1f").unwrap(),

            tab_active_bg: Rgba::from_hex("#1e1e1e").unwrap(),
            tab_active_fg: Rgba::from_hex("#ffffff").unwrap(),
            tab_inactive_bg: Rgba::from_hex("#2d2d2d").unwrap(),
            tab_inactive_fg: Rgba::from_hex("#969696").unwrap(),
            tab_border: Rgba::from_hex("#252526").unwrap(),

            command_palette_bg: Rgba::from_hex("#252526").unwrap(),
            command_palette_fg: Rgba::from_hex("#cccccc").unwrap(),
            command_palette_border: Rgba::from_hex("#454545").unwrap(),
            command_palette_selected_bg: Rgba::from_hex("#094771").unwrap(),

            list_hover_bg: Rgba::from_hex("#2a2d2e").unwrap(),
            list_active_selection_bg: Rgba::from_hex("#094771").unwrap(),
            panel_bg: Rgba::from_hex("#1e1e1e").unwrap(),
            panel_border: Rgba::from_hex("#333333").unwrap(),
            sash_hover: Rgba::from_hex("#007acc").unwrap(),

            minimap_background: Rgba::from_hex("#1e1e1e").unwrap(),
            minimap_slider_bg: Rgba::from_hex("#79797933").unwrap(),
            minimap_slider_hover_bg: Rgba::from_hex("#64646459").unwrap(),
            breadcrumb_bg: Rgba::from_hex("#1e1e1e").unwrap(),
            breadcrumb_fg: Rgba::from_hex("#a9a9a9").unwrap(),
            breadcrumb_focus_fg: Rgba::from_hex("#e0e0e0").unwrap(),

            activity_bar_border: Rgba::from_hex("#252526").unwrap(),
            statusbar_border: None,
            titlebar_border: None,
            focus_border: Rgba::from_hex("#007fd4").unwrap(),
            contrast_border: None,
            contrast_active_border: None,
        }
    }

    /// VS Code light-theme defaults for tokens a light theme leaves unset.
    pub fn light_default() -> Self {
        Self {
            editor_background: Rgba::from_hex("#ffffff").unwrap(),
            editor_foreground: Rgba::from_hex("#000000").unwrap(),
            editor_line_number: Rgba::from_hex("#237893").unwrap(),
            editor_line_number_active: Rgba::from_hex("#0b216f").unwrap(),
            editor_cursor: Rgba::from_hex("#000000").unwrap(),
            editor_selection: Rgba::from_hex("#add6ff").unwrap(),
            editor_current_line: Rgba::from_hex("#f5f5f5").unwrap(),
            editor_gutter_background: Rgba::from_hex("#ffffff").unwrap(),
            editor_gutter_border: Rgba::from_hex("#e7e7e7").unwrap(),
            editor_error_foreground: Rgba::from_hex("#e51400").unwrap(),
            editor_warning_foreground: Rgba::from_hex("#bf8803").unwrap(),
            editor_info_foreground: Rgba::from_hex("#1a85ff").unwrap(),
            editor_hint_foreground: Rgba::from_hex("#6c6c6c").unwrap(),
            activity_bar_bg: Rgba::from_hex("#f8f8f8").unwrap(),
            activity_bar_fg: Rgba::from_hex("#1f1f1f").unwrap(),
            activity_bar_inactive_fg: Rgba::from_hex("#616161").unwrap(),
            activity_bar_active_border: Rgba::from_hex("#005fb8").unwrap(),
            activity_bar_badge_bg: Rgba::from_hex("#005fb8").unwrap(),
            activity_bar_badge_fg: Rgba::from_hex("#ffffff").unwrap(),
            sidebar_bg: Rgba::from_hex("#f8f8f8").unwrap(),
            sidebar_fg: Rgba::from_hex("#3b3b3b").unwrap(),
            sidebar_border: Rgba::from_hex("#e5e5e5").unwrap(),
            sidebar_header_fg: Rgba::from_hex("#3b3b3b").unwrap(),
            statusbar_bg: Rgba::from_hex("#f8f8f8").unwrap(),
            statusbar_fg: Rgba::from_hex("#3b3b3b").unwrap(),
            statusbar_item_hover_bg: Rgba::from_hex("#1f1f1f11").unwrap(),
            tab_active_bg: Rgba::from_hex("#ffffff").unwrap(),
            tab_active_fg: Rgba::from_hex("#3b3b3b").unwrap(),
            tab_inactive_bg: Rgba::from_hex("#f8f8f8").unwrap(),
            tab_inactive_fg: Rgba::from_hex("#868686").unwrap(),
            tab_border: Rgba::from_hex("#e5e5e5").unwrap(),
            command_palette_bg: Rgba::from_hex("#f8f8f8").unwrap(),
            command_palette_fg: Rgba::from_hex("#3b3b3b").unwrap(),
            command_palette_border: Rgba::from_hex("#cecece").unwrap(),
            command_palette_selected_bg: Rgba::from_hex("#e8e8e8").unwrap(),
            list_hover_bg: Rgba::from_hex("#f2f2f2").unwrap(),
            list_active_selection_bg: Rgba::from_hex("#e8e8e8").unwrap(),
            panel_bg: Rgba::from_hex("#f8f8f8").unwrap(),
            panel_border: Rgba::from_hex("#e5e5e5").unwrap(),
            sash_hover: Rgba::from_hex("#005fb8").unwrap(),
            minimap_background: Rgba::from_hex("#ffffff").unwrap(),
            minimap_slider_bg: Rgba::from_hex("#64646466").unwrap(),
            minimap_slider_hover_bg: Rgba::from_hex("#646464b3").unwrap(),
            breadcrumb_bg: Rgba::from_hex("#ffffff").unwrap(),
            breadcrumb_fg: Rgba::from_hex("#616161").unwrap(),
            breadcrumb_focus_fg: Rgba::from_hex("#4e4e4e").unwrap(),
            activity_bar_border: Rgba::from_hex("#e5e5e5").unwrap(),
            focus_border: Rgba::from_hex("#005fb8").unwrap(),
            ..Self::dark_default()
        }
    }

    /// Resolve color with fallback.
    fn resolve(theme: &ColorTheme, key: &str, fallback: Rgba) -> Rgba {
        Self::resolve_opt(theme, key).unwrap_or(fallback)
    }

    /// Resolve optional color token if defined and valid hex.
    fn resolve_opt(theme: &ColorTheme, key: &str) -> Option<Rgba> {
        theme
            .colors
            .get(key)
            .and_then(|hex| Rgba::from_hex(hex))
    }

    /// Extract complete workbench style mapping from any VS Code `ColorTheme`.
    pub fn from_theme(theme: &ColorTheme) -> Self {
        let d = if theme.kind.is_light() {
            Self::light_default()
        } else {
            Self::dark_default()
        };
        let contrast_border = Self::resolve_opt(theme, "contrastBorder");
        let contrast_active_border = Self::resolve_opt(theme, "contrastActiveBorder");
        let focus_border = Self::resolve(
            theme,
            "focusBorder",
            contrast_active_border.unwrap_or(d.focus_border),
        );

        Self {
            editor_background: Self::resolve(theme, "editor.background", d.editor_background),
            editor_foreground: Self::resolve(theme, "editor.foreground", d.editor_foreground),
            editor_line_number: Self::resolve(theme, "editorLineNumber.foreground", d.editor_line_number),
            editor_line_number_active: Self::resolve(
                theme,
                "editorLineNumber.activeForeground",
                d.editor_line_number_active,
            ),
            editor_cursor: Self::resolve(theme, "editorCursor.foreground", d.editor_cursor),
            editor_selection: Self::resolve(theme, "editor.selectionBackground", d.editor_selection),
            editor_current_line: Self::resolve(theme, "editor.lineHighlightBackground", d.editor_current_line),
            editor_gutter_background: Self::resolve(
                theme,
                "editorGutter.background",
                Self::resolve(theme, "editor.background", d.editor_background),
            ),
            editor_gutter_border: Self::resolve(
                theme,
                "editorGroup.border",
                contrast_border.unwrap_or(d.editor_gutter_border),
            ),
            editor_error_foreground: Self::resolve(theme, "editorError.foreground", d.editor_error_foreground),
            editor_warning_foreground: Self::resolve(theme, "editorWarning.foreground", d.editor_warning_foreground),
            editor_info_foreground: Self::resolve(theme, "editorInfo.foreground", d.editor_info_foreground),
            editor_hint_foreground: Self::resolve(theme, "editorHint.foreground", d.editor_hint_foreground),

            activity_bar_bg: Self::resolve(theme, "activityBar.background", d.activity_bar_bg),
            activity_bar_fg: Self::resolve(theme, "activityBar.foreground", d.activity_bar_fg),
            activity_bar_inactive_fg: Self::resolve(
                theme,
                "activityBar.inactiveForeground",
                d.activity_bar_inactive_fg,
            ),
            activity_bar_active_border: Self::resolve(
                theme,
                "activityBar.activeBorder",
                d.activity_bar_active_border,
            ),
            activity_bar_badge_bg: Self::resolve(theme, "activityBarBadge.background", d.activity_bar_badge_bg),
            activity_bar_badge_fg: Self::resolve(theme, "activityBarBadge.foreground", d.activity_bar_badge_fg),

            sidebar_bg: Self::resolve(theme, "sideBar.background", d.sidebar_bg),
            sidebar_fg: Self::resolve(theme, "sideBar.foreground", d.sidebar_fg),
            sidebar_border: Self::resolve(
                theme,
                "sideBar.border",
                contrast_border.unwrap_or(d.sidebar_border),
            ),
            sidebar_header_fg: Self::resolve(theme, "sideBarSectionHeader.foreground", d.sidebar_header_fg),

            statusbar_bg: Self::resolve(theme, "statusBar.background", d.statusbar_bg),
            statusbar_fg: Self::resolve(theme, "statusBar.foreground", d.statusbar_fg),
            statusbar_item_hover_bg: Self::resolve(
                theme,
                "statusBarItem.hoverBackground",
                d.statusbar_item_hover_bg,
            ),

            tab_active_bg: Self::resolve(theme, "tab.activeBackground", d.tab_active_bg),
            tab_active_fg: Self::resolve(theme, "tab.activeForeground", d.tab_active_fg),
            tab_inactive_bg: Self::resolve(theme, "tab.inactiveBackground", d.tab_inactive_bg),
            tab_inactive_fg: Self::resolve(theme, "tab.inactiveForeground", d.tab_inactive_fg),
            tab_border: Self::resolve(
                theme,
                "tab.border",
                contrast_border.unwrap_or(d.tab_border),
            ),

            command_palette_bg: Self::resolve(theme, "quickInput.background", d.command_palette_bg),
            command_palette_fg: Self::resolve(theme, "quickInput.foreground", d.command_palette_fg),
            command_palette_border: Self::resolve(
                theme,
                "widget.border",
                contrast_border.unwrap_or(d.command_palette_border),
            ),
            command_palette_selected_bg: Self::resolve(
                theme,
                "quickInputList.focusBackground",
                d.command_palette_selected_bg,
            ),

            list_hover_bg: Self::resolve(theme, "list.hoverBackground", d.list_hover_bg),
            list_active_selection_bg: Self::resolve(
                theme,
                "list.activeSelectionBackground",
                d.list_active_selection_bg,
            ),
            panel_bg: Self::resolve(theme, "panel.background", d.panel_bg),
            panel_border: Self::resolve(
                theme,
                "panel.border",
                contrast_border.unwrap_or(d.panel_border),
            ),
            sash_hover: Self::resolve(theme, "sash.hoverBorder", d.sash_hover),

            minimap_background: Self::resolve(
                theme,
                "minimap.background",
                Self::resolve(theme, "editor.background", d.minimap_background),
            ),
            minimap_slider_bg: Self::resolve(
                theme,
                "minimapSlider.background",
                d.minimap_slider_bg,
            ),
            minimap_slider_hover_bg: Self::resolve(
                theme,
                "minimapSlider.hoverBackground",
                d.minimap_slider_hover_bg,
            ),
            breadcrumb_bg: Self::resolve(
                theme,
                "breadcrumb.background",
                Self::resolve(theme, "editor.background", d.breadcrumb_bg),
            ),
            breadcrumb_fg: Self::resolve(
                theme,
                "breadcrumb.foreground",
                Self::resolve(theme, "tab.inactiveForeground", d.breadcrumb_fg),
            ),
            breadcrumb_focus_fg: Self::resolve(
                theme,
                "breadcrumb.focusForeground",
                Self::resolve(theme, "editor.foreground", d.breadcrumb_focus_fg),
            ),

            activity_bar_border: Self::resolve(
                theme,
                "activityBar.border",
                contrast_border.unwrap_or(d.activity_bar_border),
            ),
            statusbar_border: Self::resolve_opt(theme, "statusBar.border").or(contrast_border),
            titlebar_border: Self::resolve_opt(theme, "titleBar.border").or(contrast_border),
            focus_border,
            contrast_border,
            contrast_active_border,
        }
    }

    /// Whether the active theme defines High Contrast border tokens.
    pub fn has_contrast_border(&self) -> bool {
        self.contrast_border.is_some() || self.contrast_active_border.is_some()
    }

    /// Return the contrast outline color for a view or focused element when configured.
    pub fn outline_color(&self, focused: bool) -> Option<Rgba> {
        if focused {
            self.contrast_active_border.or(self.contrast_border)
        } else {
            self.contrast_border
        }
    }

    /// Return the focus outline color, preferring `contrastActiveBorder` when present.
    pub fn focus_outline_color(&self) -> Rgba {
        self.contrast_active_border.unwrap_or(self.focus_border)
    }

    /// Draw a high-contrast outline around `bounds` when the active theme defines contrast border tokens.
    pub fn push_contrast_outline(&self, scene: &mut Scene, bounds: Rect, focused: bool) -> bool {
        let Some(color) = self.outline_color(focused) else {
            return false;
        };
        let width = if focused && self.contrast_active_border.is_some() {
            2.0
        } else {
            1.0
        };
        scene.push_quad(Quad::new(bounds).with_border(color, width));
        true
    }

    /// Draw high-contrast separator edges around `bounds` when `contrastBorder` is configured.
    pub fn push_contrast_edges(&self, scene: &mut Scene, bounds: Rect, edges: Edges) -> bool {
        let Some(color) = self.contrast_border else {
            return false;
        };
        scene.push_quad(Quad::new(bounds).with_border_edges(color, edges));
        true
    }
}

/// Visual monospace cell width of `s` using `unicode-width` grapheme clusters.
pub fn ime_text_display_width(s: &str) -> usize {
    s.graphemes(true)
        .map(|g| {
            if g == "\t" {
                1
            } else {
                UnicodeWidthStr::width(g)
            }
        })
        .sum()
}

/// Render an active IME preedit composition string inline at `(origin_x, line_y)` with a full
/// underline and thicker underline on its selected sub-range, returning total rendered pixel width.
#[allow(clippy::too_many_arguments)]
pub fn render_ime_preedit(
    scene: &mut Scene,
    comp: &ImeComposition,
    origin_x: f32,
    line_y: f32,
    clip_rect: Rect,
    font: &FontMetrics,
    text_fg: Rgba,
    underline_color: Rgba,
    cursor_color: Rgba,
) -> f32 {
    if comp.text.is_empty()
        || !clip_rect.is_finite_positive()
        || !font.is_finite()
        || !origin_x.is_finite()
        || !line_y.is_finite()
    {
        return 0.0;
    }

    let total_w = font
        .line_full_width(&comp.text, 4)
        .max(font.char_width * 0.5);
    let raw_run = Rect::from_xywh(origin_x, line_y, total_w, font.line_height);
    let run_bounds = raw_run.clamp_to_bounds(clip_rect);
    if run_bounds.is_finite_positive() {
        scene.push_finite_text(
            GlyphRun::new(
                comp.text.clone(),
                Point::new(origin_x, line_y),
                run_bounds,
                text_fg,
                font.font_size,
            )
            .with_font_metrics(font),
        );
    }

    let underline_y = line_y + font.line_height - 2.0;
    let base_ul = Rect::from_xywh(origin_x, underline_y, total_w, 1.0).clamp_to_bounds(clip_rect);
    if base_ul.is_finite_positive() {
        scene.push_finite_quad(Quad::new(base_ul).with_background(underline_color));
    }

    let (sel_start, sel_end) = comp.selection_range();
    let prefix_w = font.line_prefix_width(&comp.text, sel_start, 4);
    let caret_offset_w = font.line_prefix_width(&comp.text, sel_end, 4);
    if sel_end > sel_start {
        let sel_w = (caret_offset_w - prefix_w).max(2.0);
        let thick_ul =
            Rect::from_xywh(origin_x + prefix_w, line_y + font.line_height - 3.0, sel_w, 2.5)
                .clamp_to_bounds(clip_rect);
        if thick_ul.is_finite_positive() {
            scene.push_finite_quad(Quad::new(thick_ul).with_background(cursor_color));
        }
    }

    let caret_rect =
        Rect::from_xywh(origin_x + caret_offset_w, line_y, 2.0, font.line_height)
            .clamp_to_bounds(clip_rect);
    if caret_rect.is_finite_positive() {
        scene.push_finite_quad(Quad::new(caret_rect).with_background(cursor_color));
    }

    total_w
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::ThemeService;

    #[test]
    fn test_theme_styles_from_theme() {
        let theme = ThemeService::default_dark_theme();
        let styles = WorkbenchThemeStyles::from_theme(&theme);

        assert_eq!(styles.editor_background, Rgba::from_hex("#1e1e1e").unwrap());
        assert_eq!(styles.editor_foreground, Rgba::from_hex("#d4d4d4").unwrap());
        assert_eq!(styles.statusbar_bg, Rgba::from_hex("#007acc").unwrap());
        assert_eq!(styles.activity_bar_bg, Rgba::from_hex("#333333").unwrap());
        assert_eq!(styles.minimap_background, styles.editor_background);
        assert_eq!(styles.breadcrumb_bg, styles.editor_background);
    }

    #[test]
    fn test_theme_styles_minimap_and_breadcrumb_overrides() {
        let mut theme = ThemeService::default_dark_theme();
        theme
            .colors
            .insert("minimap.background".to_string(), "#112233".to_string());
        theme
            .colors
            .insert("minimapSlider.background".to_string(), "#44556677".to_string());
        theme
            .colors
            .insert("breadcrumb.background".to_string(), "#223344".to_string());
        theme
            .colors
            .insert("breadcrumb.foreground".to_string(), "#abcdef".to_string());
        theme
            .colors
            .insert("breadcrumb.focusForeground".to_string(), "#ffffff".to_string());

        let styles = WorkbenchThemeStyles::from_theme(&theme);
        assert_eq!(styles.minimap_background, Rgba::from_hex("#112233").unwrap());
        assert_eq!(styles.minimap_slider_bg, Rgba::from_hex("#44556677").unwrap());
        assert_eq!(styles.breadcrumb_bg, Rgba::from_hex("#223344").unwrap());
        assert_eq!(styles.breadcrumb_fg, Rgba::from_hex("#abcdef").unwrap());
        assert_eq!(styles.breadcrumb_focus_fg, Rgba::from_hex("#ffffff").unwrap());
    }

    #[test]
    fn test_high_contrast_styles_apply_contrast_borders() {
        let mut service = ThemeService::new();
        service.set_theme_by_name("Default High Contrast").unwrap();
        let hc_dark = WorkbenchThemeStyles::from_theme(service.current());
        assert!(hc_dark.has_contrast_border());
        assert_eq!(hc_dark.contrast_border, Some(Rgba::from_hex("#6fc3df").unwrap()));
        assert_eq!(
            hc_dark.contrast_active_border,
            Some(Rgba::from_hex("#f38518").unwrap())
        );
        assert_eq!(hc_dark.sidebar_border, Rgba::from_hex("#6fc3df").unwrap());
        assert_eq!(hc_dark.statusbar_border, Some(Rgba::from_hex("#6fc3df").unwrap()));

        let mut scene = Scene::new();
        assert!(hc_dark.push_contrast_outline(&mut scene, Rect::from_xywh(0.0, 0.0, 100.0, 50.0), false));
        assert!(hc_dark.push_contrast_outline(&mut scene, Rect::from_xywh(0.0, 0.0, 100.0, 50.0), true));
        assert_eq!(scene.nodes().len(), 2);

        service
            .set_theme_by_name("Default High Contrast Light")
            .unwrap();
        let hc_light = WorkbenchThemeStyles::from_theme(service.current());
        assert!(hc_light.has_contrast_border());
        assert_eq!(hc_light.contrast_border, Some(Rgba::from_hex("#0f4a85").unwrap()));
        assert_eq!(hc_light.focus_outline_color(), Rgba::from_hex("#006bbd").unwrap());
    }
}
