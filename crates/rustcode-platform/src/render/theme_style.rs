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

#[inline]
fn hex(code: &str) -> Rgba {
    Rgba::from_hex(code).expect("valid static hex color literal")
}

#[inline]
fn pick_token(theme: &ColorTheme, tokens: &[&str], fallback: Rgba) -> Rgba {
    tokens
        .iter()
        .find_map(|token| WorkbenchThemeStyles::resolve_opt(theme, token))
        .unwrap_or(fallback)
}

#[inline]
fn pick_token_opt(theme: &ColorTheme, tokens: &[&str]) -> Option<Rgba> {
    tokens
        .iter()
        .find_map(|token| WorkbenchThemeStyles::resolve_opt(theme, token))
}

/// Colours of floating widgets (suggest, hover, peek, find, menus, notifications, inputs).
/// Themes that leave a token unset fall back to the quick input and list colours.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct WidgetColors {
    pub widget_bg: Rgba,
    pub widget_fg: Rgba,
    pub widget_border: Rgba,
    pub widget_shadow: Rgba,
    pub hover_bg: Rgba,
    pub hover_border: Rgba,
    pub suggest_bg: Rgba,
    pub suggest_border: Rgba,
    pub suggest_selected_bg: Rgba,
    pub peek_border: Rgba,
    pub peek_title_bg: Rgba,
    pub peek_editor_bg: Rgba,
    pub input_bg: Rgba,
    pub input_fg: Rgba,
    pub input_border: Rgba,
    pub menu_bg: Rgba,
    pub menu_fg: Rgba,
    pub menu_border: Rgba,
    pub menu_selection_bg: Rgba,
    pub notification_bg: Rgba,
    pub notification_fg: Rgba,
    pub notification_border: Rgba,
    pub button_bg: Rgba,
    pub button_secondary_bg: Rgba,
    pub scrollbar_slider: Rgba,
}

impl WidgetColors {
    fn derived(base: &WorkbenchThemeStyles) -> Self {
        Self {
            widget_bg: base.command_palette_bg,
            widget_fg: base.command_palette_fg,
            widget_border: base.command_palette_border,
            widget_shadow: Rgba::new(0.0, 0.0, 0.0, 0.36),
            hover_bg: base.command_palette_bg,
            hover_border: base.command_palette_border,
            suggest_bg: base.command_palette_bg,
            suggest_border: base.command_palette_border,
            suggest_selected_bg: base.command_palette_selected_bg,
            peek_border: base.activity_bar_active_border,
            peek_title_bg: base.panel_bg,
            peek_editor_bg: base.sidebar_bg,
            input_bg: base.editor_background,
            input_fg: base.command_palette_fg,
            input_border: base.command_palette_border,
            menu_bg: base.command_palette_bg,
            menu_fg: base.command_palette_fg,
            menu_border: base.command_palette_border,
            menu_selection_bg: base.command_palette_selected_bg,
            notification_bg: base.command_palette_bg,
            notification_fg: base.command_palette_fg,
            notification_border: base.command_palette_border,
            button_bg: base.command_palette_selected_bg,
            button_secondary_bg: base.tab_inactive_bg,
            scrollbar_slider: base.minimap_slider_bg,
        }
    }

    fn from_theme(theme: &ColorTheme, base: &WorkbenchThemeStyles) -> Self {
        let fallback = Self::derived(base);
        // VS Code's `editorWidget.border` default, which hover and suggest borders inherit.
        let editor_widget_border = pick_token_opt(theme, &["editorWidget.border"])
            .or(base.contrast_border)
            .unwrap_or_else(|| {
                if theme.kind.is_light() {
                    hex("#c8c8c8")
                } else {
                    hex("#454545")
                }
            });
        Self {
            widget_bg: pick_token(theme, &["editorWidget.background"], fallback.widget_bg),
            widget_fg: pick_token(
                theme,
                &["editorWidget.foreground", "foreground"],
                fallback.widget_fg,
            ),
            widget_border: pick_token(
                theme,
                &["editorWidget.border", "widget.border"],
                fallback.widget_border,
            ),
            // VS Code's `widget.shadow` defaults: dark #0000005c, light #00000029, none in high contrast.
            widget_shadow: pick_token(
                theme,
                &["widget.shadow"],
                if theme.kind.is_high_contrast() {
                    Rgba::new(0.0, 0.0, 0.0, 0.0)
                } else if theme.kind.is_light() {
                    hex("#00000029")
                } else {
                    fallback.widget_shadow
                },
            ),
            hover_bg: pick_token(
                theme,
                &["editorHoverWidget.background", "editorWidget.background"],
                fallback.hover_bg,
            ),
            hover_border: pick_token(theme, &["editorHoverWidget.border"], editor_widget_border),
            suggest_bg: pick_token(
                theme,
                &["editorSuggestWidget.background", "editorWidget.background"],
                fallback.suggest_bg,
            ),
            suggest_border: pick_token(
                theme,
                &["editorSuggestWidget.border"],
                editor_widget_border,
            ),
            suggest_selected_bg: pick_token(
                theme,
                &[
                    "editorSuggestWidget.selectedBackground",
                    "list.activeSelectionBackground",
                ],
                fallback.suggest_selected_bg,
            ),
            peek_border: pick_token(theme, &["peekView.border"], fallback.peek_border),
            peek_title_bg: pick_token(theme, &["peekViewTitle.background"], fallback.peek_title_bg),
            peek_editor_bg: pick_token(
                theme,
                &["peekViewEditor.background", "peekViewResult.background"],
                fallback.peek_editor_bg,
            ),
            input_bg: pick_token(theme, &["input.background"], fallback.input_bg),
            input_fg: pick_token(theme, &["input.foreground"], fallback.input_fg),
            input_border: pick_token(theme, &["input.border"], fallback.input_border),
            menu_bg: pick_token(theme, &["menu.background"], fallback.menu_bg),
            menu_fg: pick_token(theme, &["menu.foreground"], fallback.menu_fg),
            menu_border: pick_token(theme, &["menu.border"], fallback.menu_border),
            menu_selection_bg: pick_token(
                theme,
                &["menu.selectionBackground", "list.activeSelectionBackground"],
                fallback.menu_selection_bg,
            ),
            notification_bg: pick_token(
                theme,
                &["notifications.background"],
                fallback.notification_bg,
            ),
            notification_fg: pick_token(
                theme,
                &["notifications.foreground"],
                fallback.notification_fg,
            ),
            notification_border: pick_token(
                theme,
                &["notificationToast.border", "notifications.border"],
                fallback.notification_border,
            ),
            button_bg: pick_token(theme, &["button.background"], fallback.button_bg),
            button_secondary_bg: pick_token(
                theme,
                &["button.secondaryBackground"],
                fallback.button_secondary_bg,
            ),
            scrollbar_slider: pick_token(
                theme,
                &["scrollbarSlider.background"],
                if theme.kind.is_high_contrast() {
                    fallback.scrollbar_slider
                } else if theme.kind.is_light() {
                    hex("#64646466")
                } else {
                    hex("#79797966")
                },
            ),
        }
    }
}

/// VS Code's "Modern UI" look (`workbench.experimental.modernUI`): the side bars, editor area
/// and panel are rounded cards on a flat shell, headers use title case, and tabs are connected
/// to the surface below them. `enabled` is off until the window applies the setting.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModernUi {
    pub enabled: bool,
    /// `window.density.layout: compact`: cards meet edge to edge with square corners.
    pub compact: bool,
    /// `workbench.experimental.modernUIUppercaseViewHeaders`
    pub uppercase_headers: bool,
    /// Editor and panel tabs are drawn as separate pills instead of connected to the surface.
    pub pill_tabs: bool,
    /// Colour around the cards (`modernUI.shellBackground`, else `titleBar.activeBackground`).
    pub shell_bg: Rgba,
    /// Border of the side bar, panel and activity bar cards (`surface.border`).
    pub card_border: Rgba,
    /// Border of the editor card (`editor.border`, else `surface.border`).
    pub editor_border: Rgba,
    /// Background of the tab strip behind connected editor tabs.
    pub tab_strip_bg: Rgba,
    /// Active activity bar item and pill tab (`modernTab.activeBackground`).
    pub item_active_bg: Rgba,
    pub item_active_fg: Rgba,
    pub item_hover_bg: Rgba,
    pub item_hover_fg: Rgba,
    /// The three dots that mark a resizable boundary (`modernSash.gripForeground`).
    pub sash_grip: Rgba,
}

impl ModernUi {
    /// Corner radius of a card (`cornerRadius.large`).
    pub const CARD_RADIUS: f32 = 8.0;
    /// Corner radius of rows, inputs, buttons and activity bar items (`cornerRadius.small`).
    pub const ITEM_RADIUS: f32 = 4.0;

    fn from_theme(theme: &ColorTheme, base: &WorkbenchThemeStyles) -> Self {
        let is_hc = theme.kind.is_high_contrast();
        let foreground = pick_token(theme, &["foreground"], base.sidebar_fg);
        let surface = pick_token(
            theme,
            &["surface.background"],
            if theme.kind == crate::theme::ThemeKind::Light {
                base.editor_background
            } else {
                base.sidebar_bg
            },
        );
        let card_border = pick_token(
            theme,
            &["surface.border"],
            if is_hc {
                base.contrast_border.unwrap_or(foreground)
            } else {
                mix(surface, foreground, 0.15)
            },
        );
        let item_active_bg = pick_token(
            theme,
            &[
                "modernActivityBarItem.activeBackground",
                "modernTab.activeBackground",
                "list.inactiveSelectionBackground",
            ],
            base.interactive.list_inactive_selection_bg,
        );
        let item_hover_bg = pick_token(
            theme,
            &[
                "modernActivityBarItem.hoverBackground",
                "modernTab.hoverBackground",
                "list.hoverBackground",
            ],
            base.list_hover_bg,
        );
        Self {
            enabled: false,
            compact: false,
            uppercase_headers: false,
            pill_tabs: false,
            shell_bg: pick_token(
                theme,
                &["modernUI.shellBackground", "titleBar.activeBackground"],
                base.chrome.title_bar_bg,
            ),
            card_border: pick_token(theme, &["modernPanel.border"], card_border),
            editor_border: pick_token(theme, &["editor.border"], card_border),
            tab_strip_bg: pick_token(
                theme,
                &[
                    "editorGroupHeader.connectedTabsBackground",
                    "editorGroupHeader.tabsBackground",
                ],
                base.chrome.tabs_header_bg,
            ),
            item_active_bg,
            item_active_fg: pick_token(
                theme,
                &[
                    "modernActivityBarItem.activeForeground",
                    "modernTab.activeForeground",
                    "list.inactiveSelectionForeground",
                ],
                foreground,
            ),
            item_hover_bg,
            item_hover_fg: pick_token(
                theme,
                &[
                    "modernActivityBarItem.hoverForeground",
                    "modernTab.hoverForeground",
                    "list.hoverForeground",
                ],
                foreground,
            ),
            sash_grip: pick_token(
                theme,
                &["modernSash.gripForeground"],
                if is_hc {
                    foreground
                } else {
                    foreground.with_alpha(foreground.a * 0.4)
                },
            ),
        }
    }

    /// Title of a view, section or panel tab in the casing the look asks for.
    pub fn header_case(&self, title: &str) -> String {
        if self.enabled && !self.uppercase_headers {
            title.to_string()
        } else {
            title.to_uppercase()
        }
    }

    /// Font size of a view title such as "Explorer" for a UI font of `font_size`.
    pub fn title_size(&self, font_size: f32) -> f32 {
        font_size * if self.enabled { 0.92 } else { 0.85 }
    }

    /// Corner radius of rows and small controls: rounded in the modern look, square otherwise.
    pub fn item_radius(&self) -> f32 {
        if self.enabled {
            Self::ITEM_RADIUS
        } else {
            0.0
        }
    }

    /// Corner radius of the workbench cards.
    pub fn card_radius(&self) -> f32 {
        if self.enabled && !self.compact {
            Self::CARD_RADIUS
        } else {
            0.0
        }
    }

    /// Selection and hover rectangle of a list row: inset from the side bar edges and rounded.
    pub fn row_rect(&self, row: Rect) -> Rect {
        if !self.enabled {
            return row;
        }
        let inset = if self.compact { 2.0 } else { 4.0 };
        Rect::from_xywh(
            row.min_x() + inset,
            row.min_y(),
            (row.width() - inset * 2.0).max(0.0),
            row.height(),
        )
    }
}

/// `over` painted on opaque `under` with `amount` opacity.
fn mix(under: Rgba, over: Rgba, amount: f32) -> Rgba {
    let k = (over.a * amount).clamp(0.0, 1.0);
    Rgba::new(
        under.r + (over.r - under.r) * k,
        under.g + (over.g - under.g) * k,
        under.b + (over.b - under.b) * k,
        1.0,
    )
}

/// Colours of workbench chrome and editor decorations. Themes that leave a token unset
/// keep the colour the surface used before.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct ChromeColors {
    pub title_bar_bg: Rgba,
    pub title_bar_fg: Rgba,
    pub title_bar_inactive_bg: Rgba,
    pub title_bar_inactive_fg: Rgba,
    pub status_debug_bg: Rgba,
    pub status_debug_fg: Rgba,
    pub status_no_folder_bg: Rgba,
    pub status_remote_bg: Rgba,
    pub status_remote_fg: Rgba,
    pub tabs_header_bg: Rgba,
    pub tabs_header_border: Rgba,
    pub tab_active_border_top: Rgba,
    pub tab_unfocused_border_top: Rgba,
    pub side_section_bg: Rgba,
    pub side_section_border: Rgba,
    /// `sideBarSectionHeader.foreground`
    #[serde(default)]
    pub side_section_fg: Rgba,
    /// `commandCenter.*`: the box with the folder name in the title bar.
    #[serde(default)]
    pub command_center_bg: Rgba,
    #[serde(default)]
    pub command_center_fg: Rgba,
    #[serde(default)]
    pub command_center_border: Rgba,
    /// `menubar.selection*`: the menu the pointer is on, or whose drop-down is open.
    #[serde(default)]
    pub menubar_selection_bg: Rgba,
    #[serde(default)]
    pub menubar_selection_fg: Rgba,
    pub panel_title_active_fg: Rgba,
    pub panel_title_inactive_fg: Rgba,
    pub panel_title_active_border: Rgba,
    pub link_fg: Rgba,
    pub description_fg: Rgba,
    pub placeholder_fg: Rgba,
    pub keybinding_label_fg: Rgba,
    pub button_fg: Rgba,
    pub button_secondary_fg: Rgba,
    pub button_border: Rgba,
    pub list_selection_fg: Rgba,
    pub quick_selection_fg: Rgba,
    pub menu_selection_fg: Rgba,
    pub menu_separator: Rgba,
    pub terminal_fg: Rgba,
    pub terminal_cursor: Rgba,
    pub terminal_tab_active_border: Rgba,
    pub find_match_bg: Rgba,
    pub find_match_highlight_bg: Rgba,
    pub inactive_selection_bg: Rgba,
    pub stack_frame_bg: Rgba,
    pub debug_toolbar_bg: Rgba,
    pub notebook_cell_border: Rgba,
    pub notebook_selected_cell_bg: Rgba,
    pub option_active_bg: Rgba,
    pub option_active_border: Rgba,
    pub option_active_fg: Rgba,
    pub settings_header_fg: Rgba,
    pub settings_modified: Rgba,
    pub dropdown_bg: Rgba,
    pub dropdown_border: Rgba,
    pub dropdown_fg: Rgba,
    pub checkbox_bg: Rgba,
    pub checkbox_border: Rgba,
    pub settings_input_border: Rgba,
    pub badge_bg: Rgba,
    pub badge_fg: Rgba,
    /// `editorGroup.border`: the 1 px line between split editor groups.
    #[serde(default)]
    pub editor_group_border: Rgba,
    /// `activityBar.border` (or `contrastBorder`): the 1 px line between the activity bar and
    /// the side bar. VS Code draws none when the theme leaves both unset.
    #[serde(default)]
    pub activity_bar_border: Option<Rgba>,
}

