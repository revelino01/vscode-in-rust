//! Overlay and sidebar scene renderers for `TerminalPanelView`:
//! - OSC 633 command decoration gutter dots (+ quick-fix lightbulb badges)
//! - Terminal sticky scroll pinned header
//! - Selection & Find-in-Terminal match highlight quads + `Ctrl+F` search bar
//! - Hovered hyperlink underlines
//! - Terminal quick-fix popup menu & inline Terminal Suggest popup
//! - Profile selector dropdown
//! - Right-side Terminal Tabs sidebar (split grouping, icons, color tints, inline rename,
//!   icon/color picker, status dots, stale-env `!` badge, kill/split/move buttons)

use super::features::{
    icon_codicon_label, resolve_terminal_badge_color, CommandDecorationHit, StaleEnvBadge,
    TerminalFindState, TerminalHoveredLink, TerminalProfileDropdownState,
    TerminalQuickFixMenuState, TerminalTabsSidebarState, BUILT_IN_TERMINAL_COLORS,
    BUILT_IN_TERMINAL_ICONS,
};
use super::TerminalClickTarget;
use rustcode_platform::render::{
    push_label_glyph_runs, Edges, FontMetrics, GlyphRun, Point, Quad, Rect, Rgba, Scene,
    WorkbenchThemeStyles,
};
use rustcode_terminal::{
    CommandDecorationState, StickyCommandInfo, TerminalManager, TerminalProfile,
    TerminalSelection, TerminalSuggestKind, TerminalSuggestState,
};

pub fn decoration_color(state: CommandDecorationState, theme: &WorkbenchThemeStyles) -> Rgba {
    match state {
        CommandDecorationState::Success => theme.terminal.command_decoration_success,
        CommandDecorationState::Error => theme.terminal.command_decoration_error,
        CommandDecorationState::Running => theme.editor_info_foreground,
        CommandDecorationState::Neutral => theme.terminal.command_decoration_default,
    }
}

/// Render OSC 633 gutter decoration dots (and quick-fix indicator for failed commands) for visible rows.
#[allow(clippy::too_many_arguments)]
pub fn render_command_decorations(
    term_id: &str,
    pane_rect: Rect,
    pad_y: f32,
    line_h: f32,
    viewport_top_abs_line: usize,
    visible_rows: usize,
    decorations: &[rustcode_terminal::CommandDecorationInfo],
    theme: &WorkbenchThemeStyles,
    font: &FontMetrics,
    scene: &mut Scene,
    click_targets: &mut Vec<(Rect, TerminalClickTarget)>,
    hits_out: &mut Vec<CommandDecorationHit>,
) {
    if decorations.is_empty() {
        return;
    }
    let dot_size = 6.0f32.min(line_h * 0.5).max(4.0);
    let dot_x = pane_rect.min_x() + 2.0;

    for dec in decorations {
        if dec.abs_line < viewport_top_abs_line {
            continue;
        }
        let vp_row = dec.abs_line - viewport_top_abs_line;
        if vp_row >= visible_rows {
            continue;
        }
        let y = pane_rect.min_y() + pad_y + vp_row as f32 * line_h;
        if y + dot_size > pane_rect.max_y() {
            continue;
        }
        let dot_y = y + (line_h - dot_size) * 0.5;
        let dot_rect = Rect::from_xywh(dot_x, dot_y, dot_size, dot_size);
        scene.push_finite_quad(
            Quad::new(dot_rect)
                .with_background(decoration_color(dec.state, theme))
                .with_corner_radius(dot_size * 0.5),
        );

        let hit_rect = Rect::from_xywh(pane_rect.min_x(), y, 12.0, line_h);
        let has_fixes = !dec.quick_fixes.is_empty();
        if has_fixes {
            // Compact lightbulb/spark hint overlaid at right edge of gutter dot
            scene.push_finite_text(
                GlyphRun::new(
                    "*".to_string(),
                    Point::new(pane_rect.min_x() + 1.0, y),
                    hit_rect,
                    theme.terminal.ansi_bright_yellow,
                    (font.font_size * 0.72).max(8.0),
                )
                .with_font_metrics(font),
            );
            click_targets.push((
                hit_rect,
                TerminalClickTarget::CommandQuickFix {
                    terminal_id: term_id.to_string(),
                    abs_line: dec.abs_line,
                },
            ));
        }

        hits_out.push(CommandDecorationHit {
            terminal_id: term_id.to_string(),
            viewport_row: vp_row,
            abs_line: dec.abs_line,
            state: dec.state,
            exit_code: dec.exit_code,
            command_line: dec.command_line.clone(),
            tooltip: dec.tooltip.clone(),
            has_quick_fixes: has_fixes,
        });
    }
}