impl ChromeColors {
    fn derived(base: &WorkbenchThemeStyles) -> Self {
        Self {
            title_bar_bg: base.activity_bar_bg,
            title_bar_fg: base.sidebar_fg,
            title_bar_inactive_bg: base.activity_bar_bg,
            title_bar_inactive_fg: base.tab_inactive_fg,
            status_debug_bg: base.statusbar_bg,
            status_debug_fg: base.statusbar_fg,
            status_no_folder_bg: base.statusbar_bg,
            status_remote_bg: base.statusbar_bg,
            status_remote_fg: base.statusbar_fg,
            tabs_header_bg: base.tab_inactive_bg,
            tabs_header_border: base.tab_border,
            tab_active_border_top: base.activity_bar_active_border,
            tab_unfocused_border_top: base.tab_border,
            side_section_bg: base.panel_bg,
            side_section_border: base.panel_border,
            side_section_fg: base.sidebar_header_fg,
            command_center_bg: base.command_palette_bg,
            command_center_fg: base.sidebar_header_fg,
            command_center_border: base.command_palette_border,
            menubar_selection_bg: base.list_hover_bg,
            menubar_selection_fg: base.sidebar_header_fg,
            panel_title_active_fg: base.tab_active_fg,
            panel_title_inactive_fg: base.tab_inactive_fg,
            panel_title_active_border: base.activity_bar_active_border,
            link_fg: base.focus_border,
            description_fg: base.tab_inactive_fg,
            placeholder_fg: base.tab_inactive_fg,
            keybinding_label_fg: base.tab_inactive_fg,
            button_fg: base.activity_bar_fg,
            button_secondary_fg: base.activity_bar_fg,
            button_border: base.command_palette_border,
            list_selection_fg: base.editor_foreground,
            quick_selection_fg: base.command_palette_fg,
            menu_selection_fg: base.command_palette_fg,
            menu_separator: base.panel_border,
            terminal_fg: base.editor_foreground,
            terminal_cursor: base.editor_cursor,
            terminal_tab_active_border: base.activity_bar_active_border,
            find_match_bg: Rgba::new(0.92, 0.55, 0.12, 0.45),
            find_match_highlight_bg: Rgba::new(0.80, 0.45, 0.10, 0.22),
            inactive_selection_bg: base.editor_selection,
            stack_frame_bg: Rgba::new(0.4, 0.4, 0.1, 0.3),
            debug_toolbar_bg: base.command_palette_bg,
            notebook_cell_border: base.panel_border,
            notebook_selected_cell_bg: base.editor_current_line,
            option_active_bg: base.command_palette_selected_bg,
            option_active_border: base.command_palette_border,
            option_active_fg: base.command_palette_fg,
            settings_header_fg: base.editor_foreground,
            settings_modified: base.activity_bar_active_border,
            dropdown_bg: base.command_palette_bg,
            dropdown_border: base.command_palette_border,
            dropdown_fg: base.editor_foreground,
            checkbox_bg: base.command_palette_bg,
            checkbox_border: base.command_palette_border,
            settings_input_border: base.command_palette_border,
            badge_bg: base.panel_bg,
            badge_fg: base.editor_line_number,
            editor_group_border: if (base.editor_background.r
                + base.editor_background.g
                + base.editor_background.b)
                / 3.0
                > 0.5
            {
                hex("#e7e7e7")
            } else {
                hex("#444444")
            },
            activity_bar_border: base.contrast_border,
        }
    }

    fn from_theme(theme: &ColorTheme, base: &WorkbenchThemeStyles) -> Self {
        let fallback = Self::derived(base);
        let pick = |tokens: &[&str], otherwise: Rgba| {
            tokens
                .iter()
                .find_map(|token| WorkbenchThemeStyles::resolve_opt(theme, token))
                .unwrap_or(otherwise)
        };
        Self {
            title_bar_bg: pick(&["titleBar.activeBackground"], fallback.title_bar_bg),
            title_bar_fg: pick(&["titleBar.activeForeground"], fallback.title_bar_fg),
            title_bar_inactive_bg: pick(
                &["titleBar.inactiveBackground"],
                fallback.title_bar_inactive_bg,
            ),
            title_bar_inactive_fg: pick(
                &["titleBar.inactiveForeground"],
                fallback.title_bar_inactive_fg,
            ),
            status_debug_bg: pick(&["statusBar.debuggingBackground"], fallback.status_debug_bg),
            status_debug_fg: pick(&["statusBar.debuggingForeground"], fallback.status_debug_fg),
            status_no_folder_bg: pick(
                &["statusBar.noFolderBackground"],
                fallback.status_no_folder_bg,
            ),
            status_remote_bg: pick(&["statusBarItem.remoteBackground"], fallback.status_remote_bg),
            status_remote_fg: pick(&["statusBarItem.remoteForeground"], fallback.status_remote_fg),
            tabs_header_bg: pick(&["editorGroupHeader.tabsBackground"], fallback.tabs_header_bg),
            tabs_header_border: pick(
                &["editorGroupHeader.tabsBorder"],
                fallback.tabs_header_border,
            ),
            tab_active_border_top: pick(&["tab.activeBorderTop"], fallback.tab_active_border_top),
            tab_unfocused_border_top: pick(
                &["tab.unfocusedActiveBorderTop"],
                fallback.tab_unfocused_border_top,
            ),
            side_section_bg: pick(&["sideBarSectionHeader.background"], fallback.side_section_bg),
            side_section_border: pick(
                &["sideBarSectionHeader.border"],
                fallback.side_section_border,
            ),
            side_section_fg: pick(
                &["sideBarSectionHeader.foreground"],
                fallback.side_section_fg,
            ),
            command_center_bg: pick(
                &["commandCenter.background", "input.background"],
                fallback.command_center_bg,
            ),
            command_center_fg: pick(
                &["commandCenter.foreground", "titleBar.activeForeground"],
                fallback.command_center_fg,
            ),
            command_center_border: pick(
                &["commandCenter.border", "widget.border"],
                fallback.command_center_border,
            ),
            menubar_selection_bg: pick(
                &["menubar.selectionBackground", "toolbar.hoverBackground"],
                fallback.menubar_selection_bg,
            ),
            menubar_selection_fg: pick(
                &["menubar.selectionForeground", "titleBar.activeForeground"],
                fallback.menubar_selection_fg,
            ),
            panel_title_active_fg: pick(
                &["panelTitle.activeForeground"],
                fallback.panel_title_active_fg,
            ),
            panel_title_inactive_fg: pick(
                &["panelTitle.inactiveForeground"],
                fallback.panel_title_inactive_fg,
            ),
            panel_title_active_border: pick(
                &["panelTitle.activeBorder"],
                fallback.panel_title_active_border,
            ),
            link_fg: pick(&["textLink.foreground"], fallback.link_fg),
            description_fg: pick(&["descriptionForeground"], fallback.description_fg),
            placeholder_fg: pick(&["input.placeholderForeground"], fallback.placeholder_fg),
            keybinding_label_fg: pick(
                &["keybindingLabel.foreground"],
                fallback.keybinding_label_fg,
            ),
            button_fg: pick(&["button.foreground"], fallback.button_fg),
            button_secondary_fg: pick(
                &["button.secondaryForeground"],
                fallback.button_secondary_fg,
            ),
            button_border: pick(&["button.border"], fallback.button_border),
            list_selection_fg: pick(
                &["list.activeSelectionForeground"],
                fallback.list_selection_fg,
            ),
            quick_selection_fg: pick(
                &["quickInputList.focusForeground", "list.activeSelectionForeground"],
                fallback.quick_selection_fg,
            ),
            menu_selection_fg: pick(
                &["menu.selectionForeground", "list.activeSelectionForeground"],
                fallback.menu_selection_fg,
            ),
            menu_separator: pick(&["menu.separatorBackground"], fallback.menu_separator),
            terminal_fg: pick(&["terminal.foreground"], fallback.terminal_fg),
            terminal_cursor: pick(&["terminalCursor.foreground"], fallback.terminal_cursor),
            terminal_tab_active_border: pick(
                &["terminal.tab.activeBorder"],
                fallback.terminal_tab_active_border,
            ),
            find_match_bg: pick(&["editor.findMatchBackground"], fallback.find_match_bg),
            find_match_highlight_bg: pick(
                &["editor.findMatchHighlightBackground"],
                fallback.find_match_highlight_bg,
            ),
            inactive_selection_bg: pick(
                &["editor.inactiveSelectionBackground"],
                fallback.inactive_selection_bg,
            ),
            stack_frame_bg: pick(
                &["editor.stackFrameHighlightBackground"],
                fallback.stack_frame_bg,
            ),
            debug_toolbar_bg: pick(&["debugToolBar.background"], fallback.debug_toolbar_bg),
            notebook_cell_border: pick(
                &["notebook.cellBorderColor"],
                fallback.notebook_cell_border,
            ),
            notebook_selected_cell_bg: pick(
                &["notebook.selectedCellBackground"],
                fallback.notebook_selected_cell_bg,
            ),
            option_active_bg: pick(&["inputOption.activeBackground"], fallback.option_active_bg),
            option_active_border: pick(
                &["inputOption.activeBorder"],
                fallback.option_active_border,
            ),
            option_active_fg: pick(&["inputOption.activeForeground"], fallback.option_active_fg),
            settings_header_fg: pick(&["settings.headerForeground"], fallback.settings_header_fg),
            settings_modified: pick(
                &["settings.modifiedItemIndicator"],
                fallback.settings_modified,
            ),
            dropdown_bg: pick(
                &["settings.dropdownBackground", "dropdown.background"],
                fallback.dropdown_bg,
            ),
            dropdown_border: pick(
                &["settings.dropdownBorder", "dropdown.border"],
                fallback.dropdown_border,
            ),
            dropdown_fg: pick(&["dropdown.foreground"], fallback.dropdown_fg),
            checkbox_bg: pick(&["checkbox.background"], fallback.checkbox_bg),
            checkbox_border: pick(&["checkbox.border"], fallback.checkbox_border),
            badge_bg: pick(&["badge.background"], fallback.badge_bg),
            badge_fg: pick(&["badge.foreground"], fallback.badge_fg),
            editor_group_border: pick(
                &["editorGroup.border", "contrastBorder"],
                fallback.editor_group_border,
            ),
            settings_input_border: pick(
                &["settings.textInputBorder", "settings.numberInputBorder", "input.border"],
                fallback.settings_input_border,
            ),
            activity_bar_border: WorkbenchThemeStyles::resolve_opt(theme, "activityBar.border")
                .or(fallback.activity_bar_border),
        }
    }
}

/// Complete VS Code integrated terminal color tokens including all 16 `terminal.ansi*` colors.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct TerminalAnsiColors {
    pub background: Rgba,
    pub foreground: Rgba,
    pub border: Rgba,
    pub selection_background: Rgba,
    pub selection_foreground: Option<Rgba>,
    pub inactive_selection_background: Rgba,
    pub cursor_foreground: Rgba,
    pub cursor_background: Rgba,
    pub find_match_background: Rgba,
    pub find_match_border: Option<Rgba>,
    pub find_match_highlight_background: Rgba,
    pub drop_background: Rgba,
    pub command_decoration_default: Rgba,
    pub command_decoration_success: Rgba,
    pub command_decoration_error: Rgba,
    pub ansi_black: Rgba,
    pub ansi_red: Rgba,
    pub ansi_green: Rgba,
    pub ansi_yellow: Rgba,
    pub ansi_blue: Rgba,
    pub ansi_magenta: Rgba,
    pub ansi_cyan: Rgba,
    pub ansi_white: Rgba,
    pub ansi_bright_black: Rgba,
    pub ansi_bright_red: Rgba,
    pub ansi_bright_green: Rgba,
    pub ansi_bright_yellow: Rgba,
    pub ansi_bright_blue: Rgba,
    pub ansi_bright_magenta: Rgba,
    pub ansi_bright_cyan: Rgba,
    pub ansi_bright_white: Rgba,
}

impl TerminalAnsiColors {
    /// Return the 16-color ANSI palette ordered `0..16` (normal 0..8, bright 8..16).
    pub fn ansi_palette(&self) -> [Rgba; 16] {
        [
            self.ansi_black,
            self.ansi_red,
            self.ansi_green,
            self.ansi_yellow,
            self.ansi_blue,
            self.ansi_magenta,
            self.ansi_cyan,
            self.ansi_white,
            self.ansi_bright_black,
            self.ansi_bright_red,
            self.ansi_bright_green,
            self.ansi_bright_yellow,
            self.ansi_bright_blue,
            self.ansi_bright_magenta,
            self.ansi_bright_cyan,
            self.ansi_bright_white,
        ]
    }

    /// Look up an ANSI color by standard 4-bit SGR palette index (`0..16`).
    pub fn ansi_color(&self, index: u8) -> Option<Rgba> {
        self.ansi_palette().get(index as usize).copied()
    }

    fn derived(base: &WorkbenchThemeStyles, is_light: bool) -> Self {
        if is_light {
            Self {
                background: base.panel_bg,
                foreground: base.editor_foreground,
                border: base.panel_border,
                selection_background: base.editor_selection,
                selection_foreground: None,
                inactive_selection_background: base.chrome.inactive_selection_bg,
                cursor_foreground: base.editor_cursor,
                cursor_background: base.panel_bg,
                find_match_background: base.chrome.find_match_bg,
                find_match_border: None,
                find_match_highlight_background: base.chrome.find_match_highlight_bg,
                drop_background: hex("#2677cb2e"),
                command_decoration_default: hex("#00000040"),
                command_decoration_success: hex("#2090d3"),
                command_decoration_error: hex("#e51400"),
                ansi_black: hex("#000000"),
                ansi_red: hex("#cd3131"),
                ansi_green: hex("#00bc00"),
                ansi_yellow: hex("#949800"),
                ansi_blue: hex("#0451a5"),
                ansi_magenta: hex("#bc05bc"),
                ansi_cyan: hex("#0598bc"),
                ansi_white: hex("#555555"),
                ansi_bright_black: hex("#666666"),
                ansi_bright_red: hex("#cd3131"),
                ansi_bright_green: hex("#14ce14"),
                ansi_bright_yellow: hex("#b5ba00"),
                ansi_bright_blue: hex("#0451a5"),
                ansi_bright_magenta: hex("#bc05bc"),
                ansi_bright_cyan: hex("#0598bc"),
                ansi_bright_white: hex("#a5a5a5"),
            }
        } else {
            Self {
                background: base.panel_bg,
                foreground: base.editor_foreground,
                border: base.panel_border,
                selection_background: base.editor_selection,
                selection_foreground: None,
                inactive_selection_background: base.chrome.inactive_selection_bg,
                cursor_foreground: base.editor_cursor,
                cursor_background: base.panel_bg,
                find_match_background: base.chrome.find_match_bg,
                find_match_border: None,
                find_match_highlight_background: base.chrome.find_match_highlight_bg,
                drop_background: hex("#53595d80"),
                command_decoration_default: hex("#ffffff40"),
                command_decoration_success: hex("#1b81a8"),
                command_decoration_error: hex("#f14c4c"),
                ansi_black: hex("#000000"),
                ansi_red: hex("#cd3131"),
                ansi_green: hex("#0dbc79"),
                ansi_yellow: hex("#e5e510"),
                ansi_blue: hex("#2472c8"),
                ansi_magenta: hex("#bc3fbc"),
                ansi_cyan: hex("#11a8cd"),
                ansi_white: hex("#e5e5e5"),
                ansi_bright_black: hex("#666666"),
                ansi_bright_red: hex("#f14c4c"),
                ansi_bright_green: hex("#23d18b"),
                ansi_bright_yellow: hex("#f5f543"),
                ansi_bright_blue: hex("#3b8eea"),
                ansi_bright_magenta: hex("#d670d6"),
                ansi_bright_cyan: hex("#29b8db"),
                ansi_bright_white: hex("#e5e5e5"),
            }
        }
    }

    fn from_theme(theme: &ColorTheme, base: &WorkbenchThemeStyles) -> Self {
        let fb = Self::derived(base, theme.kind.is_light());
        let background = pick_token(theme, &["terminal.background"], fb.background);
        let foreground = pick_token(theme, &["terminal.foreground"], fb.foreground);
        Self {
            background,
            foreground,
            border: pick_token(theme, &["terminal.border", "panel.border"], fb.border),
            selection_background: pick_token(
                theme,
                &["terminal.selectionBackground", "editor.selectionBackground"],
                fb.selection_background,
            ),
            selection_foreground: pick_token_opt(theme, &["terminal.selectionForeground"]),
            inactive_selection_background: pick_token(
                theme,
                &[
                    "terminal.inactiveSelectionBackground",
                    "editor.inactiveSelectionBackground",
                ],
                fb.inactive_selection_background,
            ),
            cursor_foreground: pick_token(theme, &["terminalCursor.foreground"], foreground),
            cursor_background: pick_token(theme, &["terminalCursor.background"], background),
            find_match_background: pick_token(
                theme,
                &["terminal.findMatchBackground", "editor.findMatchBackground"],
                fb.find_match_background,
            ),
            find_match_border: pick_token_opt(theme, &["terminal.findMatchBorder"]),
            find_match_highlight_background: pick_token(
                theme,
                &[
                    "terminal.findMatchHighlightBackground",
                    "editor.findMatchHighlightBackground",
                ],
                fb.find_match_highlight_background,
            ),
            drop_background: pick_token(
                theme,
                &["terminal.dropBackground", "editorGroup.dropBackground"],
                fb.drop_background,
            ),
            command_decoration_default: pick_token(
                theme,
                &["terminalCommandDecoration.defaultBackground"],
                fb.command_decoration_default,
            ),
            command_decoration_success: pick_token(
                theme,
                &["terminalCommandDecoration.successBackground"],
                fb.command_decoration_success,
            ),
            command_decoration_error: pick_token(
                theme,
                &["terminalCommandDecoration.errorBackground"],
                fb.command_decoration_error,
            ),
            ansi_black: pick_token(theme, &["terminal.ansiBlack"], fb.ansi_black),
            ansi_red: pick_token(theme, &["terminal.ansiRed"], fb.ansi_red),
            ansi_green: pick_token(theme, &["terminal.ansiGreen"], fb.ansi_green),
            ansi_yellow: pick_token(theme, &["terminal.ansiYellow"], fb.ansi_yellow),
            ansi_blue: pick_token(theme, &["terminal.ansiBlue"], fb.ansi_blue),
            ansi_magenta: pick_token(theme, &["terminal.ansiMagenta"], fb.ansi_magenta),
            ansi_cyan: pick_token(theme, &["terminal.ansiCyan"], fb.ansi_cyan),
            ansi_white: pick_token(theme, &["terminal.ansiWhite"], fb.ansi_white),
            ansi_bright_black: pick_token(
                theme,
                &["terminal.ansiBrightBlack"],
                fb.ansi_bright_black,
            ),
            ansi_bright_red: pick_token(theme, &["terminal.ansiBrightRed"], fb.ansi_bright_red),
            ansi_bright_green: pick_token(
                theme,
                &["terminal.ansiBrightGreen"],
                fb.ansi_bright_green,
            ),
            ansi_bright_yellow: pick_token(
                theme,
                &["terminal.ansiBrightYellow"],
                fb.ansi_bright_yellow,
            ),
            ansi_bright_blue: pick_token(theme, &["terminal.ansiBrightBlue"], fb.ansi_bright_blue),
            ansi_bright_magenta: pick_token(
                theme,
                &["terminal.ansiBrightMagenta"],
                fb.ansi_bright_magenta,
            ),
            ansi_bright_cyan: pick_token(theme, &["terminal.ansiBrightCyan"], fb.ansi_bright_cyan),
            ansi_bright_white: pick_token(
                theme,
                &["terminal.ansiBrightWhite"],
                fb.ansi_bright_white,
            ),
        }
    }
}

/// VS Code `diffEditor.*`, `diffEditorGutter.*`, `diffEditorOverview.*`, and `merge.*` colors.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct DiffEditorColors {
    pub inserted_text_bg: Rgba,
    pub removed_text_bg: Rgba,
    pub inserted_line_bg: Rgba,
    pub removed_line_bg: Rgba,
    pub inserted_text_border: Option<Rgba>,
    pub removed_text_border: Option<Rgba>,
    pub border: Rgba,
    pub diagonal_fill: Rgba,
    pub unchanged_region_bg: Rgba,
    pub unchanged_region_fg: Rgba,
    pub unchanged_region_shadow: Rgba,
    pub unchanged_code_bg: Rgba,
    pub move_border: Rgba,
    pub move_active_border: Rgba,
    pub gutter_inserted_line_bg: Rgba,
    pub gutter_removed_line_bg: Rgba,
    pub overview_inserted_fg: Rgba,
    pub overview_removed_fg: Rgba,
    pub merge_current_header_bg: Rgba,
    pub merge_current_content_bg: Rgba,
    pub merge_incoming_header_bg: Rgba,
    pub merge_incoming_content_bg: Rgba,
    pub merge_common_header_bg: Rgba,
    pub merge_common_content_bg: Rgba,
    pub merge_border: Option<Rgba>,
    pub merge_editor_change_bg: Rgba,
}

impl DiffEditorColors {
    fn derived(base: &WorkbenchThemeStyles, is_light: bool) -> Self {
        if is_light {
            let inserted = hex("#9ccc2c40");
            let removed = hex("#ff000033");
            Self {
                inserted_text_bg: inserted,
                removed_text_bg: removed,
                inserted_line_bg: hex("#9bb95533"),
                removed_line_bg: hex("#ff000033"),
                inserted_text_border: None,
                removed_text_border: None,
                border: base.editor_gutter_border,
                diagonal_fill: hex("#22222233"),
                unchanged_region_bg: base.sidebar_bg,
                unchanged_region_fg: base.sidebar_fg,
                unchanged_region_shadow: hex("#dddddd"),
                unchanged_code_bg: hex("#b8b8b829"),
                move_border: hex("#a9a9a99c"),
                move_active_border: hex("#ffa500"),
                gutter_inserted_line_bg: hex("#9bb95533"),
                gutter_removed_line_bg: hex("#ff000033"),
                overview_inserted_fg: hex("#9ccc2c80"),
                overview_removed_fg: hex("#ff000080"),
                merge_current_header_bg: hex("#40c8ae80"),
                merge_current_content_bg: hex("#40c8ae33"),
                merge_incoming_header_bg: hex("#40a6ff80"),
                merge_incoming_content_bg: hex("#40a6ff33"),
                merge_common_header_bg: hex("#60606066"),
                merge_common_content_bg: hex("#60606029"),
                merge_border: None,
                merge_editor_change_bg: hex("#9bb95533"),
            }
        } else {
            let inserted = hex("#9ccc2c33");
            let removed = hex("#ff000033");
            Self {
                inserted_text_bg: inserted,
                removed_text_bg: removed,
                inserted_line_bg: hex("#9bb95533"),
                removed_line_bg: hex("#ff000033"),
                inserted_text_border: None,
                removed_text_border: None,
                border: base.editor_gutter_border,
                diagonal_fill: hex("#cccccc33"),
                unchanged_region_bg: base.sidebar_bg,
                unchanged_region_fg: base.sidebar_fg,
                unchanged_region_shadow: hex("#000000"),
                unchanged_code_bg: hex("#74747429"),
                move_border: hex("#a9a9a99c"),
                move_active_border: hex("#ffa500"),
                gutter_inserted_line_bg: hex("#9bb95533"),
                gutter_removed_line_bg: hex("#ff000033"),
                overview_inserted_fg: hex("#9ccc2c80"),
                overview_removed_fg: hex("#ff000080"),
                merge_current_header_bg: hex("#40c8ae80"),
                merge_current_content_bg: hex("#40c8ae33"),
                merge_incoming_header_bg: hex("#40a6ff80"),
                merge_incoming_content_bg: hex("#40a6ff33"),
                merge_common_header_bg: hex("#60606066"),
                merge_common_content_bg: hex("#60606029"),
                merge_border: None,
                merge_editor_change_bg: hex("#9bb95533"),
            }
        }
    }

    fn from_theme(theme: &ColorTheme, base: &WorkbenchThemeStyles) -> Self {
        let fb = Self::derived(base, theme.kind.is_light());
        let inserted_text_bg =
            pick_token(theme, &["diffEditor.insertedTextBackground"], fb.inserted_text_bg);
        let removed_text_bg =
            pick_token(theme, &["diffEditor.removedTextBackground"], fb.removed_text_bg);
        let inserted_line_bg = pick_token(
            theme,
            &[
                "diffEditor.insertedLineBackground",
                "diffEditor.insertedTextBackground",
            ],
            fb.inserted_line_bg,
        );
        let removed_line_bg = pick_token(
            theme,
            &[
                "diffEditor.removedLineBackground",
                "diffEditor.removedTextBackground",
            ],
            fb.removed_line_bg,
        );
        Self {
            inserted_text_bg,
            removed_text_bg,
            inserted_line_bg,
            removed_line_bg,
            inserted_text_border: pick_token_opt(theme, &["diffEditor.insertedTextBorder"]),
            removed_text_border: pick_token_opt(theme, &["diffEditor.removedTextBorder"]),
            border: pick_token(theme, &["diffEditor.border", "editorGroup.border"], fb.border),
            diagonal_fill: pick_token(theme, &["diffEditor.diagonalFill"], fb.diagonal_fill),
            unchanged_region_bg: pick_token(
                theme,
                &["diffEditor.unchangedRegionBackground"],
                fb.unchanged_region_bg,
            ),
            unchanged_region_fg: pick_token(
                theme,
                &["diffEditor.unchangedRegionForeground", "foreground"],
                fb.unchanged_region_fg,
            ),
            unchanged_region_shadow: pick_token(
                theme,
                &["diffEditor.unchangedRegionShadow", "widget.shadow"],
                fb.unchanged_region_shadow,
            ),
            unchanged_code_bg: pick_token(
                theme,
                &["diffEditor.unchangedCodeBackground"],
                fb.unchanged_code_bg,
            ),
            move_border: pick_token(theme, &["diffEditor.move.border"], fb.move_border),
            move_active_border: pick_token(
                theme,
                &["diffEditor.moveActive.border"],
                fb.move_active_border,
            ),
            gutter_inserted_line_bg: pick_token(
                theme,
                &["diffEditorGutter.insertedLineBackground"],
                inserted_line_bg,
            ),
            gutter_removed_line_bg: pick_token(
                theme,
                &["diffEditorGutter.removedLineBackground"],
                removed_line_bg,
            ),
            overview_inserted_fg: pick_token(
                theme,
                &["diffEditorOverview.insertedForeground"],
                fb.overview_inserted_fg,
            ),
            overview_removed_fg: pick_token(
                theme,
                &["diffEditorOverview.removedForeground"],
                fb.overview_removed_fg,
            ),
            merge_current_header_bg: pick_token(
                theme,
                &["merge.currentHeaderBackground"],
                fb.merge_current_header_bg,
            ),
            merge_current_content_bg: pick_token(
                theme,
                &["merge.currentContentBackground"],
                fb.merge_current_content_bg,
            ),
            merge_incoming_header_bg: pick_token(
                theme,
                &["merge.incomingHeaderBackground"],
                fb.merge_incoming_header_bg,
            ),
            merge_incoming_content_bg: pick_token(
                theme,
                &["merge.incomingContentBackground"],
                fb.merge_incoming_content_bg,
            ),
            merge_common_header_bg: pick_token(
                theme,
                &["merge.commonHeaderBackground"],
                fb.merge_common_header_bg,
            ),
            merge_common_content_bg: pick_token(
                theme,
                &["merge.commonContentBackground"],
                fb.merge_common_content_bg,
            ),
            merge_border: pick_token_opt(theme, &["merge.border"]),
            merge_editor_change_bg: pick_token(
                theme,
                &["mergeEditor.change.background"],
                fb.merge_editor_change_bg,
            ),
        }
    }
}

/// VS Code `gitDecoration.*` resource colors for Explorer, SCM, and tabs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct GitDecorationColors {
    pub added: Rgba,
    pub modified: Rgba,
    pub deleted: Rgba,
    pub renamed: Rgba,
    pub untracked: Rgba,
    pub ignored: Rgba,
    pub conflicting: Rgba,
    pub stage_modified: Rgba,
    pub stage_deleted: Rgba,
    pub stage_renamed: Rgba,
    pub submodule: Rgba,
}

impl GitDecorationColors {
    fn derived(is_light: bool) -> Self {
        if is_light {
            Self {
                added: hex("#587c0c"),
                modified: hex("#895503"),
                deleted: hex("#ad0707"),
                renamed: hex("#007100"),
                untracked: hex("#007100"),
                ignored: hex("#8e8e90"),
                conflicting: hex("#ad0707"),
                stage_modified: hex("#895503"),
                stage_deleted: hex("#ad0707"),
                stage_renamed: hex("#007100"),
                submodule: hex("#1258a7"),
            }
        } else {
            Self {
                added: hex("#81b88b"),
                modified: hex("#e2c08d"),
                deleted: hex("#c74e39"),
                renamed: hex("#73c991"),
                untracked: hex("#73c991"),
                ignored: hex("#8c8c8c"),
                conflicting: hex("#e4676b"),
                stage_modified: hex("#e2c08d"),
                stage_deleted: hex("#c74e39"),
                stage_renamed: hex("#73c991"),
                submodule: hex("#8db9e2"),
            }
        }
    }

    fn from_theme(theme: &ColorTheme) -> Self {
        let fb = Self::derived(theme.kind.is_light());
        let renamed = pick_token(theme, &["gitDecoration.renamedResourceForeground"], fb.renamed);
        Self {
            added: pick_token(theme, &["gitDecoration.addedResourceForeground"], fb.added),
            modified: pick_token(
                theme,
                &["gitDecoration.modifiedResourceForeground"],
                fb.modified,
            ),
            deleted: pick_token(theme, &["gitDecoration.deletedResourceForeground"], fb.deleted),
            renamed,
            untracked: pick_token(
                theme,
                &["gitDecoration.untrackedResourceForeground"],
                fb.untracked,
            ),
            ignored: pick_token(theme, &["gitDecoration.ignoredResourceForeground"], fb.ignored),
            conflicting: pick_token(
                theme,
                &["gitDecoration.conflictingResourceForeground"],
                fb.conflicting,
            ),
            stage_modified: pick_token(
                theme,
                &["gitDecoration.stageModifiedResourceForeground"],
                fb.stage_modified,
            ),
            stage_deleted: pick_token(
                theme,
                &["gitDecoration.stageDeletedResourceForeground"],
                fb.stage_deleted,
            ),
            stage_renamed: pick_token(
                theme,
                &["gitDecoration.stageRenamedResourceForeground"],
                renamed,
            ),
            submodule: pick_token(
                theme,
                &["gitDecoration.submoduleResourceForeground"],
                fb.submodule,
            ),
        }
    }
}

/// VS Code `editorBracketHighlight.*`, `editorGutter.*`, `editorOverviewRuler.*`,
/// `editorIndentGuide.*`, and extended editor decoration color tokens.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct EditorDecorationColors {
    // Bracket pair colorization & guides
    pub bracket_foreground: [Rgba; 6],
    pub bracket_unexpected_foreground: Rgba,
    pub bracket_pair_guide: [Rgba; 6],
    pub bracket_pair_guide_active: [Rgba; 6],
    pub bracket_match_bg: Rgba,
    pub bracket_match_border: Rgba,

    // Editor gutter
    pub gutter_added_bg: Rgba,
    pub gutter_modified_bg: Rgba,
    pub gutter_deleted_bg: Rgba,
    pub gutter_folding_control_fg: Rgba,
    pub gutter_comment_range_fg: Rgba,
    pub gutter_comment_glyph_fg: Rgba,

    // Overview ruler
    pub overview_ruler_border: Rgba,
    pub overview_ruler_bg: Rgba,
    pub overview_ruler_find_match: Rgba,
    pub overview_ruler_selection_highlight: Rgba,
    pub overview_ruler_word_highlight: Rgba,
    pub overview_ruler_word_highlight_strong: Rgba,
    pub overview_ruler_modified: Rgba,
    pub overview_ruler_added: Rgba,
    pub overview_ruler_deleted: Rgba,
    pub overview_ruler_error: Rgba,
    pub overview_ruler_warning: Rgba,
    pub overview_ruler_info: Rgba,
    pub overview_ruler_bracket_match: Rgba,
    pub overview_ruler_range_highlight: Rgba,

    // Indent guides (supports both modern `background1..6` and legacy `background`)
    pub indent_guide_bg: [Rgba; 6],
    pub indent_guide_active_bg: [Rgba; 6],

    // Whitespace, rulers, CodeLens, inlay hints, ghost text, links, lightbulb
    pub whitespace_fg: Rgba,
    pub ruler_fg: Rgba,
    pub codelens_fg: Rgba,
    pub inlay_hint_fg: Rgba,
    pub inlay_hint_bg: Rgba,
    pub inlay_hint_type_fg: Rgba,
    pub inlay_hint_type_bg: Rgba,
    pub inlay_hint_parameter_fg: Rgba,
    pub inlay_hint_parameter_bg: Rgba,
    pub ghost_text_fg: Rgba,
    pub ghost_text_bg: Option<Rgba>,
    pub link_active_fg: Rgba,
    pub lightbulb_fg: Rgba,
    pub lightbulb_autofix_fg: Rgba,

    // Editor highlight, folding, sticky scroll, diagnostic borders
    pub selection_highlight_bg: Rgba,
    pub selection_highlight_border: Option<Rgba>,
    pub word_highlight_bg: Rgba,
    pub word_highlight_strong_bg: Rgba,
    pub word_highlight_border: Option<Rgba>,
    pub line_highlight_border: Option<Rgba>,
    pub range_highlight_bg: Rgba,
    pub find_match_border: Option<Rgba>,
    pub find_range_highlight_bg: Rgba,
    pub hover_highlight_bg: Rgba,
    pub fold_bg: Rgba,
    pub sticky_scroll_bg: Rgba,
    pub sticky_scroll_border: Rgba,
    pub sticky_scroll_hover_bg: Rgba,
    pub error_border: Option<Rgba>,
    pub warning_border: Option<Rgba>,
    pub info_border: Option<Rgba>,
    pub hint_border: Option<Rgba>,
    pub unnecessary_code_opacity: Option<Rgba>,
    pub linked_editing_bg: Rgba,
    pub snippet_tabstop_highlight_bg: Rgba,
    pub snippet_final_tabstop_highlight_border: Rgba,
    pub unicode_highlight_border: Rgba,
}

impl EditorDecorationColors {
    /// Return the bracket color for nesting depth `level` (wrapping modulo 6).
    pub fn bracket_color(&self, level: usize) -> Rgba {
        self.bracket_foreground[level % 6]
    }

    /// Return the indent guide color for nesting depth `level` (wrapping modulo 6).
    pub fn indent_guide_color(&self, level: usize, active: bool) -> Rgba {
        if active {
            self.indent_guide_active_bg[level % 6]
        } else {
            self.indent_guide_bg[level % 6]
        }
    }