/// Render selection highlight quads across visible rows inside `pane_rect`.
#[allow(clippy::too_many_arguments)]
pub fn render_selection_overlay(
    selection: &TerminalSelection,
    pane_rect: Rect,
    pad_x: f32,
    pad_y: f32,
    char_w: f32,
    line_h: f32,
    viewport_top_abs_line: usize,
    visible_rows: usize,
    cols: usize,
    is_focused: bool,
    theme: &WorkbenchThemeStyles,
    scene: &mut Scene,
) {
    if selection.is_empty() {
        return;
    }
    let bg = if is_focused {
        theme.terminal.selection_background
    } else {
        theme.terminal.inactive_selection_background
    };
    let start_x = pane_rect.min_x() + pad_x;
    let start_y = pane_rect.min_y() + pad_y;

    for row in 0..visible_rows {
        let abs_line = viewport_top_abs_line + row;
        if let Some((c0, c1)) = selection.row_col_range(abs_line, cols) {
            if c1 > c0 {
                let x = start_x + c0 as f32 * char_w;
                let y = start_y + row as f32 * line_h;
                let w = ((c1 - c0) as f32 * char_w).min((pane_rect.max_x() - x).max(0.0));
                if w > 0.0 && y < pane_rect.max_y() {
                    scene.push_finite_quad(
                        Quad::new(Rect::from_xywh(x, y, w, line_h)).with_background(bg),
                    );
                }
            }
        }
    }
}

/// Render Find-in-Terminal match highlight quads across visible rows inside `pane_rect`.
#[allow(clippy::too_many_arguments)]
pub fn render_find_highlights(
    find: &TerminalFindState,
    pane_rect: Rect,
    pad_x: f32,
    pad_y: f32,
    char_w: f32,
    line_h: f32,
    viewport_top_abs_line: usize,
    visible_rows: usize,
    theme: &WorkbenchThemeStyles,
    scene: &mut Scene,
) {
    if !find.open || find.matches.is_empty() {
        return;
    }
    let start_x = pane_rect.min_x() + pad_x;
    let start_y = pane_rect.min_y() + pad_y;
    let end_abs = viewport_top_abs_line + visible_rows;

    for (idx, m) in find.matches.iter().enumerate() {
        if m.abs_line < viewport_top_abs_line || m.abs_line >= end_abs {
            continue;
        }
        let row = m.abs_line - viewport_top_abs_line;
        let x = start_x + m.start_col as f32 * char_w;
        let y = start_y + row as f32 * line_h;
        let w = ((m.end_col.saturating_sub(m.start_col)) as f32 * char_w)
            .min((pane_rect.max_x() - x).max(0.0));
        if w <= 0.0 || y >= pane_rect.max_y() {
            continue;
        }
        let is_active = find.active_index == Some(idx);
        let mut quad = Quad::new(Rect::from_xywh(x, y, w, line_h)).with_background(if is_active {
            theme.terminal.find_match_background
        } else {
            theme.terminal.find_match_highlight_background
        });
        if is_active {
            if let Some(border) = theme.terminal.find_match_border {
                quad = quad.with_border(border, 1.0);
            }
        }
        scene.push_finite_quad(quad);
    }
}

/// Render underline quad beneath the hovered hyperlink in `pane_rect`.
#[allow(clippy::too_many_arguments)]
pub fn render_hovered_link_underline(
    hovered: &TerminalHoveredLink,
    pane_rect: Rect,
    pad_x: f32,
    pad_y: f32,
    char_w: f32,
    line_h: f32,
    theme: &WorkbenchThemeStyles,
    scene: &mut Scene,
) {
    let x = pane_rect.min_x() + pad_x + hovered.start_col as f32 * char_w;
    let y = pane_rect.min_y() + pad_y + (hovered.viewport_row as f32 + 1.0) * line_h - 2.0;
    let w = (hovered.end_col.saturating_sub(hovered.start_col) as f32 * char_w)
        .min((pane_rect.max_x() - x).max(0.0));
    if w > 0.0 && y >= pane_rect.min_y() && y < pane_rect.max_y() {
        scene.push_finite_quad(
            Quad::new(Rect::from_xywh(x, y, w, 1.0))
                .with_background(theme.terminal.ansi_bright_blue),
        );
    }
}