    fn derived(base: &WorkbenchThemeStyles, is_light: bool) -> Self {
        if is_light {
            let guide = hex("#d3d3d3");
            let active_guide = hex("#939393");
            let transparent = Rgba::new(0.0, 0.0, 0.0, 0.0);
            Self {
                bracket_foreground: [
                    hex("#0431fa"),
                    hex("#319331"),
                    hex("#7b3814"),
                    hex("#0431fa"),
                    hex("#319331"),
                    hex("#7b3814"),
                ],
                bracket_unexpected_foreground: hex("#ff1212cc"),
                bracket_pair_guide: [transparent; 6],
                bracket_pair_guide_active: [transparent; 6],
                bracket_match_bg: hex("#0064001a"),
                bracket_match_border: hex("#b9b9b9"),
                gutter_added_bg: hex("#48985d"),
                gutter_modified_bg: hex("#2090d3"),
                gutter_deleted_bg: hex("#e51400"),
                gutter_folding_control_fg: hex("#424242"),
                gutter_comment_range_fg: hex("#d5d8e9"),
                gutter_comment_glyph_fg: base.editor_foreground,
                overview_ruler_border: hex("#7f7f7f4d"),
                overview_ruler_bg: base.editor_background,
                overview_ruler_find_match: hex("#d186167e"),
                overview_ruler_selection_highlight: hex("#a0a0a0cc"),
                overview_ruler_word_highlight: hex("#a0a0a0cc"),
                overview_ruler_word_highlight_strong: hex("#c0a0c0cc"),
                overview_ruler_modified: hex("#1b81a899"),
                overview_ruler_added: hex("#48985d99"),
                overview_ruler_deleted: hex("#e5140099"),
                overview_ruler_error: hex("#ff1212b3"),
                overview_ruler_warning: base.editor_warning_foreground,
                overview_ruler_info: base.editor_info_foreground,
                overview_ruler_bracket_match: hex("#a0a0a0"),
                overview_ruler_range_highlight: hex("#007acc99"),
                indent_guide_bg: [guide; 6],
                indent_guide_active_bg: [active_guide; 6],
                whitespace_fg: hex("#33333333"),
                ruler_fg: hex("#d3d3d3"),
                codelens_fg: hex("#919191"),
                inlay_hint_fg: hex("#969696"),
                inlay_hint_bg: hex("#c4c4c41a"),
                inlay_hint_type_fg: hex("#969696"),
                inlay_hint_type_bg: hex("#c4c4c41a"),
                inlay_hint_parameter_fg: hex("#969696"),
                inlay_hint_parameter_bg: hex("#c4c4c41a"),
                ghost_text_fg: hex("#00000077"),
                ghost_text_bg: None,
                link_active_fg: hex("#0000ff"),
                lightbulb_fg: hex("#ddb100"),
                lightbulb_autofix_fg: hex("#007acc"),
                selection_highlight_bg: hex("#add6ff80"),
                selection_highlight_border: None,
                word_highlight_bg: hex("#57575740"),
                word_highlight_strong_bg: hex("#0e639c40"),
                word_highlight_border: None,
                line_highlight_border: None,
                range_highlight_bg: hex("#fdff0033"),
                find_match_border: None,
                find_range_highlight_bg: hex("#b4b4b44d"),
                hover_highlight_bg: hex("#add6ff26"),
                fold_bg: hex("#add6ff4d"),
                sticky_scroll_bg: base.editor_background,
                sticky_scroll_border: base.editor_gutter_border,
                sticky_scroll_hover_bg: base.list_hover_bg,
                error_border: None,
                warning_border: None,
                info_border: None,
                hint_border: None,
                unnecessary_code_opacity: None,
                linked_editing_bg: hex("#ff00004d"),
                snippet_tabstop_highlight_bg: hex("#0a326433"),
                snippet_final_tabstop_highlight_border: hex("#0a326480"),
                unicode_highlight_border: hex("#cea33d"),
            }
        } else {
            let guide = hex("#404040");
            let active_guide = hex("#707070");
            let transparent = Rgba::new(0.0, 0.0, 0.0, 0.0);
            Self {
                bracket_foreground: [
                    hex("#ffd700"),
                    hex("#da70d6"),
                    hex("#179fff"),
                    hex("#ffd700"),
                    hex("#da70d6"),
                    hex("#179fff"),
                ],
                bracket_unexpected_foreground: hex("#ff1212cc"),
                bracket_pair_guide: [transparent; 6],
                bracket_pair_guide_active: [transparent; 6],
                bracket_match_bg: hex("#0064001a"),
                bracket_match_border: hex("#888888"),
                gutter_added_bg: hex("#487e02"),
                gutter_modified_bg: hex("#1b81a8"),
                gutter_deleted_bg: hex("#f14c4c"),
                gutter_folding_control_fg: hex("#c5c5c5"),
                gutter_comment_range_fg: hex("#37373d"),
                gutter_comment_glyph_fg: base.editor_foreground,
                overview_ruler_border: hex("#7f7f7f4d"),
                overview_ruler_bg: base.editor_background,
                overview_ruler_find_match: hex("#d186167e"),
                overview_ruler_selection_highlight: hex("#a0a0a0cc"),
                overview_ruler_word_highlight: hex("#a0a0a0cc"),
                overview_ruler_word_highlight_strong: hex("#c0a0c0cc"),
                overview_ruler_modified: hex("#1b81a899"),
                overview_ruler_added: hex("#487e0299"),
                overview_ruler_deleted: hex("#f14c4c99"),
                overview_ruler_error: hex("#ff1212b3"),
                overview_ruler_warning: base.editor_warning_foreground,
                overview_ruler_info: base.editor_info_foreground,
                overview_ruler_bracket_match: hex("#a0a0a0"),
                overview_ruler_range_highlight: hex("#007acc99"),
                indent_guide_bg: [guide; 6],
                indent_guide_active_bg: [active_guide; 6],
                whitespace_fg: hex("#e3e4e229"),
                ruler_fg: hex("#5a5a5a"),
                codelens_fg: hex("#999999"),
                inlay_hint_fg: hex("#969696"),
                inlay_hint_bg: hex("#4d4d4d1a"),
                inlay_hint_type_fg: hex("#969696"),
                inlay_hint_type_bg: hex("#4d4d4d1a"),
                inlay_hint_parameter_fg: hex("#969696"),
                inlay_hint_parameter_bg: hex("#4d4d4d1a"),
                ghost_text_fg: hex("#ffffff56"),
                ghost_text_bg: None,
                link_active_fg: hex("#4e94ce"),
                lightbulb_fg: hex("#ffcc00"),
                lightbulb_autofix_fg: hex("#75beff"),
                selection_highlight_bg: hex("#add6ff26"),
                selection_highlight_border: None,
                word_highlight_bg: hex("#575757b8"),
                word_highlight_strong_bg: hex("#004972b8"),
                word_highlight_border: None,
                line_highlight_border: None,
                range_highlight_bg: hex("#ffffff0b"),
                find_match_border: None,
                find_range_highlight_bg: hex("#3a3d4166"),
                hover_highlight_bg: hex("#264f7840"),
                fold_bg: hex("#264f784d"),
                sticky_scroll_bg: base.editor_background,
                sticky_scroll_border: base.editor_gutter_border,
                sticky_scroll_hover_bg: base.list_hover_bg,
                error_border: None,
                warning_border: None,
                info_border: None,
                hint_border: None,
                unnecessary_code_opacity: None,
                linked_editing_bg: hex("#ff00004d"),
                snippet_tabstop_highlight_bg: hex("#7c7c7c4d"),
                snippet_final_tabstop_highlight_border: hex("#525252"),
                unicode_highlight_border: hex("#bd9b03"),
            }
        }
    }

    fn from_theme(theme: &ColorTheme, base: &WorkbenchThemeStyles) -> Self {
        let fb = Self::derived(base, theme.kind.is_light());
        const BRACKET_FG_KEYS: [&str; 6] = [
            "editorBracketHighlight.foreground1",
            "editorBracketHighlight.foreground2",
            "editorBracketHighlight.foreground3",
            "editorBracketHighlight.foreground4",
            "editorBracketHighlight.foreground5",
            "editorBracketHighlight.foreground6",
        ];
        const GUIDE_KEYS: [&str; 6] = [
            "editorBracketPairGuide.background1",
            "editorBracketPairGuide.background2",
            "editorBracketPairGuide.background3",
            "editorBracketPairGuide.background4",
            "editorBracketPairGuide.background5",
            "editorBracketPairGuide.background6",
        ];
        const GUIDE_ACTIVE_KEYS: [&str; 6] = [
            "editorBracketPairGuide.activeBackground1",
            "editorBracketPairGuide.activeBackground2",
            "editorBracketPairGuide.activeBackground3",
            "editorBracketPairGuide.activeBackground4",
            "editorBracketPairGuide.activeBackground5",
            "editorBracketPairGuide.activeBackground6",
        ];
        const INDENT_KEYS: [&str; 6] = [
            "editorIndentGuide.background1",
            "editorIndentGuide.background2",
            "editorIndentGuide.background3",
            "editorIndentGuide.background4",
            "editorIndentGuide.background5",
            "editorIndentGuide.background6",
        ];
        const INDENT_ACTIVE_KEYS: [&str; 6] = [
            "editorIndentGuide.activeBackground1",
            "editorIndentGuide.activeBackground2",
            "editorIndentGuide.activeBackground3",
            "editorIndentGuide.activeBackground4",
            "editorIndentGuide.activeBackground5",
            "editorIndentGuide.activeBackground6",
        ];

        let mut bracket_foreground = fb.bracket_foreground;
        let mut bracket_pair_guide = fb.bracket_pair_guide;
        let mut bracket_pair_guide_active = fb.bracket_pair_guide_active;
        let mut indent_guide_bg = fb.indent_guide_bg;
        let mut indent_guide_active_bg = fb.indent_guide_active_bg;
        let legacy_indent = WorkbenchThemeStyles::resolve_opt(theme, "editorIndentGuide.background");
        let legacy_indent_active =
            WorkbenchThemeStyles::resolve_opt(theme, "editorIndentGuide.activeBackground");

        for i in 0..6 {
            bracket_foreground[i] =
                pick_token(theme, &[BRACKET_FG_KEYS[i]], fb.bracket_foreground[i]);
            bracket_pair_guide[i] =
                pick_token(theme, &[GUIDE_KEYS[i]], fb.bracket_pair_guide[i]);
            bracket_pair_guide_active[i] = pick_token(
                theme,
                &[GUIDE_ACTIVE_KEYS[i]],
                fb.bracket_pair_guide_active[i],
            );
            indent_guide_bg[i] = pick_token(
                theme,
                &[INDENT_KEYS[i]],
                legacy_indent.unwrap_or(fb.indent_guide_bg[i]),
            );
            indent_guide_active_bg[i] = pick_token(
                theme,
                &[INDENT_ACTIVE_KEYS[i]],
                legacy_indent_active.unwrap_or(fb.indent_guide_active_bg[i]),
            );
        }

        let inlay_hint_fg =
            pick_token(theme, &["editorInlayHint.foreground"], fb.inlay_hint_fg);
        let inlay_hint_bg =
            pick_token(theme, &["editorInlayHint.background"], fb.inlay_hint_bg);

        Self {
            bracket_foreground,
            bracket_unexpected_foreground: pick_token(
                theme,
                &["editorBracketHighlight.unexpectedBracket.foreground"],
                fb.bracket_unexpected_foreground,
            ),
            bracket_pair_guide,
            bracket_pair_guide_active,
            bracket_match_bg: pick_token(
                theme,
                &["editorBracketMatch.background"],
                fb.bracket_match_bg,
            ),
            bracket_match_border: pick_token(
                theme,
                &["editorBracketMatch.border"],
                fb.bracket_match_border,
            ),
            gutter_added_bg: pick_token(
                theme,
                &["editorGutter.addedBackground"],
                fb.gutter_added_bg,
            ),
            gutter_modified_bg: pick_token(
                theme,
                &["editorGutter.modifiedBackground"],
                fb.gutter_modified_bg,
            ),
            gutter_deleted_bg: pick_token(
                theme,
                &["editorGutter.deletedBackground"],
                fb.gutter_deleted_bg,
            ),
            gutter_folding_control_fg: pick_token(
                theme,
                &["editorGutter.foldingControlForeground", "icon.foreground"],
                fb.gutter_folding_control_fg,
            ),
            gutter_comment_range_fg: pick_token(
                theme,
                &["editorGutter.commentRangeForeground"],
                fb.gutter_comment_range_fg,
            ),
            gutter_comment_glyph_fg: pick_token(
                theme,
                &["editorGutter.commentGlyphForeground"],
                fb.gutter_comment_glyph_fg,
            ),
            overview_ruler_border: pick_token(
                theme,
                &["editorOverviewRuler.border"],
                fb.overview_ruler_border,
            ),
            overview_ruler_bg: pick_token(
                theme,
                &["editorOverviewRuler.background", "editor.background"],
                fb.overview_ruler_bg,
            ),
            overview_ruler_find_match: pick_token(
                theme,
                &["editorOverviewRuler.findMatchForeground"],
                fb.overview_ruler_find_match,
            ),
            overview_ruler_selection_highlight: pick_token(
                theme,
                &["editorOverviewRuler.selectionHighlightForeground"],
                fb.overview_ruler_selection_highlight,
            ),
            overview_ruler_word_highlight: pick_token(
                theme,
                &["editorOverviewRuler.wordHighlightForeground"],
                fb.overview_ruler_word_highlight,
            ),
            overview_ruler_word_highlight_strong: pick_token(
                theme,
                &["editorOverviewRuler.wordHighlightStrongForeground"],
                fb.overview_ruler_word_highlight_strong,
            ),
            overview_ruler_modified: pick_token(
                theme,
                &["editorOverviewRuler.modifiedForeground"],
                fb.overview_ruler_modified,
            ),
            overview_ruler_added: pick_token(
                theme,
                &["editorOverviewRuler.addedForeground"],
                fb.overview_ruler_added,
            ),
            overview_ruler_deleted: pick_token(
                theme,
                &["editorOverviewRuler.deletedForeground"],
                fb.overview_ruler_deleted,
            ),
            overview_ruler_error: pick_token(
                theme,
                &[
                    "editorOverviewRuler.errorForeground",
                    "editorError.foreground",
                ],
                fb.overview_ruler_error,
            ),
            overview_ruler_warning: pick_token(
                theme,
                &[
                    "editorOverviewRuler.warningForeground",
                    "editorWarning.foreground",
                ],
                fb.overview_ruler_warning,
            ),
            overview_ruler_info: pick_token(
                theme,
                &[
                    "editorOverviewRuler.infoForeground",
                    "editorInfo.foreground",
                ],
                fb.overview_ruler_info,
            ),
            overview_ruler_bracket_match: pick_token(
                theme,
                &["editorOverviewRuler.bracketMatchForeground"],
                fb.overview_ruler_bracket_match,
            ),
            overview_ruler_range_highlight: pick_token(
                theme,
                &["editorOverviewRuler.rangeHighlightForeground"],
                fb.overview_ruler_range_highlight,
            ),
            indent_guide_bg,
            indent_guide_active_bg,
            whitespace_fg: pick_token(theme, &["editorWhitespace.foreground"], fb.whitespace_fg),
            ruler_fg: pick_token(theme, &["editorRuler.foreground"], fb.ruler_fg),
            codelens_fg: pick_token(theme, &["editorCodeLens.foreground"], fb.codelens_fg),
            inlay_hint_fg,
            inlay_hint_bg,
            inlay_hint_type_fg: pick_token(
                theme,
                &["editorInlayHint.typeForeground"],
                inlay_hint_fg,
            ),
            inlay_hint_type_bg: pick_token(
                theme,
                &["editorInlayHint.typeBackground"],
                inlay_hint_bg,
            ),
            inlay_hint_parameter_fg: pick_token(
                theme,
                &["editorInlayHint.parameterForeground"],
                inlay_hint_fg,
            ),
            inlay_hint_parameter_bg: pick_token(
                theme,
                &["editorInlayHint.parameterBackground"],
                inlay_hint_bg,
            ),
            ghost_text_fg: pick_token(theme, &["editorGhostText.foreground"], fb.ghost_text_fg),
            ghost_text_bg: pick_token_opt(theme, &["editorGhostText.background"]),
            link_active_fg: pick_token(
                theme,
                &["editorLink.activeForeground", "textLink.activeForeground"],
                fb.link_active_fg,
            ),
            lightbulb_fg: pick_token(theme, &["editorLightBulb.foreground"], fb.lightbulb_fg),
            lightbulb_autofix_fg: pick_token(
                theme,
                &["editorLightBulbAutoFix.foreground"],
                fb.lightbulb_autofix_fg,
            ),
            selection_highlight_bg: pick_token(
                theme,
                &["editor.selectionHighlightBackground"],
                fb.selection_highlight_bg,
            ),
            selection_highlight_border: pick_token_opt(
                theme,
                &["editor.selectionHighlightBorder"],
            ),
            word_highlight_bg: pick_token(
                theme,
                &["editor.wordHighlightBackground"],
                fb.word_highlight_bg,
            ),
            word_highlight_strong_bg: pick_token(
                theme,
                &["editor.wordHighlightStrongBackground"],
                fb.word_highlight_strong_bg,
            ),
            word_highlight_border: pick_token_opt(theme, &["editor.wordHighlightBorder"]),
            line_highlight_border: pick_token_opt(theme, &["editor.lineHighlightBorder"]),
            range_highlight_bg: pick_token(
                theme,
                &["editor.rangeHighlightBackground"],
                fb.range_highlight_bg,
            ),
            find_match_border: pick_token_opt(theme, &["editor.findMatchBorder"]),
            find_range_highlight_bg: pick_token(
                theme,
                &["editor.findRangeHighlightBackground"],
                fb.find_range_highlight_bg,
            ),
            hover_highlight_bg: pick_token(
                theme,
                &["editor.hoverHighlightBackground"],
                fb.hover_highlight_bg,
            ),
            fold_bg: pick_token(theme, &["editor.foldBackground"], fb.fold_bg),
            sticky_scroll_bg: pick_token(
                theme,
                &["editorStickyScroll.background", "editor.background"],
                fb.sticky_scroll_bg,
            ),
            sticky_scroll_border: pick_token(
                theme,
                &["editorStickyScroll.border", "editorGroup.border"],
                fb.sticky_scroll_border,
            ),
            sticky_scroll_hover_bg: pick_token(
                theme,
                &["editorStickyScrollHover.background", "list.hoverBackground"],
                fb.sticky_scroll_hover_bg,
            ),
            error_border: pick_token_opt(theme, &["editorError.border"]),
            warning_border: pick_token_opt(theme, &["editorWarning.border"]),
            info_border: pick_token_opt(theme, &["editorInfo.border"]),
            hint_border: pick_token_opt(theme, &["editorHint.border"]),
            unnecessary_code_opacity: pick_token_opt(theme, &["editorUnnecessaryCode.opacity"]),
            linked_editing_bg: pick_token(
                theme,
                &["editor.linkedEditingBackground"],
                fb.linked_editing_bg,
            ),
            snippet_tabstop_highlight_bg: pick_token(
                theme,
                &["editor.snippetTabstopHighlightBackground"],
                fb.snippet_tabstop_highlight_bg,
            ),
            snippet_final_tabstop_highlight_border: pick_token(
                theme,
                &["editor.snippetFinalTabstopHighlightBorder"],
                fb.snippet_final_tabstop_highlight_border,
            ),
            unicode_highlight_border: pick_token(
                theme,
                &["editorUnicodeHighlight.border"],
                fb.unicode_highlight_border,
            ),
        }
    }
}

/// Complete VS Code `symbolIcon.*Foreground` color palette (all 33 symbol kinds).
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct SymbolIconColors {
    pub array: Rgba,
    pub boolean: Rgba,
    pub class: Rgba,
    pub color: Rgba,
    pub constant: Rgba,
    pub constructor: Rgba,
    pub enumerator: Rgba,
    pub enumerator_member: Rgba,
    pub event: Rgba,
    pub field: Rgba,
    pub file: Rgba,
    pub folder: Rgba,
    pub function: Rgba,
    pub interface: Rgba,
    pub key: Rgba,
    pub keyword: Rgba,
    pub method: Rgba,
    pub module: Rgba,
    pub namespace: Rgba,
    pub null: Rgba,
    pub number: Rgba,
    pub object: Rgba,
    pub operator: Rgba,
    pub package: Rgba,
    pub property: Rgba,
    pub reference: Rgba,
    pub snippet: Rgba,
    pub string: Rgba,
    pub struct_: Rgba,
    pub text: Rgba,
    pub type_parameter: Rgba,
    pub unit: Rgba,
    pub variable: Rgba,
}

impl SymbolIconColors {
    /// Resolve symbol foreground color by LSP / VS Code symbol kind name (case-insensitive).
    pub fn for_kind(&self, kind: &str) -> Rgba {
        match kind.trim().to_ascii_lowercase().as_str() {
            "array" => self.array,
            "boolean" => self.boolean,
            "class" => self.class,
            "color" => self.color,
            "constant" => self.constant,
            "constructor" => self.constructor,
            "enum" | "enumerator" => self.enumerator,
            "enummember" | "enumeratormember" | "enum_member" => self.enumerator_member,
            "event" => self.event,
            "field" => self.field,
            "file" => self.file,
            "folder" => self.folder,
            "function" => self.function,
            "interface" => self.interface,
            "key" => self.key,
            "keyword" => self.keyword,
            "method" => self.method,
            "module" => self.module,
            "namespace" => self.namespace,
            "null" => self.null,
            "number" => self.number,
            "object" => self.object,
            "operator" => self.operator,
            "package" => self.package,
            "property" => self.property,
            "reference" => self.reference,
            "snippet" => self.snippet,
            "string" => self.string,
            "struct" => self.struct_,
            "typeparameter" | "type_parameter" => self.type_parameter,
            "unit" => self.unit,
            "variable" => self.variable,
            _ => self.text,
        }
    }

    fn derived(base: &WorkbenchThemeStyles, is_light: bool) -> Self {
        let fg = base.editor_foreground;
        if is_light {
            let class_col = hex("#d67e00");
            let fn_col = hex("#652d90");
            let field_col = hex("#007acc");
            Self {
                array: fg,
                boolean: fg,
                class: class_col,
                color: fg,
                constant: fg,
                constructor: fn_col,
                enumerator: class_col,
                enumerator_member: field_col,
                event: class_col,
                field: field_col,
                file: fg,
                folder: fg,
                function: fn_col,
                interface: field_col,
                key: fg,
                keyword: fg,
                method: fn_col,
                module: fg,
                namespace: fg,
                null: fg,
                number: fg,
                object: fg,
                operator: fg,
                package: fg,
                property: fg,
                reference: fg,
                snippet: fg,
                string: fg,
                struct_: fg,
                text: fg,
                type_parameter: fg,
                unit: fg,
                variable: field_col,
            }
        } else {
            let class_col = hex("#ee9d28");
            let fn_col = hex("#b180d7");
            let field_col = hex("#75beff");
            Self {
                array: fg,
                boolean: fg,
                class: class_col,
                color: fg,
                constant: fg,
                constructor: fn_col,
                enumerator: class_col,
                enumerator_member: field_col,
                event: class_col,
                field: field_col,
                file: fg,
                folder: fg,
                function: fn_col,
                interface: field_col,
                key: fg,
                keyword: fg,
                method: fn_col,
                module: fg,
                namespace: fg,
                null: fg,
                number: fg,
                object: fg,
                operator: fg,
                package: fg,
                property: fg,
                reference: fg,
                snippet: fg,
                string: fg,
                struct_: fg,
                text: fg,
                type_parameter: fg,
                unit: fg,
                variable: field_col,
            }
        }
    }

    fn from_theme(theme: &ColorTheme, base: &WorkbenchThemeStyles) -> Self {
        let fb = Self::derived(base, theme.kind.is_light());
        Self {
            array: pick_token(theme, &["symbolIcon.arrayForeground"], fb.array),
            boolean: pick_token(theme, &["symbolIcon.booleanForeground"], fb.boolean),
            class: pick_token(theme, &["symbolIcon.classForeground"], fb.class),
            color: pick_token(theme, &["symbolIcon.colorForeground"], fb.color),
            constant: pick_token(theme, &["symbolIcon.constantForeground"], fb.constant),
            constructor: pick_token(
                theme,
                &["symbolIcon.constructorForeground"],
                fb.constructor,
            ),
            enumerator: pick_token(theme, &["symbolIcon.enumeratorForeground"], fb.enumerator),
            enumerator_member: pick_token(
                theme,
                &["symbolIcon.enumeratorMemberForeground"],
                fb.enumerator_member,
            ),
            event: pick_token(theme, &["symbolIcon.eventForeground"], fb.event),
            field: pick_token(theme, &["symbolIcon.fieldForeground"], fb.field),
            file: pick_token(theme, &["symbolIcon.fileForeground"], fb.file),
            folder: pick_token(theme, &["symbolIcon.folderForeground"], fb.folder),
            function: pick_token(theme, &["symbolIcon.functionForeground"], fb.function),
            interface: pick_token(theme, &["symbolIcon.interfaceForeground"], fb.interface),
            key: pick_token(theme, &["symbolIcon.keyForeground"], fb.key),
            keyword: pick_token(theme, &["symbolIcon.keywordForeground"], fb.keyword),
            method: pick_token(theme, &["symbolIcon.methodForeground"], fb.method),
            module: pick_token(theme, &["symbolIcon.moduleForeground"], fb.module),
            namespace: pick_token(theme, &["symbolIcon.namespaceForeground"], fb.namespace),
            null: pick_token(theme, &["symbolIcon.nullForeground"], fb.null),
            number: pick_token(theme, &["symbolIcon.numberForeground"], fb.number),
            object: pick_token(theme, &["symbolIcon.objectForeground"], fb.object),
            operator: pick_token(theme, &["symbolIcon.operatorForeground"], fb.operator),
            package: pick_token(theme, &["symbolIcon.packageForeground"], fb.package),
            property: pick_token(theme, &["symbolIcon.propertyForeground"], fb.property),
            reference: pick_token(theme, &["symbolIcon.referenceForeground"], fb.reference),
            snippet: pick_token(theme, &["symbolIcon.snippetForeground"], fb.snippet),
            string: pick_token(theme, &["symbolIcon.stringForeground"], fb.string),
            struct_: pick_token(theme, &["symbolIcon.structForeground"], fb.struct_),
            text: pick_token(theme, &["symbolIcon.textForeground"], fb.text),
            type_parameter: pick_token(
                theme,
                &["symbolIcon.typeParameterForeground"],
                fb.type_parameter,
            ),
            unit: pick_token(theme, &["symbolIcon.unitForeground"], fb.unit),
            variable: pick_token(theme, &["symbolIcon.variableForeground"], fb.variable),
        }
    }
}

/// VS Code `charts.*` data visualization color palette.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct ChartColors {
    pub foreground: Rgba,
    pub lines: Rgba,
    pub red: Rgba,
    pub blue: Rgba,
    pub yellow: Rgba,
    pub orange: Rgba,
    pub green: Rgba,
    pub purple: Rgba,
}

impl ChartColors {
    fn derived(base: &WorkbenchThemeStyles, is_light: bool) -> Self {
        if is_light {
            Self {
                foreground: base.editor_foreground,
                lines: hex("#61616180"),
                red: hex("#e51400"),
                blue: hex("#1a85ff"),
                yellow: hex("#bf8803"),
                orange: hex("#d18616"),
                green: hex("#388a34"),
                purple: hex("#652d90"),
            }
        } else {
            Self {
                foreground: base.editor_foreground,
                lines: hex("#cccccc80"),
                red: hex("#f14c4c"),
                blue: hex("#3794ff"),
                yellow: hex("#cca700"),
                orange: hex("#d18616"),
                green: hex("#89d185"),
                purple: hex("#b180d7"),
            }
        }
    }

    fn from_theme(theme: &ColorTheme, base: &WorkbenchThemeStyles) -> Self {
        let fb = Self::derived(base, theme.kind.is_light());
        Self {
            foreground: pick_token(theme, &["charts.foreground", "foreground"], fb.foreground),
            lines: pick_token(theme, &["charts.lines"], fb.lines),
            red: pick_token(theme, &["charts.red", "editorError.foreground"], fb.red),
            blue: pick_token(theme, &["charts.blue", "editorInfo.foreground"], fb.blue),
            yellow: pick_token(
                theme,
                &["charts.yellow", "editorWarning.foreground"],
                fb.yellow,
            ),
            orange: pick_token(theme, &["charts.orange"], fb.orange),
            green: pick_token(theme, &["charts.green"], fb.green),
            purple: pick_token(theme, &["charts.purple"], fb.purple),
        }
    }
}

/// Interactive hover, focus, active/inactive, validation, markdown/text, toolbar, scrollbar,
/// debug, welcome, notification icon, minimap marker, and widget-foreground tokens.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct InteractiveStateColors {
    // Base UI tokens
    pub foreground: Rgba,
    pub disabled_foreground: Rgba,
    pub error_foreground: Rgba,
    pub icon_foreground: Rgba,
    pub selection_bg: Rgba,
    pub progress_bar_bg: Rgba,
    pub testing_icon_passed: Rgba,
    pub testing_icon_failed: Rgba,

    // List & Tree hover/focus/states
    pub list_hover_fg: Rgba,
    pub list_inactive_selection_bg: Rgba,
    pub list_inactive_selection_fg: Rgba,
    pub list_focus_bg: Rgba,
    pub list_focus_fg: Rgba,
    pub list_focus_outline: Rgba,
    pub list_focus_and_selection_outline: Rgba,
    pub list_highlight_fg: Rgba,
    pub list_focus_highlight_fg: Rgba,
    pub list_drop_bg: Rgba,
    pub list_error_fg: Rgba,
    pub list_warning_fg: Rgba,
    pub list_deemphasized_fg: Rgba,
    pub list_filter_match_bg: Rgba,
    pub tree_indent_guides_stroke: Rgba,

    // Button hover
    pub button_hover_bg: Rgba,
    pub button_secondary_hover_bg: Rgba,

    // Tab hover & states
    pub tab_hover_bg: Rgba,
    pub tab_hover_fg: Rgba,
    pub tab_hover_border: Option<Rgba>,
    pub tab_unfocused_hover_bg: Rgba,
    pub tab_unfocused_hover_fg: Rgba,
    pub tab_active_border: Option<Rgba>,
    pub tab_unfocused_active_bg: Rgba,
    pub tab_unfocused_active_fg: Rgba,
    pub tab_unfocused_inactive_fg: Rgba,
    pub tab_last_pinned_border: Rgba,
    pub tab_active_modified_border: Rgba,
    pub tab_inactive_modified_border: Rgba,
    pub tab_selected_bg: Rgba,
    pub tab_selected_fg: Rgba,
    pub tab_selected_border_top: Rgba,

    // Status bar item states
    pub status_bar_item_hover_fg: Rgba,
    pub status_bar_item_active_bg: Rgba,
    pub status_bar_item_prominent_bg: Rgba,
    pub status_bar_item_prominent_fg: Rgba,
    pub status_bar_item_prominent_hover_bg: Rgba,
    pub status_bar_item_error_bg: Rgba,
    pub status_bar_item_error_fg: Rgba,
    pub status_bar_item_warning_bg: Rgba,
    pub status_bar_item_warning_fg: Rgba,
    pub status_bar_no_folder_fg: Rgba,
    pub status_bar_focus_border: Rgba,

    // Scrollbar, Toolbar, Activity Bar interactive states
    pub scrollbar_slider_hover_bg: Rgba,
    pub scrollbar_slider_active_bg: Rgba,
    pub scrollbar_shadow: Rgba,
    pub toolbar_hover_bg: Rgba,
    pub toolbar_active_bg: Rgba,
    pub activity_bar_active_bg: Option<Rgba>,
    pub activity_bar_drop_border: Rgba,
    /// `tab.dragAndDropBorder`: the bar between tabs while one is dragged.
    pub tab_drag_and_drop_border: Rgba,

    // Text & Markdown rendering
    pub text_link_active_fg: Rgba,
    pub text_blockquote_bg: Rgba,
    pub text_blockquote_border: Rgba,
    pub text_code_block_bg: Rgba,
    pub text_preformat_fg: Rgba,
    pub text_preformat_bg: Rgba,
    pub text_separator_fg: Rgba,

    // Input validation banners
    pub input_validation_error_bg: Rgba,
    pub input_validation_error_border: Rgba,
    pub input_validation_error_fg: Rgba,
    pub input_validation_warning_bg: Rgba,
    pub input_validation_warning_border: Rgba,
    pub input_validation_warning_fg: Rgba,
    pub input_validation_info_bg: Rgba,
    pub input_validation_info_border: Rgba,
    pub input_validation_info_fg: Rgba,

    // Editor groups, Picker, Welcome, Debug, Hover/Suggest/Peek/Notifications/Minimap extras
    pub editor_group_empty_bg: Rgba,
    pub editor_group_drop_bg: Rgba,
    pub picker_group_border: Rgba,
    pub picker_group_fg: Rgba,
    pub welcome_tile_bg: Rgba,
    pub welcome_tile_hover_bg: Rgba,
    pub welcome_progress_fg: Rgba,
    pub debug_icon_breakpoint_fg: Rgba,
    pub debug_icon_start_fg: Rgba,
    pub debug_icon_pause_fg: Rgba,
    pub debug_icon_stop_fg: Rgba,
    pub debug_icon_restart_fg: Rgba,
    pub debug_exception_widget_bg: Rgba,
    pub debug_exception_widget_border: Rgba,
    pub hover_widget_fg: Rgba,
    pub suggest_widget_fg: Rgba,
    pub suggest_widget_highlight_fg: Rgba,
    pub suggest_widget_selected_fg: Rgba,
    pub peek_view_title_label_fg: Rgba,
    pub peek_view_title_desc_fg: Rgba,
    pub peek_view_result_selection_bg: Rgba,
    pub peek_view_result_match_highlight_bg: Rgba,
    pub peek_view_editor_match_highlight_bg: Rgba,
    pub notification_center_header_bg: Rgba,
    pub notification_center_header_fg: Rgba,
    pub notifications_error_icon_fg: Rgba,
    pub notifications_warning_icon_fg: Rgba,
    pub notifications_info_icon_fg: Rgba,
    pub minimap_find_match_highlight: Rgba,
    pub minimap_selection_highlight: Rgba,
    pub minimap_error_highlight: Rgba,
    pub minimap_warning_highlight: Rgba,
    pub minimap_gutter_added_bg: Rgba,
    pub minimap_gutter_modified_bg: Rgba,
    pub minimap_gutter_deleted_bg: Rgba,
}