/// Render pinned Terminal Sticky Scroll header bar at the top of `pane_rect`.
#[allow(clippy::too_many_arguments)]
pub fn render_sticky_scroll_header(
    term_id: &str,
    info: &StickyCommandInfo,
    pane_rect: Rect,
    pad_x: f32,
    line_h: f32,
    theme: &WorkbenchThemeStyles,
    font: &FontMetrics,
    scene: &mut Scene,
    click_targets: &mut Vec<(Rect, TerminalClickTarget)>,
) {
    let rows = info.display_lines.len().max(1);
    let bar_h = (rows as f32 * line_h + 4.0).min(pane_rect.height() * 0.4);
    if bar_h < line_h {
        return;
    }
    let bar_rect = Rect::from_xywh(pane_rect.min_x(), pane_rect.min_y(), pane_rect.width(), bar_h);
    scene.push_finite_quad(
        Quad::new(bar_rect)
            .with_background(theme.editor_extra.sticky_scroll_bg)
            .with_border_edges(
                theme.editor_extra.sticky_scroll_border,
                Edges::new(0.0, 0.0, 1.0, 0.0),
            ),
    );

    // Status dot in sticky header gutter
    let dot_size = 6.0;
    scene.push_finite_quad(
        Quad::new(Rect::from_xywh(
            bar_rect.min_x() + 2.0,
            bar_rect.min_y() + 2.0 + (line_h - dot_size) * 0.5,
            dot_size,
            dot_size,
        ))
        .with_background(decoration_color(info.decoration, theme))
        .with_corner_radius(3.0),
    );

    for (idx, line) in info.display_lines.iter().enumerate() {
        let ly = bar_rect.min_y() + 2.0 + idx as f32 * line_h;
        if ly + line_h > bar_rect.max_y() + 1.0 {
            break;
        }
        scene.push_finite_text(
            GlyphRun::new(
                line.clone(),
                Point::new(bar_rect.min_x() + pad_x, ly),
                Rect::from_xywh(
                    bar_rect.min_x() + pad_x,
                    ly,
                    (bar_rect.width() - pad_x - 8.0).max(0.0),
                    line_h,
                ),
                theme.terminal.foreground,
                font.font_size,
            )
            .with_font_metrics(font)
            .with_style(true, false, false),
        );
    }

    click_targets.push((
        bar_rect,
        TerminalClickTarget::StickyScrollJump {
            terminal_id: term_id.to_string(),
            abs_line: info.prompt_start_line,
        },
    ));
}

/// Render floating Find-in-Terminal (`Ctrl+F`) search bar at top-right of `pane_area`.
pub fn render_find_bar(
    find: &TerminalFindState,
    pane_area: Rect,
    theme: &WorkbenchThemeStyles,
    ui_font: &FontMetrics,
    scene: &mut Scene,
    click_targets: &mut Vec<(Rect, TerminalClickTarget)>,
) {
    if !find.open || pane_area.width() < 160.0 || pane_area.height() < 32.0 {
        return;
    }
    let bar_w = 340.0f32.min((pane_area.width() - 12.0).max(150.0));
    let bar_h = 28.0;
    let bar_x = (pane_area.max_x() - bar_w - 8.0).max(pane_area.min_x() + 4.0);
    let bar_y = pane_area.min_y() + 4.0;
    let bar_rect = Rect::from_xywh(bar_x, bar_y, bar_w, bar_h);

    let border_color = if find.regex_error.is_some() {
        theme.terminal.command_decoration_error
    } else {
        theme.panel_border
    };
    scene.push_finite_quad(
        Quad::new(bar_rect)
            .with_background(theme.sidebar_bg)
            .with_border(border_color, 1.0)
            .with_corner_radius(4.0),
    );

    let btn_w = 22.0;
    let btn_h = 20.0;
    let btn_y = bar_y + 4.0;
    let gap = 2.0;

    let close_x = bar_rect.max_x() - btn_w - 4.0;
    let next_x = close_x - btn_w - gap;
    let prev_x = next_x - btn_w - gap;
    let regex_x = prev_x - btn_w - gap;
    let word_x = regex_x - btn_w - gap;
    let case_x = word_x - btn_w - gap;

    let counter = find.counter_label();
    let counter_w = if counter.is_empty() { 0.0 } else { 54.0 };
    let input_x = bar_x + 5.0;
    let input_w = (case_x - counter_w - input_x - 4.0).max(36.0);
    let input_rect = Rect::from_xywh(input_x, btn_y, input_w, btn_h);

    scene.push_finite_quad(
        Quad::new(input_rect)
            .with_background(theme.terminal.background)
            .with_border(theme.activity_bar_active_border, 1.0)
            .with_corner_radius(2.0),
    );
    let display_q = if find.query.is_empty() {
        "Find".to_string()
    } else {
        find.query.clone()
    };
    let q_color = if find.query.is_empty() {
        theme.sidebar_header_fg
    } else {
        theme.tab_active_fg
    };
    scene.push_finite_text(
        GlyphRun::new(
            display_q,
            Point::new(input_rect.min_x() + 4.0, input_rect.min_y() + 2.0),
            input_rect,
            q_color,
            ui_font.font_size * 0.82,
        )
        .with_font_metrics(ui_font),
    );

    if !counter.is_empty() {
        let counter_rect = Rect::from_xywh(input_rect.max_x() + 3.0, btn_y, counter_w, btn_h);
        scene.push_finite_text(
            GlyphRun::new(
                counter,
                Point::new(counter_rect.min_x() + 2.0, counter_rect.min_y() + 3.0),
                counter_rect,
                if find.regex_error.is_some() {
                    theme.terminal.command_decoration_error
                } else {
                    theme.sidebar_header_fg
                },
                ui_font.font_size * 0.72,
            )
            .with_font_metrics(ui_font),
        );
    }

    for (x, label, active, target) in [
        (case_x, "Aa", find.options.case_sensitive, TerminalClickTarget::FindToggleCase),
        (word_x, "ab", find.options.whole_word, TerminalClickTarget::FindToggleWord),
        (regex_x, ".*", find.options.regex, TerminalClickTarget::FindToggleRegex),
        (prev_x, "<", false, TerminalClickTarget::FindPrev),
        (next_x, ">", false, TerminalClickTarget::FindNext),
        (close_x, "x", false, TerminalClickTarget::FindClose),
    ] {
        let r = Rect::from_xywh(x, btn_y, btn_w, btn_h);
        scene.push_finite_quad(
            Quad::new(r)
                .with_background(if active {
                    theme.activity_bar_active_border.with_alpha(0.35)
                } else {
                    theme.tab_inactive_bg
                })
                .with_border(
                    if active {
                        theme.activity_bar_active_border
                    } else {
                        theme.panel_border
                    },
                    1.0,
                )
                .with_corner_radius(2.0),
        );
        scene.push_finite_text(
            GlyphRun::new(
                label.to_string(),
                Point::new(r.min_x() + 3.0, r.min_y() + 2.0),
                r,
                theme.tab_active_fg,
                ui_font.font_size * 0.72,
            )
            .with_font_metrics(ui_font),
        );
        click_targets.push((r, target));
    }
}