impl InteractiveStateColors {
    fn derived(base: &WorkbenchThemeStyles, is_light: bool) -> Self {
        if is_light {
            Self {
                foreground: base.sidebar_fg,
                disabled_foreground: hex("#61616180"),
                error_foreground: base.editor_error_foreground,
                icon_foreground: hex("#424242"),
                selection_bg: base.editor_selection,
                progress_bar_bg: hex("#0e70c0"),
                testing_icon_passed: hex("#73c991"),
                testing_icon_failed: hex("#f14c4c"),
                list_hover_fg: base.editor_foreground,
                list_inactive_selection_bg: hex("#e4e6f1"),
                list_inactive_selection_fg: base.editor_foreground,
                list_focus_bg: base.list_active_selection_bg,
                list_focus_fg: base.chrome.list_selection_fg,
                list_focus_outline: base.focus_border,
                list_focus_and_selection_outline: base.focus_border,
                list_highlight_fg: hex("#0066bf"),
                list_focus_highlight_fg: hex("#bbe7ff"),
                list_drop_bg: hex("#d6ebff"),
                list_error_fg: hex("#b01011"),
                list_warning_fg: hex("#855f00"),
                list_deemphasized_fg: hex("#8e8e90"),
                list_filter_match_bg: hex("#ea5c0055"),
                tree_indent_guides_stroke: hex("#a9a9a9"),
                button_hover_bg: hex("#0258a8"),
                button_secondary_hover_bg: hex("#cccccc"),
                tab_hover_bg: base.tab_active_bg,
                tab_hover_fg: base.tab_active_fg,
                tab_hover_border: None,
                tab_unfocused_hover_bg: base.tab_inactive_bg,
                tab_unfocused_hover_fg: base.tab_inactive_fg,
                tab_active_border: None,
                tab_unfocused_active_bg: base.tab_active_bg,
                tab_unfocused_active_fg: hex("#333333b3"),
                tab_unfocused_inactive_fg: hex("#33333359"),
                tab_last_pinned_border: hex("#d4d4d4"),
                tab_active_modified_border: hex("#33aaee"),
                tab_inactive_modified_border: hex("#33aaee80"),
                tab_selected_bg: base.tab_active_bg,
                tab_selected_fg: base.tab_active_fg,
                tab_selected_border_top: base.chrome.tab_active_border_top,
                status_bar_item_hover_fg: base.statusbar_fg,
                status_bar_item_active_bg: hex("#ffffff2e"),
                status_bar_item_prominent_bg: hex("#0000002e"),
                status_bar_item_prominent_fg: base.statusbar_fg,
                status_bar_item_prominent_hover_bg: hex("#0000004d"),
                status_bar_item_error_bg: hex("#c72e0f"),
                status_bar_item_error_fg: hex("#ffffff"),
                status_bar_item_warning_bg: hex("#725102"),
                status_bar_item_warning_fg: hex("#ffffff"),
                status_bar_no_folder_fg: base.statusbar_fg,
                status_bar_focus_border: base.focus_border,
                scrollbar_slider_hover_bg: hex("#646464b3"),
                scrollbar_slider_active_bg: hex("#00000099"),
                scrollbar_shadow: hex("#dddddd"),
                toolbar_hover_bg: hex("#b8b8b850"),
                toolbar_active_bg: hex("#a6a6a650"),
                activity_bar_active_bg: None,
                activity_bar_drop_border: base.activity_bar_fg,
                tab_drag_and_drop_border: base.tab_active_fg,
                text_link_active_fg: base.chrome.link_fg,
                text_blockquote_bg: hex("#f2f2f2"),
                text_blockquote_border: hex("#007acc80"),
                text_code_block_bg: hex("#dcdcdc66"),
                text_preformat_fg: hex("#a31515"),
                text_preformat_bg: hex("#0000001a"),
                text_separator_fg: hex("#0000002e"),
                input_validation_error_bg: hex("#f2dede"),
                input_validation_error_border: hex("#be1100"),
                input_validation_error_fg: base.editor_foreground,
                input_validation_warning_bg: hex("#f6f5d2"),
                input_validation_warning_border: hex("#b89500"),
                input_validation_warning_fg: base.editor_foreground,
                input_validation_info_bg: hex("#d6ecf2"),
                input_validation_info_border: hex("#007acc"),
                input_validation_info_fg: base.editor_foreground,
                editor_group_empty_bg: base.editor_background,
                editor_group_drop_bg: hex("#2677cb2e"),
                picker_group_border: hex("#cccedb"),
                picker_group_fg: hex("#0066bf"),
                welcome_tile_bg: hex("#f3f3f3"),
                welcome_tile_hover_bg: hex("#dfdfdf"),
                welcome_progress_fg: base.chrome.link_fg,
                debug_icon_breakpoint_fg: hex("#e51400"),
                debug_icon_start_fg: hex("#388a34"),
                debug_icon_pause_fg: hex("#007acc"),
                debug_icon_stop_fg: hex("#a1260d"),
                debug_icon_restart_fg: hex("#388a34"),
                debug_exception_widget_bg: hex("#f1dfde"),
                debug_exception_widget_border: hex("#a31515"),
                hover_widget_fg: base.widgets.widget_fg,
                suggest_widget_fg: base.widgets.widget_fg,
                suggest_widget_highlight_fg: hex("#0066bf"),
                suggest_widget_selected_fg: base.chrome.list_selection_fg,
                peek_view_title_label_fg: hex("#000000"),
                peek_view_title_desc_fg: hex("#616161"),
                peek_view_result_selection_bg: hex("#3399ff33"),
                peek_view_result_match_highlight_bg: hex("#ea5c004d"),
                peek_view_editor_match_highlight_bg: hex("#f5d802de"),
                notification_center_header_bg: base.widgets.notification_bg,
                notification_center_header_fg: base.widgets.notification_fg,
                notifications_error_icon_fg: base.editor_error_foreground,
                notifications_warning_icon_fg: base.editor_warning_foreground,
                notifications_info_icon_fg: base.editor_info_foreground,
                minimap_find_match_highlight: hex("#d18616"),
                minimap_selection_highlight: hex("#add6ff"),
                minimap_error_highlight: hex("#ff1212b3"),
                minimap_warning_highlight: base.editor_warning_foreground,
                minimap_gutter_added_bg: hex("#48985d"),
                minimap_gutter_modified_bg: hex("#2090d3"),
                minimap_gutter_deleted_bg: hex("#e51400"),
            }
        } else {
            Self {
                foreground: base.sidebar_fg,
                disabled_foreground: hex("#cccccc80"),
                error_foreground: base.editor_error_foreground,
                icon_foreground: hex("#c5c5c5"),
                selection_bg: base.editor_selection,
                progress_bar_bg: hex("#0e70c0"),
                testing_icon_passed: hex("#73c991"),
                testing_icon_failed: hex("#f14c4c"),
                list_hover_fg: base.editor_foreground,
                list_inactive_selection_bg: hex("#37373d"),
                list_inactive_selection_fg: base.editor_foreground,
                list_focus_bg: base.list_active_selection_bg,
                list_focus_fg: base.chrome.list_selection_fg,
                list_focus_outline: base.focus_border,
                list_focus_and_selection_outline: base.focus_border,
                list_highlight_fg: hex("#2aaaff"),
                list_focus_highlight_fg: hex("#2aaaff"),
                list_drop_bg: hex("#383b3d"),
                list_error_fg: hex("#f88070"),
                list_warning_fg: hex("#cca700"),
                list_deemphasized_fg: hex("#8c8c8c"),
                list_filter_match_bg: hex("#ea5c0055"),
                tree_indent_guides_stroke: hex("#585858"),
                button_hover_bg: hex("#1177bb"),
                button_secondary_hover_bg: hex("#45494e"),
                tab_hover_bg: base.tab_active_bg,
                tab_hover_fg: base.tab_active_fg,
                tab_hover_border: None,
                tab_unfocused_hover_bg: base.tab_inactive_bg,
                tab_unfocused_hover_fg: base.tab_inactive_fg,
                tab_active_border: None,
                tab_unfocused_active_bg: base.tab_active_bg,
                tab_unfocused_active_fg: hex("#ffffff80"),
                tab_unfocused_inactive_fg: hex("#ffffff40"),
                tab_last_pinned_border: hex("#585858"),
                tab_active_modified_border: hex("#3399cc"),
                tab_inactive_modified_border: hex("#3399cc80"),
                tab_selected_bg: base.tab_active_bg,
                tab_selected_fg: base.tab_active_fg,
                tab_selected_border_top: base.chrome.tab_active_border_top,
                status_bar_item_hover_fg: base.statusbar_fg,
                status_bar_item_active_bg: hex("#ffffff2e"),
                status_bar_item_prominent_bg: hex("#00000080"),
                status_bar_item_prominent_fg: base.statusbar_fg,
                status_bar_item_prominent_hover_bg: hex("#0000004d"),
                status_bar_item_error_bg: hex("#c72e0f"),
                status_bar_item_error_fg: hex("#ffffff"),
                status_bar_item_warning_bg: hex("#7a6400"),
                status_bar_item_warning_fg: hex("#ffffff"),
                status_bar_no_folder_fg: base.statusbar_fg,
                status_bar_focus_border: base.focus_border,
                scrollbar_slider_hover_bg: hex("#646464b3"),
                scrollbar_slider_active_bg: hex("#bfbfbf66"),
                scrollbar_shadow: hex("#000000"),
                toolbar_hover_bg: hex("#5a5d5e50"),
                toolbar_active_bg: hex("#63666750"),
                activity_bar_active_bg: None,
                activity_bar_drop_border: base.activity_bar_fg,
                tab_drag_and_drop_border: base.tab_active_fg,
                text_link_active_fg: base.chrome.link_fg,
                text_blockquote_bg: hex("#222222"),
                text_blockquote_border: hex("#007acc80"),
                text_code_block_bg: hex("#0a0a0a66"),
                text_preformat_fg: hex("#d7ba7d"),
                text_preformat_bg: hex("#ffffff1a"),
                text_separator_fg: hex("#ffffff2e"),
                input_validation_error_bg: hex("#5a1d1d"),
                input_validation_error_border: hex("#be1100"),
                input_validation_error_fg: base.editor_foreground,
                input_validation_warning_bg: hex("#352a05"),
                input_validation_warning_border: hex("#b89500"),
                input_validation_warning_fg: base.editor_foreground,
                input_validation_info_bg: hex("#063b49"),
                input_validation_info_border: hex("#007acc"),
                input_validation_info_fg: base.editor_foreground,
                editor_group_empty_bg: base.editor_background,
                editor_group_drop_bg: hex("#53595d80"),
                picker_group_border: hex("#3f3f46"),
                picker_group_fg: hex("#3794ff"),
                welcome_tile_bg: hex("#252526"),
                welcome_tile_hover_bg: hex("#2c2c2d"),
                welcome_progress_fg: base.chrome.link_fg,
                debug_icon_breakpoint_fg: hex("#e51400"),
                debug_icon_start_fg: hex("#89d185"),
                debug_icon_pause_fg: hex("#75beff"),
                debug_icon_stop_fg: hex("#f48771"),
                debug_icon_restart_fg: hex("#89d185"),
                debug_exception_widget_bg: hex("#420b0d"),
                debug_exception_widget_border: hex("#a31515"),
                hover_widget_fg: base.widgets.widget_fg,
                suggest_widget_fg: base.widgets.widget_fg,
                suggest_widget_highlight_fg: hex("#2aaaff"),
                suggest_widget_selected_fg: base.chrome.list_selection_fg,
                peek_view_title_label_fg: hex("#ffffff"),
                peek_view_title_desc_fg: hex("#ccccccb3"),
                peek_view_result_selection_bg: hex("#3399ff33"),
                peek_view_result_match_highlight_bg: hex("#ea5c004d"),
                peek_view_editor_match_highlight_bg: hex("#ff8f0099"),
                notification_center_header_bg: base.widgets.notification_bg,
                notification_center_header_fg: base.widgets.notification_fg,
                notifications_error_icon_fg: base.editor_error_foreground,
                notifications_warning_icon_fg: base.editor_warning_foreground,
                notifications_info_icon_fg: base.editor_info_foreground,
                minimap_find_match_highlight: hex("#d18616"),
                minimap_selection_highlight: hex("#264f78"),
                minimap_error_highlight: hex("#ff1212b3"),
                minimap_warning_highlight: base.editor_warning_foreground,
                minimap_gutter_added_bg: hex("#487e02"),
                minimap_gutter_modified_bg: hex("#1b81a8"),
                minimap_gutter_deleted_bg: hex("#f14c4c"),
            }
        }
    }