/// Render clickable Quick Fix menu popup for a failed command.
pub fn render_quick_fix_menu(
    menu: &TerminalQuickFixMenuState,
    pane_area: Rect,
    theme: &WorkbenchThemeStyles,
    ui_font: &FontMetrics,
    scene: &mut Scene,
    click_targets: &mut Vec<(Rect, TerminalClickTarget)>,
) {
    if !menu.open || menu.items.is_empty() {
        return;
    }
    let row_h = 24.0;
    let header_h = 20.0;
    let w = 320.0f32.min((pane_area.width() - 16.0).max(160.0));
    let visible = menu.items.len().min(6);
    let h = header_h + visible as f32 * row_h + 4.0;
    let x = pane_area.min_x() + 16.0;
    let y = (pane_area.min_y() + 24.0).min((pane_area.max_y() - h - 4.0).max(pane_area.min_y()));
    let popup = Rect::from_xywh(x, y, w, h);

    scene.push_finite_quad(
        Quad::new(popup)
            .with_background(theme.sidebar_bg)
            .with_border(theme.activity_bar_active_border, 1.0)
            .with_corner_radius(4.0),
    );
    scene.push_finite_text(
        GlyphRun::new(
            "Quick Fixes".to_string(),
            Point::new(popup.min_x() + 8.0, popup.min_y() + 3.0),
            Rect::from_xywh(popup.min_x() + 8.0, popup.min_y() + 2.0, w - 16.0, header_h),
            theme.sidebar_header_fg,
            ui_font.font_size * 0.76,
        )
        .with_font_metrics(ui_font)
        .with_style(true, false, false),
    );

    for (idx, fix) in menu.items.iter().take(visible).enumerate() {
        let ry = popup.min_y() + header_h + idx as f32 * row_h;
        let row_rect = Rect::from_xywh(popup.min_x() + 2.0, ry, w - 4.0, row_h);
        if idx == menu.selected_index {
            scene.push_finite_quad(
                Quad::new(row_rect)
                    .with_background(theme.list_active_selection_bg)
                    .with_corner_radius(2.0),
            );
        }
        scene.push_finite_text(
            GlyphRun::new(
                fix.title.clone(),
                Point::new(row_rect.min_x() + 6.0, ry + 4.0),
                row_rect,
                theme.tab_active_fg,
                ui_font.font_size * 0.8,
            )
            .with_font_metrics(ui_font),
        );
        click_targets.push((row_rect, TerminalClickTarget::ApplyQuickFix(idx)));
    }
}

/// Render inline Terminal Suggest completion popup.
pub fn render_suggest_popup(
    suggest: &TerminalSuggestState,
    pane_area: Rect,
    theme: &WorkbenchThemeStyles,
    ui_font: &FontMetrics,
    scene: &mut Scene,
    click_targets: &mut Vec<(Rect, TerminalClickTarget)>,
) {
    if !suggest.visible || suggest.items.is_empty() {
        return;
    }
    let row_h = 22.0;
    let visible = suggest.items.len().min(8);
    let w = 290.0f32.min((pane_area.width() - 16.0).max(140.0));
    let h = visible as f32 * row_h + 4.0;
    let x = pane_area.min_x() + 18.0;
    let y = (pane_area.max_y() - h - 22.0).max(pane_area.min_y() + 4.0);
    let popup = Rect::from_xywh(x, y, w, h);

    scene.push_finite_quad(
        Quad::new(popup)
            .with_background(theme.sidebar_bg)
            .with_border(theme.panel_border, 1.0)
            .with_corner_radius(4.0),
    );

    for (idx, item) in suggest.items.iter().take(visible).enumerate() {
        let ry = popup.min_y() + 2.0 + idx as f32 * row_h;
        let row_rect = Rect::from_xywh(popup.min_x() + 2.0, ry, w - 4.0, row_h);
        if idx == suggest.selected_index {
            scene.push_finite_quad(
                Quad::new(row_rect)
                    .with_background(theme.list_active_selection_bg)
                    .with_corner_radius(2.0),
            );
        }
        let kind_tag = match item.kind {
            TerminalSuggestKind::RecentCommand => "[R]",
            TerminalSuggestKind::History => "[H]",
            TerminalSuggestKind::Builtin => "[C]",
            TerminalSuggestKind::Subcommand => "[S]",
            TerminalSuggestKind::Folder => "[D]",
            TerminalSuggestKind::File => "[F]",
        };
        let label = format!("{kind_tag} {}", item.label);
        scene.push_finite_text(
            GlyphRun::new(
                label,
                Point::new(row_rect.min_x() + 6.0, ry + 3.0),
                row_rect,
                theme.tab_active_fg,
                ui_font.font_size * 0.8,
            )
            .with_font_metrics(ui_font),
        );
        click_targets.push((row_rect, TerminalClickTarget::AcceptSuggest(idx)));
    }
}

/// Render Terminal Profile selector dropdown under the header profile chevron button.
#[allow(clippy::too_many_arguments)]
pub fn render_profile_dropdown(
    dropdown: &TerminalProfileDropdownState,
    profiles: &[TerminalProfile],
    default_profile_id: Option<&str>,
    anchor_btn: Rect,
    bounds: Rect,
    theme: &WorkbenchThemeStyles,
    ui_font: &FontMetrics,
    scene: &mut Scene,
    click_targets: &mut Vec<(Rect, TerminalClickTarget)>,
) {
    if !dropdown.open || profiles.is_empty() {
        return;
    }
    let row_h = 24.0;
    let visible = profiles.len().min(10);
    let w = 220.0f32.min((bounds.width() - 8.0).max(120.0));
    let h = visible as f32 * row_h + 6.0;
    let x = (anchor_btn.max_x() - w).max(bounds.min_x() + 4.0);
    let y = anchor_btn.max_y() + 2.0;
    let popup = Rect::from_xywh(x, y, w, h);

    scene.push_finite_quad(
        Quad::new(popup)
            .with_background(theme.sidebar_bg)
            .with_border(theme.panel_border, 1.0)
            .with_corner_radius(4.0),
    );

    for (idx, prof) in profiles.iter().take(visible).enumerate() {
        let ry = popup.min_y() + 3.0 + idx as f32 * row_h;
        let row_rect = Rect::from_xywh(popup.min_x() + 2.0, ry, w - 4.0, row_h);
        if idx == dropdown.selected_index {
            scene.push_finite_quad(
                Quad::new(row_rect)
                    .with_background(theme.list_active_selection_bg)
                    .with_corner_radius(2.0),
            );
        }
        let is_default = default_profile_id == Some(prof.id.as_str());
        // Profile names only, like VS Code's launch-profile menu (no text stand-ins for icons).
        let label = if is_default {
            format!("{} (default)", prof.name)
        } else {
            prof.name.clone()
        };
        scene.push_finite_text(
            GlyphRun::new(
                label,
                Point::new(row_rect.min_x() + 6.0, ry + 4.0),
                row_rect,
                theme.tab_active_fg,
                ui_font.font_size * 0.8,
            )
            .with_font_metrics(ui_font),
        );
        click_targets.push((
            row_rect,
            TerminalClickTarget::SelectProfile(prof.id.clone()),
        ));
    }
}