    fn from_theme(theme: &ColorTheme, base: &WorkbenchThemeStyles) -> Self {
        let fb = Self::derived(base, theme.kind.is_light());
        let list_highlight_fg = pick_token(theme, &["list.highlightForeground"], fb.list_highlight_fg);
        let tab_hover_bg = pick_token(theme, &["tab.hoverBackground"], fb.tab_hover_bg);
        let tab_hover_fg = pick_token(theme, &["tab.hoverForeground"], fb.tab_hover_fg);
        let text_link_fg = pick_token(theme, &["textLink.foreground"], base.chrome.link_fg);
        Self {
            foreground: pick_token(theme, &["foreground"], fb.foreground),
            disabled_foreground: pick_token(
                theme,
                &["disabledForeground"],
                fb.disabled_foreground,
            ),
            error_foreground: pick_token(theme, &["errorForeground"], fb.error_foreground),
            icon_foreground: pick_token(
                theme,
                &["icon.foreground", "foreground"],
                fb.icon_foreground,
            ),
            selection_bg: pick_token(
                theme,
                &["selection.background", "editor.selectionBackground"],
                fb.selection_bg,
            ),
            progress_bar_bg: pick_token(theme, &["progressBar.background"], fb.progress_bar_bg),
            testing_icon_passed: pick_token(
                theme,
                &["testing.iconPassed"],
                fb.testing_icon_passed,
            ),
            testing_icon_failed: pick_token(
                theme,
                &["testing.iconFailed"],
                fb.testing_icon_failed,
            ),
            list_hover_fg: pick_token(theme, &["list.hoverForeground"], fb.list_hover_fg),
            list_inactive_selection_bg: pick_token(
                theme,
                &["list.inactiveSelectionBackground"],
                fb.list_inactive_selection_bg,
            ),
            list_inactive_selection_fg: pick_token(
                theme,
                &["list.inactiveSelectionForeground"],
                fb.list_inactive_selection_fg,
            ),
            list_focus_bg: pick_token(
                theme,
                &["list.focusBackground", "list.activeSelectionBackground"],
                fb.list_focus_bg,
            ),
            list_focus_fg: pick_token(
                theme,
                &["list.focusForeground", "list.activeSelectionForeground"],
                fb.list_focus_fg,
            ),
            list_focus_outline: pick_token(
                theme,
                &["list.focusOutline", "focusBorder"],
                fb.list_focus_outline,
            ),
            list_focus_and_selection_outline: pick_token(
                theme,
                &[
                    "list.focusAndSelectionOutline",
                    "list.focusOutline",
                    "focusBorder",
                ],
                fb.list_focus_and_selection_outline,
            ),
            list_highlight_fg,
            list_focus_highlight_fg: pick_token(
                theme,
                &[
                    "list.focusHighlightForeground",
                    "quickInputList.focusHighlightForeground",
                ],
                list_highlight_fg,
            ),
            list_drop_bg: pick_token(theme, &["list.dropBackground"], fb.list_drop_bg),
            list_error_fg: pick_token(theme, &["list.errorForeground"], fb.list_error_fg),
            list_warning_fg: pick_token(theme, &["list.warningForeground"], fb.list_warning_fg),
            list_deemphasized_fg: pick_token(
                theme,
                &["list.deemphasizedForeground"],
                fb.list_deemphasized_fg,
            ),
            list_filter_match_bg: pick_token(
                theme,
                &["list.filterMatchBackground"],
                fb.list_filter_match_bg,
            ),
            tree_indent_guides_stroke: pick_token(
                theme,
                &["tree.indentGuidesStroke"],
                fb.tree_indent_guides_stroke,
            ),
            button_hover_bg: pick_token(theme, &["button.hoverBackground"], fb.button_hover_bg),
            button_secondary_hover_bg: pick_token(
                theme,
                &["button.secondaryHoverBackground"],
                fb.button_secondary_hover_bg,
            ),
            tab_hover_bg,
            tab_hover_fg,
            tab_hover_border: pick_token_opt(theme, &["tab.hoverBorder"]),
            tab_unfocused_hover_bg: pick_token(
                theme,
                &["tab.unfocusedHoverBackground"],
                tab_hover_bg,
            ),
            tab_unfocused_hover_fg: pick_token(
                theme,
                &["tab.unfocusedHoverForeground"],
                tab_hover_fg,
            ),
            tab_active_border: pick_token_opt(theme, &["tab.activeBorder"]),
            tab_unfocused_active_bg: pick_token(
                theme,
                &["tab.unfocusedActiveBackground", "tab.activeBackground"],
                fb.tab_unfocused_active_bg,
            ),
            tab_unfocused_active_fg: pick_token(
                theme,
                &["tab.unfocusedActiveForeground"],
                fb.tab_unfocused_active_fg,
            ),
            tab_unfocused_inactive_fg: pick_token(
                theme,
                &["tab.unfocusedInactiveForeground"],
                fb.tab_unfocused_inactive_fg,
            ),
            tab_last_pinned_border: pick_token(
                theme,
                &["tab.lastPinnedBorder"],
                fb.tab_last_pinned_border,
            ),
            tab_active_modified_border: pick_token(
                theme,
                &["tab.activeModifiedBorder"],
                fb.tab_active_modified_border,
            ),
            tab_inactive_modified_border: pick_token(
                theme,
                &["tab.inactiveModifiedBorder"],
                fb.tab_inactive_modified_border,
            ),
            tab_selected_bg: pick_token(
                theme,
                &["tab.selectedBackground", "tab.activeBackground"],
                fb.tab_selected_bg,
            ),
            tab_selected_fg: pick_token(
                theme,
                &["tab.selectedForeground", "tab.activeForeground"],
                fb.tab_selected_fg,
            ),
            tab_selected_border_top: pick_token(
                theme,
                &["tab.selectedBorderTop", "tab.activeBorderTop"],
                fb.tab_selected_border_top,
            ),
            status_bar_item_hover_fg: pick_token(
                theme,
                &["statusBarItem.hoverForeground", "statusBar.foreground"],
                fb.status_bar_item_hover_fg,
            ),
            status_bar_item_active_bg: pick_token(
                theme,
                &["statusBarItem.activeBackground"],
                fb.status_bar_item_active_bg,
            ),
            status_bar_item_prominent_bg: pick_token(
                theme,
                &["statusBarItem.prominentBackground"],
                fb.status_bar_item_prominent_bg,
            ),
            status_bar_item_prominent_fg: pick_token(
                theme,
                &["statusBarItem.prominentForeground", "statusBar.foreground"],
                fb.status_bar_item_prominent_fg,
            ),
            status_bar_item_prominent_hover_bg: pick_token(
                theme,
                &["statusBarItem.prominentHoverBackground"],
                fb.status_bar_item_prominent_hover_bg,
            ),
            status_bar_item_error_bg: pick_token(
                theme,
                &["statusBarItem.errorBackground"],
                fb.status_bar_item_error_bg,
            ),
            status_bar_item_error_fg: pick_token(
                theme,
                &["statusBarItem.errorForeground"],
                fb.status_bar_item_error_fg,
            ),
            status_bar_item_warning_bg: pick_token(
                theme,
                &["statusBarItem.warningBackground"],
                fb.status_bar_item_warning_bg,
            ),
            status_bar_item_warning_fg: pick_token(
                theme,
                &["statusBarItem.warningForeground"],
                fb.status_bar_item_warning_fg,
            ),
            status_bar_no_folder_fg: pick_token(
                theme,
                &["statusBar.noFolderForeground", "statusBar.foreground"],
                fb.status_bar_no_folder_fg,
            ),
            status_bar_focus_border: pick_token(
                theme,
                &["statusBar.focusBorder", "statusBarItem.focusBorder", "focusBorder"],
                fb.status_bar_focus_border,
            ),
            scrollbar_slider_hover_bg: pick_token(
                theme,
                &["scrollbarSlider.hoverBackground"],
                fb.scrollbar_slider_hover_bg,
            ),
            scrollbar_slider_active_bg: pick_token(
                theme,
                &["scrollbarSlider.activeBackground"],
                fb.scrollbar_slider_active_bg,
            ),
            scrollbar_shadow: pick_token(theme, &["scrollbar.shadow"], fb.scrollbar_shadow),
            toolbar_hover_bg: pick_token(theme, &["toolbar.hoverBackground"], fb.toolbar_hover_bg),
            toolbar_active_bg: pick_token(
                theme,
                &["toolbar.activeBackground"],
                fb.toolbar_active_bg,
            ),
            activity_bar_active_bg: pick_token_opt(theme, &["activityBar.activeBackground"]),
            activity_bar_drop_border: pick_token(
                theme,
                &["activityBar.dropBorder"],
                fb.activity_bar_drop_border,
            ),
            tab_drag_and_drop_border: pick_token(
                theme,
                &["tab.dragAndDropBorder"],
                if theme.kind.is_high_contrast() {
                    base.contrast_active_border.unwrap_or(fb.tab_drag_and_drop_border)
                } else {
                    fb.tab_drag_and_drop_border
                },
            ),
            text_link_active_fg: pick_token(theme, &["textLink.activeForeground"], text_link_fg),
            text_blockquote_bg: pick_token(
                theme,
                &["textBlockQuote.background"],
                fb.text_blockquote_bg,
            ),
            text_blockquote_border: pick_token(
                theme,
                &["textBlockQuote.border"],
                fb.text_blockquote_border,
            ),
            text_code_block_bg: pick_token(
                theme,
                &["textCodeBlock.background"],
                fb.text_code_block_bg,
            ),
            text_preformat_fg: pick_token(
                theme,
                &["textPreformat.foreground"],
                fb.text_preformat_fg,
            ),
            text_preformat_bg: pick_token(
                theme,
                &["textPreformat.background"],
                fb.text_preformat_bg,
            ),
            text_separator_fg: pick_token(
                theme,
                &["textSeparator.foreground"],
                fb.text_separator_fg,
            ),
            input_validation_error_bg: pick_token(
                theme,
                &["inputValidation.errorBackground"],
                fb.input_validation_error_bg,
            ),
            input_validation_error_border: pick_token(
                theme,
                &["inputValidation.errorBorder"],
                fb.input_validation_error_border,
            ),
            input_validation_error_fg: pick_token(
                theme,
                &["inputValidation.errorForeground"],
                fb.input_validation_error_fg,
            ),
            input_validation_warning_bg: pick_token(
                theme,
                &["inputValidation.warningBackground"],
                fb.input_validation_warning_bg,
            ),
            input_validation_warning_border: pick_token(
                theme,
                &["inputValidation.warningBorder"],
                fb.input_validation_warning_border,
            ),
            input_validation_warning_fg: pick_token(
                theme,
                &["inputValidation.warningForeground"],
                fb.input_validation_warning_fg,
            ),
            input_validation_info_bg: pick_token(
                theme,
                &["inputValidation.infoBackground"],
                fb.input_validation_info_bg,
            ),
            input_validation_info_border: pick_token(
                theme,
                &["inputValidation.infoBorder"],
                fb.input_validation_info_border,
            ),
            input_validation_info_fg: pick_token(
                theme,
                &["inputValidation.infoForeground"],
                fb.input_validation_info_fg,
            ),
            editor_group_empty_bg: pick_token(
                theme,
                &["editorGroup.emptyBackground", "editor.background"],
                fb.editor_group_empty_bg,
            ),
            editor_group_drop_bg: pick_token(
                theme,
                &["editorGroup.dropBackground"],
                fb.editor_group_drop_bg,
            ),
            picker_group_border: pick_token(
                theme,
                &["pickerGroup.border"],
                fb.picker_group_border,
            ),
            picker_group_fg: pick_token(theme, &["pickerGroup.foreground"], fb.picker_group_fg),
            welcome_tile_bg: pick_token(theme, &["welcomePage.tileBackground"], fb.welcome_tile_bg),
            welcome_tile_hover_bg: pick_token(
                theme,
                &["welcomePage.tileHoverBackground"],
                fb.welcome_tile_hover_bg,
            ),
            welcome_progress_fg: pick_token(
                theme,
                &["welcomePage.progress.foreground", "textLink.foreground"],
                fb.welcome_progress_fg,
            ),
            debug_icon_breakpoint_fg: pick_token(
                theme,
                &["debugIcon.breakpointForeground"],
                fb.debug_icon_breakpoint_fg,
            ),
            debug_icon_start_fg: pick_token(
                theme,
                &["debugIcon.startForeground"],
                fb.debug_icon_start_fg,
            ),
            debug_icon_pause_fg: pick_token(
                theme,
                &["debugIcon.pauseForeground"],
                fb.debug_icon_pause_fg,
            ),
            debug_icon_stop_fg: pick_token(
                theme,
                &["debugIcon.stopForeground"],
                fb.debug_icon_stop_fg,
            ),
            debug_icon_restart_fg: pick_token(
                theme,
                &["debugIcon.restartForeground"],
                fb.debug_icon_restart_fg,
            ),
            debug_exception_widget_bg: pick_token(
                theme,
                &["debugExceptionWidget.background"],
                fb.debug_exception_widget_bg,
            ),
            debug_exception_widget_border: pick_token(
                theme,
                &["debugExceptionWidget.border"],
                fb.debug_exception_widget_border,
            ),
            hover_widget_fg: pick_token(
                theme,
                &["editorHoverWidget.foreground", "editorWidget.foreground"],
                fb.hover_widget_fg,
            ),
            suggest_widget_fg: pick_token(
                theme,
                &["editorSuggestWidget.foreground", "editorWidget.foreground"],
                fb.suggest_widget_fg,
            ),
            suggest_widget_highlight_fg: pick_token(
                theme,
                &[
                    "editorSuggestWidget.highlightForeground",
                    "list.highlightForeground",
                ],
                fb.suggest_widget_highlight_fg,
            ),
            suggest_widget_selected_fg: pick_token(
                theme,
                &[
                    "editorSuggestWidget.selectedForeground",
                    "list.activeSelectionForeground",
                ],
                fb.suggest_widget_selected_fg,
            ),
            peek_view_title_label_fg: pick_token(
                theme,
                &["peekViewTitleLabel.foreground"],
                fb.peek_view_title_label_fg,
            ),
            peek_view_title_desc_fg: pick_token(
                theme,
                &["peekViewTitleDescription.foreground"],
                fb.peek_view_title_desc_fg,
            ),
            peek_view_result_selection_bg: pick_token(
                theme,
                &["peekViewResult.selectionBackground"],
                fb.peek_view_result_selection_bg,
            ),
            peek_view_result_match_highlight_bg: pick_token(
                theme,
                &["peekViewResult.matchHighlightBackground"],
                fb.peek_view_result_match_highlight_bg,
            ),
            peek_view_editor_match_highlight_bg: pick_token(
                theme,
                &["peekViewEditor.matchHighlightBackground"],
                fb.peek_view_editor_match_highlight_bg,
            ),
            notification_center_header_bg: pick_token(
                theme,
                &[
                    "notificationCenterHeader.background",
                    "notifications.background",
                ],
                fb.notification_center_header_bg,
            ),
            notification_center_header_fg: pick_token(
                theme,
                &[
                    "notificationCenterHeader.foreground",
                    "notifications.foreground",
                ],
                fb.notification_center_header_fg,
            ),
            notifications_error_icon_fg: pick_token(
                theme,
                &["notificationsErrorIcon.foreground", "editorError.foreground"],
                fb.notifications_error_icon_fg,
            ),
            notifications_warning_icon_fg: pick_token(
                theme,
                &[
                    "notificationsWarningIcon.foreground",
                    "editorWarning.foreground",
                ],
                fb.notifications_warning_icon_fg,
            ),
            notifications_info_icon_fg: pick_token(
                theme,
                &["notificationsInfoIcon.foreground", "editorInfo.foreground"],
                fb.notifications_info_icon_fg,
            ),
            minimap_find_match_highlight: pick_token(
                theme,
                &["minimap.findMatchHighlight"],
                fb.minimap_find_match_highlight,
            ),
            minimap_selection_highlight: pick_token(
                theme,
                &["minimap.selectionHighlight"],
                fb.minimap_selection_highlight,
            ),
            minimap_error_highlight: pick_token(
                theme,
                &["minimap.errorHighlight"],
                fb.minimap_error_highlight,
            ),
            minimap_warning_highlight: pick_token(
                theme,
                &["minimap.warningHighlight"],
                fb.minimap_warning_highlight,
            ),
            minimap_gutter_added_bg: pick_token(
                theme,
                &["minimapGutter.addedBackground", "editorGutter.addedBackground"],
                fb.minimap_gutter_added_bg,
            ),
            minimap_gutter_modified_bg: pick_token(
                theme,
                &[
                    "minimapGutter.modifiedBackground",
                    "editorGutter.modifiedBackground",
                ],
                fb.minimap_gutter_modified_bg,
            ),
            minimap_gutter_deleted_bg: pick_token(
                theme,
                &[
                    "minimapGutter.deletedBackground",
                    "editorGutter.deletedBackground",
                ],
                fb.minimap_gutter_deleted_bg,
            ),
        }
    }
}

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
    #[serde(default)]
    pub widgets: WidgetColors,
    #[serde(default)]
    pub chrome: ChromeColors,
    #[serde(default)]
    pub terminal: TerminalAnsiColors,
    #[serde(default)]
    pub diff: DiffEditorColors,
    #[serde(default)]
    pub git: GitDecorationColors,
    #[serde(default)]
    pub editor_extra: EditorDecorationColors,
    #[serde(default)]
    pub symbols: SymbolIconColors,
    #[serde(default)]
    pub charts: ChartColors,
    #[serde(default)]
    pub modern: ModernUi,
    #[serde(default)]
    pub interactive: InteractiveStateColors,
}

impl Default for WorkbenchThemeStyles {
    fn default() -> Self {
        Self::dark_default()
    }
}

impl WorkbenchThemeStyles {
    pub fn dark_default() -> Self {
        let mut styles = Self {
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
            command_palette_selected_bg: Rgba::from_hex("#04395e").unwrap(),

            list_hover_bg: Rgba::from_hex("#2a2d2e").unwrap(),
            list_active_selection_bg: Rgba::from_hex("#04395e").unwrap(),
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
            widgets: WidgetColors::default(),
            chrome: ChromeColors::default(),
            terminal: TerminalAnsiColors::default(),
            diff: DiffEditorColors::default(),
            git: GitDecorationColors::default(),
            editor_extra: EditorDecorationColors::default(),
            symbols: SymbolIconColors::default(),
            charts: ChartColors::default(),
            interactive: InteractiveStateColors::default(),
            modern: ModernUi::default(),
        };
        styles.widgets = WidgetColors::derived(&styles);
        styles.chrome = ChromeColors::derived(&styles);
        styles.terminal = TerminalAnsiColors::derived(&styles, false);
        styles.diff = DiffEditorColors::derived(&styles, false);
        styles.git = GitDecorationColors::derived(false);
        styles.editor_extra = EditorDecorationColors::derived(&styles, false);
        styles.symbols = SymbolIconColors::derived(&styles, false);
        styles.charts = ChartColors::derived(&styles, false);
        styles.interactive = InteractiveStateColors::derived(&styles, false);
        styles
    }

    /// VS Code light-theme defaults for tokens a light theme leaves unset.
    pub fn light_default() -> Self {
        let mut styles = Self {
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
        };
        styles.widgets = WidgetColors::derived(&styles);
        styles.chrome = ChromeColors::derived(&styles);
        styles.terminal = TerminalAnsiColors::derived(&styles, true);
        styles.diff = DiffEditorColors::derived(&styles, true);
        styles.git = GitDecorationColors::derived(true);
        styles.editor_extra = EditorDecorationColors::derived(&styles, true);
        styles.symbols = SymbolIconColors::derived(&styles, true);
        styles.charts = ChartColors::derived(&styles, true);
        styles.interactive = InteractiveStateColors::derived(&styles, true);
        styles
    }

    /// Resolve any VS Code color token directly from `theme`.
    pub fn resolve_token_color(theme: &ColorTheme, token: &str) -> Option<Rgba> {
        Self::resolve_opt(theme, token)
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

        let editor_background = Self::resolve(theme, "editor.background", d.editor_background);
        let editor_foreground = Self::resolve(theme, "editor.foreground", d.editor_foreground);
        let sidebar_bg = Self::resolve(theme, "sideBar.background", d.sidebar_bg);

        let mut styles = Self {
            editor_background,
            editor_foreground,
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
                editor_background,
            ),
            editor_gutter_border: Self::resolve(
                theme,
                "editorGroup.border",
                contrast_border.unwrap_or(d.editor_gutter_border),
            ),
            // VS Code's `editorError.foreground` has its own default; it does not follow
            // `errorForeground` (Dark Modern sets only the latter).
            editor_error_foreground: Self::resolve(
                theme,
                "editorError.foreground",
                d.editor_error_foreground,
            ),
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

            sidebar_bg,
            sidebar_fg: Self::resolve_opt(theme, "sideBar.foreground")
                .unwrap_or_else(|| Self::resolve(theme, "foreground", d.sidebar_fg)),
            sidebar_border: Self::resolve(
                theme,
                "sideBar.border",
                contrast_border.unwrap_or(d.sidebar_border),
            ),
            sidebar_header_fg: Self::resolve_opt(theme, "sideBarTitle.foreground").unwrap_or_else(|| {
                Self::resolve(theme, "sideBarSectionHeader.foreground", d.sidebar_header_fg)
            }),

            statusbar_bg: Self::resolve(theme, "statusBar.background", d.statusbar_bg),
            statusbar_fg: Self::resolve(theme, "statusBar.foreground", d.statusbar_fg),
            statusbar_item_hover_bg: Self::resolve(
                theme,
                "statusBarItem.hoverBackground",
                d.statusbar_item_hover_bg,
            ),

            tab_active_bg: Self::resolve(theme, "tab.activeBackground", editor_background),
            tab_active_fg: Self::resolve(theme, "tab.activeForeground", d.tab_active_fg),
            tab_inactive_bg: Self::resolve(theme, "tab.inactiveBackground", d.tab_inactive_bg),
            tab_inactive_fg: Self::resolve(theme, "tab.inactiveForeground", d.tab_inactive_fg),
            tab_border: Self::resolve(
                theme,
                "tab.border",
                contrast_border.unwrap_or(d.tab_border),
            ),

            command_palette_bg: Self::resolve(theme, "quickInput.background", sidebar_bg),
            command_palette_fg: Self::resolve_opt(theme, "quickInput.foreground")
                .unwrap_or_else(|| Self::resolve(theme, "foreground", d.command_palette_fg)),
            command_palette_border: Self::resolve(
                theme,
                "widget.border",
                contrast_border.unwrap_or(d.command_palette_border),
            ),
            command_palette_selected_bg: Self::resolve_opt(theme, "quickInputList.focusBackground")
                .or_else(|| Self::resolve_opt(theme, "list.activeSelectionBackground"))
                .unwrap_or(d.command_palette_selected_bg),

            list_hover_bg: Self::resolve(theme, "list.hoverBackground", d.list_hover_bg),
            list_active_selection_bg: Self::resolve(
                theme,
                "list.activeSelectionBackground",
                d.list_active_selection_bg,
            ),
            panel_bg: Self::resolve(theme, "panel.background", editor_background),
            panel_border: Self::resolve(
                theme,
                "panel.border",
                contrast_border.unwrap_or(d.panel_border),
            ),
            sash_hover: Self::resolve(theme, "sash.hoverBorder", focus_border),

            minimap_background: Self::resolve(theme, "minimap.background", editor_background),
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
            breadcrumb_bg: Self::resolve(theme, "breadcrumb.background", editor_background),
            breadcrumb_fg: Self::resolve(
                theme,
                "breadcrumb.foreground",
                Self::resolve(theme, "tab.inactiveForeground", d.breadcrumb_fg),
            ),
            breadcrumb_focus_fg: Self::resolve(
                theme,
                "breadcrumb.focusForeground",
                editor_foreground,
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
            widgets: WidgetColors::default(),
            chrome: ChromeColors::default(),
            terminal: TerminalAnsiColors::default(),
            diff: DiffEditorColors::default(),
            git: GitDecorationColors::default(),
            editor_extra: EditorDecorationColors::default(),
            symbols: SymbolIconColors::default(),
            charts: ChartColors::default(),
            interactive: InteractiveStateColors::default(),
            modern: ModernUi::default(),
        };
        styles.widgets = WidgetColors::from_theme(theme, &styles);
        styles.chrome = ChromeColors::from_theme(theme, &styles);
        styles.terminal = TerminalAnsiColors::from_theme(theme, &styles);
        styles.diff = DiffEditorColors::from_theme(theme, &styles);
        styles.git = GitDecorationColors::from_theme(theme);
        styles.editor_extra = EditorDecorationColors::from_theme(theme, &styles);
        styles.symbols = SymbolIconColors::from_theme(theme, &styles);
        styles.charts = ChartColors::from_theme(theme, &styles);
        styles.interactive = InteractiveStateColors::from_theme(theme, &styles);
        styles.modern = ModernUi::from_theme(theme, &styles);
        styles
    }