/// Rows of the toolbar's `...` menu: label, the click it stands for, and whether it is checked.
pub fn more_actions_menu_rows(tabs_shown: bool) -> [(&'static str, TerminalClickTarget, bool); 2] {
    [
        ("Clear Terminal", TerminalClickTarget::ClearButton, false),
        ("Show Tabs", TerminalClickTarget::ToggleTabsSidebar, tabs_shown),
    ]
}

/// Render the toolbar's `...` (Views and More Actions) menu under its button.
#[allow(clippy::too_many_arguments)]
pub fn render_more_actions_menu(
    open: bool,
    tabs_shown: bool,
    anchor_btn: Rect,
    bounds: Rect,
    theme: &WorkbenchThemeStyles,
    ui_font: &FontMetrics,
    scene: &mut Scene,
    click_targets: &mut Vec<(Rect, TerminalClickTarget)>,
) {
    if !open {
        return;
    }
    let rows = more_actions_menu_rows(tabs_shown);
    let row_h = 24.0;
    let w = 200.0f32.min((bounds.width() - 8.0).max(120.0));
    let h = rows.len() as f32 * row_h + 8.0;
    let x = (anchor_btn.max_x() - w).max(bounds.min_x() + 4.0);
    let y = anchor_btn.max_y() + 2.0;
    let popup = Rect::from_xywh(x, y, w, h);

    scene.push_finite_quad(
        Quad::new(popup)
            .with_background(theme.sidebar_bg)
            .with_border(theme.panel_border, 1.0)
            .with_corner_radius(5.0),
    );
    let check = rustcode_platform::render::codicon("check")
        .map(|c| c.to_string())
        .unwrap_or_default();
    for (idx, (label, target, checked)) in rows.into_iter().enumerate() {
        let ry = popup.min_y() + 4.0 + idx as f32 * row_h;
        let row_rect = Rect::from_xywh(popup.min_x() + 4.0, ry, w - 8.0, row_h);
        if checked && !check.is_empty() {
            scene.push_finite_text(
                GlyphRun::new(
                    check.clone(),
                    Point::new(row_rect.min_x() + 4.0, ry + 4.0),
                    row_rect,
                    theme.tab_active_fg,
                    ui_font.font_size * 0.9,
                )
                .with_font_metrics(ui_font),
            );
        }
        scene.push_finite_text(
            GlyphRun::new(
                label.to_string(),
                Point::new(row_rect.min_x() + 24.0, ry + 4.0),
                row_rect,
                theme.tab_active_fg,
                ui_font.font_size * 0.8,
            )
            .with_font_metrics(ui_font),
        );
        click_targets.push((row_rect, target));
    }
}

/// Render the right-side Terminal Tabs sidebar with split-tree grouping, icons, color tints,
/// status dots, stale-env `!` badges, inline rename input, icon/color picker, split/move/kill actions.
#[allow(clippy::too_many_arguments)]
pub fn render_tabs_sidebar(
    sidebar_rect: Rect,
    sidebar_state: &TerminalTabsSidebarState,
    manager: &TerminalManager,
    stale_badges: &[StaleEnvBadge],
    theme: &WorkbenchThemeStyles,
    ui_font: &FontMetrics,
    scene: &mut Scene,
    click_targets: &mut Vec<(Rect, TerminalClickTarget)>,
) {
    if sidebar_rect.width() < 48.0 || sidebar_rect.height() < 24.0 {
        return;
    }
    scene.push_finite_quad(
        Quad::new(sidebar_rect)
            .with_background(theme.sidebar_bg)
            .with_border_edges(theme.panel_border, Edges::new(0.0, 0.0, 0.0, 1.0)),
    );
    scene.push_clip(sidebar_rect);

    let active_term_id = manager.active_terminal().map(|t| t.id.as_str());
    let row_h = 24.0;
    let mut y = sidebar_rect.min_y() + 4.0;

    for (tab_idx, tab) in manager.tabs().iter().enumerate() {
        let is_group = tab.pane_ids.len() > 1;
        for (pane_idx, pane_id) in tab.pane_ids.iter().enumerate() {
            if y >= sidebar_rect.max_y() {
                break;
            }
            let Some(term) = manager.terminal(pane_id) else {
                continue;
            };
            let is_active = active_term_id == Some(term.id.as_str());
            let row_rect = Rect::from_xywh(sidebar_rect.min_x() + 2.0, y, sidebar_rect.width() - 4.0, row_h);

            let tint = term
                .color
                .as_deref()
                .and_then(|c| resolve_terminal_badge_color(c, theme));
            if is_active {
                scene.push_finite_quad(
                    Quad::new(row_rect)
                        .with_background(theme.tab_active_bg)
                        .with_corner_radius(2.0),
                );
            }
            if let Some(col) = tint {
                scene.push_finite_quad(
                    Quad::new(Rect::from_xywh(row_rect.min_x(), row_rect.min_y() + 2.0, 3.0, row_h - 4.0))
                        .with_background(col),
                );
            }

            // Split-tree connector indicator for grouped panes
            let indent = if is_group {
                let conn_x = row_rect.min_x() + 7.0;
                let conn_h = if pane_idx + 1 == tab.pane_ids.len() {
                    row_h * 0.5
                } else {
                    row_h
                };
                scene.push_finite_quad(
                    Quad::new(Rect::from_xywh(conn_x, y, 1.0, conn_h))
                        .with_background(theme.panel_border),
                );
                scene.push_finite_quad(
                    Quad::new(Rect::from_xywh(conn_x, y + row_h * 0.5, 5.0, 1.0))
                        .with_background(theme.panel_border),
                );
                14.0
            } else {
                6.0
            };

            // Status dot (stale-env > running > exited/error > success > idle)
            let is_stale = stale_badges.iter().any(|b| b.terminal_id == term.id);
            let status_color = if is_stale {
                theme.terminal.ansi_bright_yellow
            } else if term.exited {
                if term.exit_code == Some(0) {
                    theme.terminal.command_decoration_default
                } else {
                    theme.terminal.command_decoration_error
                }
            } else if term.shell_integration().current_command.is_some() {
                theme.editor_info_foreground
            } else if let Some(code) = term.last_exit_code {
                if code == 0 {
                    theme.terminal.command_decoration_success
                } else {
                    theme.terminal.command_decoration_error
                }
            } else {
                theme.terminal.command_decoration_default
            };
            // The terminal's codicon, coloured by its status like VS Code's tab icons.
            let icon_x = row_rect.min_x() + indent;
            let icon_rect = Rect::from_xywh(icon_x, y, 16.0, row_h);
            let icon_color = if is_stale
                || term.exited
                || term.last_exit_code.is_some_and(|c| c != 0)
            {
                status_color
            } else {
                tint.unwrap_or(if is_active {
                    theme.tab_active_fg
                } else {
                    theme.tab_inactive_fg
                })
            };
            crate::hover::push_centered_codicon(
                scene,
                &icon_codicon_label(term.icon.as_deref()),
                icon_rect,
                16.0,
                icon_color,
                ui_font,
            );

            // Right-aligned inline action icons (Rename, Appearance, Move-to-Editor, Kill). Like
            // VS Code they show on the selected row only, so other rows keep the full width for
            // their title.
            let btn_w = 18.0;
            let kill_r = Rect::from_xywh(row_rect.max_x() - btn_w - 2.0, y + 3.0, btn_w, row_h - 6.0);
            let move_r = Rect::from_xywh(kill_r.min_x() - btn_w - 1.0, y + 3.0, btn_w, row_h - 6.0);
            let style_r = Rect::from_xywh(move_r.min_x() - btn_w - 1.0, y + 3.0, btn_w, row_h - 6.0);
            let rename_r = Rect::from_xywh(style_r.min_x() - btn_w - 1.0, y + 3.0, btn_w, row_h - 6.0);
            let show_actions = is_active;
            let show_extra_actions = show_actions && sidebar_rect.width() >= 140.0;
            let label_max_x = if show_extra_actions {
                rename_r.min_x() - 2.0
            } else if show_actions {
                kill_r.min_x() - 2.0
            } else {
                row_rect.max_x() - 4.0
            };

            let text_x = icon_rect.max_x() + 6.0;
            let text_w = (label_max_x - text_x).max(0.0);

            if sidebar_state.inline_rename_id.as_deref() == Some(term.id.as_str()) {
                let edit_r = Rect::from_xywh(text_x, y + 2.0, text_w.max(40.0), row_h - 4.0);
                scene.push_finite_quad(
                    Quad::new(edit_r)
                        .with_background(theme.terminal.background)
                        .with_border(theme.activity_bar_active_border, 1.0)
                        .with_corner_radius(2.0),
                );
                scene.push_finite_text(
                    GlyphRun::new(
                        sidebar_state.inline_rename_buffer.clone(),
                        Point::new(edit_r.min_x() + 3.0, edit_r.min_y() + 2.0),
                        edit_r,
                        theme.tab_active_fg,
                        ui_font.font_size * 0.78,
                    )
                    .with_font_metrics(ui_font),
                );
            } else {
                let stale_prefix = if is_stale { "! " } else { "" };
                let label_size = ui_font.font_size * 0.78;
                let label = ui_font.truncate_text_to_width(
                    &format!("{stale_prefix}{}", term.display_title()),
                    text_w,
                    label_size,
                );
                scene.push_finite_text(
                    GlyphRun::new(
                        label,
                        Point::new(text_x, y + 4.0),
                        Rect::from_xywh(text_x, y + 4.0, text_w, row_h - 4.0),
                        tint.unwrap_or(if is_active {
                            theme.tab_active_fg
                        } else {
                            theme.tab_inactive_fg
                        }),
                        label_size,
                    )
                    .with_font_metrics(ui_font),
                );
            }

            click_targets.push((
                row_rect,
                TerminalClickTarget::SidebarSelectTerminal {
                    tab_index: tab_idx,
                    terminal_id: term.id.clone(),
                },
            ));

            if show_actions {
                let mut actions = Vec::with_capacity(4);
                if show_extra_actions {
                    actions.extend([
                        (rename_r, "$(edit)", TerminalClickTarget::SidebarBeginRename(term.id.clone())),
                        (
                            style_r,
                            "$(symbol-color)",
                            TerminalClickTarget::SidebarToggleAppearance(term.id.clone()),
                        ),
                        (
                            move_r,
                            "$(go-to-file)",
                            TerminalClickTarget::SidebarMoveToEditor(term.id.clone()),
                        ),
                    ]);
                }
                actions.push((kill_r, "$(trash)", TerminalClickTarget::SidebarKillTerminal(term.id.clone())));
                let icon_size = (ui_font.font_size * 0.85).min(btn_w);
                for (r, icon, target) in actions {
                    let _ = push_label_glyph_runs(
                        scene,
                        icon,
                        Point::new(
                            r.min_x() + (r.width() - icon_size) / 2.0,
                            r.min_y() + (r.height() - ui_font.line_height) / 2.0,
                        ),
                        r,
                        ui_font,
                        icon_size,
                        theme.sidebar_header_fg,
                        false,
                        false,
                        false,
                    );
                    click_targets.push((r, target));
                }
            }

            if is_stale {
                let stale_r = Rect::from_xywh(icon_x + 3.0, y + 2.0, 10.0, row_h - 4.0);
                click_targets.push((
                    stale_r,
                    TerminalClickTarget::RelaunchStaleEnv(term.id.clone()),
                ));
            }

            y += row_h + 1.0;

            // Inline icon/color picker drawer directly under selected terminal row
            if sidebar_state.appearance_picker_id.as_deref() == Some(term.id.as_str()) {
                let picker_h = 46.0;
                let picker_r = Rect::from_xywh(
                    sidebar_rect.min_x() + 4.0,
                    y,
                    sidebar_rect.width() - 8.0,
                    picker_h,
                );
                scene.push_finite_quad(
                    Quad::new(picker_r)
                        .with_background(theme.terminal.background)
                        .with_border(theme.panel_border, 1.0)
                        .with_corner_radius(3.0),
                );
                // Color swatches row
                let mut sx = picker_r.min_x() + 4.0;
                for &(token, _) in BUILT_IN_TERMINAL_COLORS {
                    if let Some(c) = resolve_terminal_badge_color(token, theme) {
                        let sw = Rect::from_xywh(sx, picker_r.min_y() + 4.0, 14.0, 14.0);
                        scene.push_finite_quad(
                            Quad::new(sw).with_background(c).with_corner_radius(7.0),
                        );
                        click_targets.push((
                            sw,
                            TerminalClickTarget::SidebarSetColor {
                                terminal_id: term.id.clone(),
                                color: Some(token.to_string()),
                            },
                        ));
                        sx += 18.0;
                    }
                }
                // Icon buttons row
                let mut ix = picker_r.min_x() + 4.0;
                for &(icon_id, glyph) in BUILT_IN_TERMINAL_ICONS.iter().take(6) {
                    let ir = Rect::from_xywh(ix, picker_r.min_y() + 23.0, 22.0, 18.0);
                    if ir.max_x() > picker_r.max_x() - 2.0 {
                        break;
                    }
                    scene.push_finite_quad(
                        Quad::new(ir)
                            .with_background(theme.tab_inactive_bg)
                            .with_corner_radius(2.0),
                    );
                    let _ = glyph;
                    crate::hover::push_centered_codicon(
                        scene,
                        &icon_codicon_label(Some(icon_id)),
                        ir,
                        14.0,
                        theme.tab_active_fg,
                        ui_font,
                    );
                    click_targets.push((
                        ir,
                        TerminalClickTarget::SidebarSetIcon {
                            terminal_id: term.id.clone(),
                            icon: Some(icon_id.to_string()),
                        },
                    ));
                    ix += 24.0;
                }
                y += picker_h + 2.0;
            }
        }
    }

    // Compact list of editor-area hosted terminals with quick move-back-to-panel buttons.
    let editor_terms = manager.editor_terminals();
    if !editor_terms.is_empty() && y + 36.0 < sidebar_rect.max_y() {
        y += 6.0;
        scene.push_finite_text(
            GlyphRun::new(
                "EDITOR AREA".to_string(),
                Point::new(sidebar_rect.min_x() + 6.0, y),
                Rect::from_xywh(sidebar_rect.min_x() + 6.0, y, sidebar_rect.width() - 12.0, 14.0),
                theme.sidebar_header_fg,
                ui_font.font_size * 0.65,
            )
            .with_font_metrics(ui_font)
            .with_style(true, false, false),
        );
        y += 16.0;
        for term in editor_terms {
            if y >= sidebar_rect.max_y() {
                break;
            }
            let row_rect = Rect::from_xywh(
                sidebar_rect.min_x() + 2.0,
                y,
                sidebar_rect.width() - 4.0,
                row_h,
            );
            let back_r = Rect::from_xywh(row_rect.max_x() - 18.0, y + 3.0, 16.0, row_h - 6.0);
            let icon_rect = Rect::from_xywh(row_rect.min_x() + 6.0, y, 16.0, row_h);
            crate::hover::push_centered_codicon(
                scene,
                &icon_codicon_label(term.icon.as_deref()),
                icon_rect,
                16.0,
                theme.tab_inactive_fg,
                ui_font,
            );
            let title_x = icon_rect.max_x() + 6.0;
            scene.push_finite_text(
                GlyphRun::new(
                    term.display_title().to_string(),
                    Point::new(title_x, y + 4.0),
                    Rect::from_xywh(
                        title_x,
                        y + 4.0,
                        (back_r.min_x() - title_x - 2.0).max(0.0),
                        row_h - 4.0,
                    ),
                    theme.tab_inactive_fg,
                    ui_font.font_size * 0.76,
                )
                .with_font_metrics(ui_font),
            );
            scene.push_finite_text(
                GlyphRun::new(
                    "P".to_string(),
                    Point::new(back_r.min_x() + 3.0, back_r.min_y() + 2.0),
                    back_r,
                    theme.sidebar_header_fg,
                    ui_font.font_size * 0.68,
                )
                .with_font_metrics(ui_font),
            );
            click_targets.push((
                back_r,
                TerminalClickTarget::SidebarMoveToPanel(term.id.clone()),
            ));
            y += row_h + 1.0;
        }
    }

    scene.pop_clip();
}