    /// Overlay scrollbar thumb along the right edge of `viewport` when the content overflows,
    /// shown while the pointer is over `viewport` or just after it scrolled, then faded out
    /// (see [`super::scrollbar_fade`]).
    pub fn push_scrollbar(
        &self,
        scene: &mut Scene,
        viewport: Rect,
        content_height: f32,
        scroll_top: f32,
    ) {
        let overflows = viewport.is_finite_positive()
            && content_height.is_finite()
            && content_height > viewport.height();
        let opacity = super::scrollbar_fade::scrollbar_opacity(
            viewport,
            overflows,
            (scroll_top, 0.0),
            std::time::Instant::now(),
        );
        if !overflows || opacity <= 0.0 {
            return;
        }
        let max_scroll = content_height - viewport.height();
        let thumb_h = (viewport.height() * viewport.height() / content_height)
            .max(20.0)
            .min(viewport.height());
        let progress = if scroll_top.is_finite() {
            (scroll_top / max_scroll).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let y = viewport.min_y() + progress * (viewport.height() - thumb_h);
        let thumb = Rect::from_xywh(viewport.max_x() - 8.0, y, 8.0, thumb_h);
        let color = if super::scrollbar_fade::scrollbar_pointer().is_some_and(|p| thumb.contains(p))
        {
            self.interactive.scrollbar_slider_hover_bg
        } else {
            self.widgets.scrollbar_slider
        };
        scene.push_finite_quad(
            Quad::new(thumb).with_background(color.with_alpha(color.a * opacity)),
        );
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
    fn test_widget_colors_use_theme_tokens_with_fallbacks() {
        let mut theme = ThemeService::default_dark_theme();
        let plain = WorkbenchThemeStyles::from_theme(&theme);
        assert_eq!(plain.widgets.hover_bg, plain.command_palette_bg);

        theme
            .colors
            .insert("editorWidget.background".to_string(), "#010203".to_string());
        let themed = WorkbenchThemeStyles::from_theme(&theme);
        let expected = Rgba::from_hex("#010203").unwrap();
        assert_eq!(themed.widgets.hover_bg, expected);
        assert_eq!(themed.widgets.suggest_bg, expected);
    }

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

    #[test]
    fn test_full_vscode_token_coverage_no_fallback_masking() {
        let mut theme = ThemeService::default_dark_theme();
        let overrides = [
            // All 16 terminal.ansi* + core terminal tokens
            ("terminal.background", "#010101"),
            ("terminal.foreground", "#fefefe"),
            ("terminal.ansiBlack", "#101010"),
            ("terminal.ansiRed", "#a10000"),
            ("terminal.ansiGreen", "#00a100"),
            ("terminal.ansiYellow", "#a1a100"),
            ("terminal.ansiBlue", "#0000a1"),
            ("terminal.ansiMagenta", "#a100a1"),
            ("terminal.ansiCyan", "#00a1a1"),
            ("terminal.ansiWhite", "#d1d1d1"),
            ("terminal.ansiBrightBlack", "#505050"),
            ("terminal.ansiBrightRed", "#ff1111"),
            ("terminal.ansiBrightGreen", "#11ff11"),
            ("terminal.ansiBrightYellow", "#ffff11"),
            ("terminal.ansiBrightBlue", "#1111ff"),
            ("terminal.ansiBrightMagenta", "#ff11ff"),
            ("terminal.ansiBrightCyan", "#11ffff"),
            ("terminal.ansiBrightWhite", "#ffffff"),
            // diffEditor.* & merge.*
            ("diffEditor.insertedTextBackground", "#11aa2233"),
            ("diffEditor.removedTextBackground", "#aa112233"),
            ("diffEditor.insertedLineBackground", "#22bb3344"),
            ("diffEditor.removedLineBackground", "#bb223344"),
            ("diffEditor.diagonalFill", "#44556677"),
            ("merge.currentHeaderBackground", "#12345680"),
            // gitDecoration.*
            ("gitDecoration.addedResourceForeground", "#33cc44"),
            ("gitDecoration.modifiedResourceForeground", "#ddaa22"),
            ("gitDecoration.deletedResourceForeground", "#ee3333"),
            ("gitDecoration.untrackedResourceForeground", "#44dd88"),
            ("gitDecoration.conflictingResourceForeground", "#ff5566"),
            // editorBracketHighlight.*, editorGutter.*, editorOverviewRuler.*, editorIndentGuide.*
            ("editorBracketHighlight.foreground1", "#ff00aa"),
            ("editorBracketHighlight.foreground6", "#00ffaa"),
            ("editorBracketHighlight.unexpectedBracket.foreground", "#ff0000"),
            ("editorGutter.addedBackground", "#00aa44"),
            ("editorGutter.modifiedBackground", "#0088cc"),
            ("editorGutter.deletedBackground", "#cc2222"),
            ("editorOverviewRuler.errorForeground", "#ff2233"),
            ("editorOverviewRuler.findMatchForeground", "#ffaa00"),
            ("editorIndentGuide.background", "#333344"),
            ("editorIndentGuide.background2", "#444455"),
            ("editorIndentGuide.activeBackground1", "#9999aa"),
            // symbolIcon.* & charts.*
            ("symbolIcon.functionForeground", "#cc88ff"),
            ("symbolIcon.structForeground", "#88ffcc"),
            ("symbolIcon.variableForeground", "#66bbff"),
            ("charts.red", "#ee4444"),
            ("charts.green", "#44ee88"),
            ("charts.purple", "#aa66ff"),
            // Interactive hover / focus states
            ("focusBorder", "#ff8800"),
            ("list.hoverBackground", "#223344"),
            ("list.hoverForeground", "#ddeeff"),
            ("button.hoverBackground", "#1166cc"),
            ("tab.hoverBackground", "#2b2b3b"),
            ("tab.hoverForeground", "#f0f0ff"),
            ("scrollbarSlider.hoverBackground", "#88888899"),
        ];
        for (k, v) in overrides {
            theme.colors.insert(k.to_string(), v.to_string());
        }

        let s = WorkbenchThemeStyles::from_theme(&theme);

        // Terminal 16 ANSI colors
        assert_eq!(s.terminal.background, hex("#010101"));
        assert_eq!(s.terminal.foreground, hex("#fefefe"));
        assert_eq!(s.terminal.ansi_color(0), Some(hex("#101010")));
        assert_eq!(s.terminal.ansi_color(1), Some(hex("#a10000")));
        assert_eq!(s.terminal.ansi_color(2), Some(hex("#00a100")));
        assert_eq!(s.terminal.ansi_color(3), Some(hex("#a1a100")));
        assert_eq!(s.terminal.ansi_color(4), Some(hex("#0000a1")));
        assert_eq!(s.terminal.ansi_color(5), Some(hex("#a100a1")));
        assert_eq!(s.terminal.ansi_color(6), Some(hex("#00a1a1")));
        assert_eq!(s.terminal.ansi_color(7), Some(hex("#d1d1d1")));
        assert_eq!(s.terminal.ansi_color(8), Some(hex("#505050")));
        assert_eq!(s.terminal.ansi_color(9), Some(hex("#ff1111")));
        assert_eq!(s.terminal.ansi_color(10), Some(hex("#11ff11")));
        assert_eq!(s.terminal.ansi_color(11), Some(hex("#ffff11")));
        assert_eq!(s.terminal.ansi_color(12), Some(hex("#1111ff")));
        assert_eq!(s.terminal.ansi_color(13), Some(hex("#ff11ff")));
        assert_eq!(s.terminal.ansi_color(14), Some(hex("#11ffff")));
        assert_eq!(s.terminal.ansi_color(15), Some(hex("#ffffff")));
        assert_eq!(s.terminal.ansi_color(16), None);

        // Diff / Git / Editor decorations
        assert_eq!(s.diff.inserted_text_bg, hex("#11aa2233"));
        assert_eq!(s.diff.removed_line_bg, hex("#bb223344"));
        assert_eq!(s.diff.diagonal_fill, hex("#44556677"));
        assert_eq!(s.diff.merge_current_header_bg, hex("#12345680"));

        assert_eq!(s.git.added, hex("#33cc44"));
        assert_eq!(s.git.modified, hex("#ddaa22"));
        assert_eq!(s.git.deleted, hex("#ee3333"));
        assert_eq!(s.git.untracked, hex("#44dd88"));
        assert_eq!(s.git.conflicting, hex("#ff5566"));

        assert_eq!(s.editor_extra.bracket_color(0), hex("#ff00aa"));
        assert_eq!(s.editor_extra.bracket_color(5), hex("#00ffaa"));
        assert_eq!(s.editor_extra.bracket_color(6), hex("#ff00aa"));
        assert_eq!(s.editor_extra.bracket_unexpected_foreground, hex("#ff0000"));
        assert_eq!(s.editor_extra.gutter_added_bg, hex("#00aa44"));
        assert_eq!(s.editor_extra.gutter_modified_bg, hex("#0088cc"));
        assert_eq!(s.editor_extra.gutter_deleted_bg, hex("#cc2222"));
        assert_eq!(s.editor_extra.overview_ruler_error, hex("#ff2233"));
        assert_eq!(s.editor_extra.overview_ruler_find_match, hex("#ffaa00"));
        // Indent guide level 0 falls back to legacy `editorIndentGuide.background`, level 1 uses `background2`
        assert_eq!(s.editor_extra.indent_guide_color(0, false), hex("#333344"));
        assert_eq!(s.editor_extra.indent_guide_color(1, false), hex("#444455"));
        assert_eq!(s.editor_extra.indent_guide_color(0, true), hex("#9999aa"));

        // Symbols, charts, interactive states, focusBorder propagation
        assert_eq!(s.symbols.for_kind("function"), hex("#cc88ff"));
        assert_eq!(s.symbols.for_kind("Struct"), hex("#88ffcc"));
        assert_eq!(s.symbols.for_kind("variable"), hex("#66bbff"));
        assert_eq!(s.charts.red, hex("#ee4444"));
        assert_eq!(s.charts.green, hex("#44ee88"));
        assert_eq!(s.charts.purple, hex("#aa66ff"));
        assert_eq!(s.focus_border, hex("#ff8800"));
        assert_eq!(s.sash_hover, hex("#ff8800"));
        assert_eq!(s.list_hover_bg, hex("#223344"));
        assert_eq!(s.interactive.list_hover_fg, hex("#ddeeff"));
        assert_eq!(s.interactive.button_hover_bg, hex("#1166cc"));
        assert_eq!(s.interactive.tab_hover_bg, hex("#2b2b3b"));
        assert_eq!(s.interactive.tab_hover_fg, hex("#f0f0ff"));
        assert_eq!(s.interactive.scrollbar_slider_hover_bg, hex("#88888899"));
        assert_eq!(
            WorkbenchThemeStyles::resolve_token_color(&theme, "charts.purple"),
            Some(hex("#aa66ff"))
        );
    }

    #[test]
    fn test_all_builtin_themes_resolve_workbench_styles_cleanly() {
        let svc = ThemeService::new();
        for name in svc.registered_theme_names() {
            let theme = svc.get_theme(&name).unwrap();
            let styles = WorkbenchThemeStyles::from_theme(theme);
            assert!(styles.editor_background.a > 0.0, "theme '{name}' bg alpha");
            assert!(styles.editor_foreground.a > 0.0, "theme '{name}' fg alpha");
            assert_eq!(styles.terminal.ansi_palette().len(), 16);
        }

        // Verify built-in Dark Modern hover/focus/gutter tokens flow through unmasked
        let dm = svc.get_theme("Default Dark Modern").unwrap();
        let dm_styles = WorkbenchThemeStyles::from_theme(dm);
        assert_eq!(dm_styles.focus_border, hex("#0078D4"));
        assert_eq!(dm_styles.interactive.button_hover_bg, hex("#026EC1"));
        assert_eq!(dm_styles.interactive.tab_hover_bg, hex("#1F1F1F"));
        assert_eq!(dm_styles.editor_extra.gutter_added_bg, hex("#2EA043"));
        assert_eq!(dm_styles.editor_extra.indent_guide_bg[0], hex("#404040"));

        // Verify Monokai editor.background flows to tab_active_bg & panel_bg without dark_default masking
        let monokai = svc.get_theme("Monokai").unwrap();
        let m_styles = WorkbenchThemeStyles::from_theme(monokai);
        assert_eq!(m_styles.editor_background, hex("#272822"));
        assert_eq!(m_styles.terminal.ansi_red, hex("#c4265e"));
    }

    #[test]
    fn test_dark_modern_resolves_workbench_chrome() {
        let svc = ThemeService::new();
        let s = WorkbenchThemeStyles::from_theme(svc.get_theme("Default Dark Modern").unwrap());

        assert_eq!(s.statusbar_bg, hex("#181818"));
        assert_eq!(s.statusbar_fg, hex("#CCCCCC"));
        assert_eq!(s.statusbar_border, Some(hex("#2B2B2B")));
        assert_eq!(s.chrome.title_bar_bg, hex("#181818"));
        assert_eq!(s.chrome.title_bar_inactive_bg, hex("#1F1F1F"));
        assert_eq!(s.titlebar_border, Some(hex("#2B2B2B")));
        assert_eq!(s.activity_bar_bg, hex("#181818"));
        assert_eq!(s.activity_bar_active_border, hex("#0078D4"));
        assert_eq!(s.chrome.activity_bar_border, Some(hex("#2B2B2B")));
        assert_eq!(s.sidebar_bg, hex("#181818"));
        assert_eq!(s.sidebar_border, hex("#2B2B2B"));
        assert_eq!(s.editor_background, hex("#1F1F1F"));
        assert_eq!(s.editor_foreground, hex("#CCCCCC"));
        assert_eq!(s.tab_active_bg, hex("#1F1F1F"));
        assert_eq!(s.tab_inactive_bg, hex("#181818"));
        assert_eq!(s.tab_border, hex("#2B2B2B"));
        assert_eq!(s.chrome.tabs_header_bg, hex("#181818"));
        assert_eq!(s.chrome.tab_active_border_top, hex("#0078D4"));
        assert_eq!(s.panel_bg, hex("#181818"));
        assert_eq!(s.panel_border, hex("#2B2B2B"));
        assert_eq!(s.command_palette_bg, hex("#222222"));
        assert_eq!(s.command_palette_selected_bg, hex("#04395E"));
        assert_eq!(s.focus_border, hex("#0078D4"));
        assert_eq!(s.widgets.menu_bg, hex("#1F1F1F"));
        assert_eq!(s.widgets.menu_selection_bg, hex("#0078D4"));
        assert_eq!(s.widgets.notification_bg, hex("#1F1F1F"));
        assert_eq!(s.widgets.input_bg, hex("#313131"));
        assert_eq!(s.widgets.button_bg, hex("#0078D4"));
        assert_eq!(s.widgets.hover_border, hex("#454545"));
        assert_eq!(s.widgets.suggest_border, hex("#454545"));
        assert_eq!(s.widgets.scrollbar_slider, hex("#79797966"));
        assert_eq!(s.chrome.badge_bg, hex("#616161"));
        assert_eq!(s.chrome.link_fg, hex("#4daafc"));
        assert_eq!(s.chrome.checkbox_bg, hex("#313131"));
        assert_eq!(s.chrome.settings_header_fg, hex("#FFFFFF"));
        assert_eq!(s.editor_error_foreground, hex("#F14C4C"));
    }

    #[test]
    fn test_dark_plus_keeps_classic_chrome_without_modern_borders() {
        let svc = ThemeService::new();
        let s = WorkbenchThemeStyles::from_theme(svc.get_theme("Default Dark+").unwrap());
        assert_eq!(s.statusbar_bg, hex("#007ACC"));
        assert_eq!(s.statusbar_border, None);
        assert_eq!(s.activity_bar_bg, hex("#333333"));
        assert_eq!(s.chrome.activity_bar_border, None);
        assert_eq!(s.chrome.title_bar_bg, hex("#3C3C3C"));
        assert_eq!(s.editor_background, hex("#1E1E1E"));
        assert_eq!(s.sidebar_bg, hex("#252526"));
        assert_eq!(s.command_palette_selected_bg, hex("#04395E"));

        let light = WorkbenchThemeStyles::from_theme(svc.get_theme("Default Light Modern").unwrap());
        assert_eq!(light.editor_background, hex("#FFFFFF"));
        assert_eq!(light.statusbar_bg, hex("#F8F8F8"));
        assert_eq!(light.chrome.activity_bar_border, Some(hex("#E5E5E5")));
        assert_eq!(light.widgets.hover_border, hex("#C8C8C8"));
    }
}
