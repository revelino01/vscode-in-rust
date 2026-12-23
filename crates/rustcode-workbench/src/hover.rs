//! Shared pointer-hover feedback for workbench chrome: the VS Code hover backgrounds for list
//! rows, small toolbar icons and status bar items, and the delayed workbench tooltip.

use crate::layout::ViewPlacementRegistry;
use crate::statusbar::StatusBarView;
use crate::workbench_view::{WorkbenchSash, WorkbenchView};
use rustcode_platform::render::{
    measure_label_width, push_label_glyph_runs, FontMetrics, Point, Quad, Rect, Rgba, Scene,
    Shadow, WorkbenchThemeStyles,
};
use std::time::{Duration, Instant};

/// How long the pointer rests on an item before its tooltip shows (`workbench.hover.delay`).
pub const TOOLTIP_DELAY: Duration = Duration::from_millis(500);

/// Corner radius of the hover background behind small toolbar icons (VS Code `.action-item`).
pub const TOOLBAR_HOVER_RADIUS: f32 = 5.0;

/// Paint the `list.hoverBackground` row highlight.
pub fn push_list_hover(scene: &mut Scene, rect: Rect, theme: &WorkbenchThemeStyles) {
    if rect.is_finite_positive() {
        scene.push_finite_quad(
            Quad::new(theme.modern.row_rect(rect))
                .with_background(theme.list_hover_bg)
                .with_corner_radius(theme.modern.item_radius()),
        );
    }
}

/// Paint the background of the selected list row.
pub fn push_list_selection(scene: &mut Scene, rect: Rect, theme: &WorkbenchThemeStyles) {
    if rect.is_finite_positive() {
        scene.push_finite_quad(
            Quad::new(theme.modern.row_rect(rect))
                .with_background(theme.list_active_selection_bg)
                .with_corner_radius(theme.modern.item_radius()),
        );
    }
}

/// Paint the `toolbar.hoverBackground` rounded square behind a small toolbar icon.
pub fn push_toolbar_hover(scene: &mut Scene, rect: Rect, theme: &WorkbenchThemeStyles) {
    if rect.is_finite_positive() {
        scene.push_finite_quad(
            Quad::new(rect)
                .with_background(theme.interactive.toolbar_hover_bg)
                .with_corner_radius(TOOLBAR_HOVER_RADIUS),
        );
    }
}

/// The square, centred in `slot`, that VS Code highlights behind a 16 px toolbar icon (22 px).
pub fn toolbar_hover_rect(slot: Rect) -> Rect {
    let side = 22.0f32.min(slot.width()).min(slot.height());
    Rect::from_xywh(
        slot.min_x() + (slot.width() - side) * 0.5,
        slot.min_y() + (slot.height() - side) * 0.5,
        side,
        side,
    )
}

/// Paint the `statusBarItem.hoverBackground` highlight behind a status bar item.
pub fn push_status_item_hover(scene: &mut Scene, rect: Rect, theme: &WorkbenchThemeStyles) {
    if rect.is_finite_positive() {
        // The Modern UI rounds the highlight and keeps it 22 px high inside its taller bar.
        let inset = if theme.modern.enabled {
            ((rect.height() - 22.0) * 0.5).max(0.0)
        } else {
            0.0
        };
        scene.push_finite_quad(
            Quad::new(Rect::from_xywh(
                rect.min_x(),
                rect.min_y() + inset,
                rect.width(),
                rect.height() - inset * 2.0,
            ))
            .with_background(theme.statusbar_item_hover_bg)
            .with_corner_radius(theme.modern.item_radius()),
        );
    }
}

/// Draw a codicon label such as `$(close)` with its em box centred on `rect`'s real pixel centre
/// (the glyph's line box is the rect itself, not the text baseline).
pub fn push_centered_codicon(
    scene: &mut Scene,
    icon: &str,
    rect: Rect,
    icon_size: f32,
    color: Rgba,
    font: &FontMetrics,
) {
    if !rect.is_finite_positive() {
        return;
    }
    let boxed = font.clone().with_line_height(rect.height());
    let w = measure_label_width(icon, &boxed, icon_size);
    let _ = push_label_glyph_runs(
        scene,
        icon,
        Point::new(rect.min_x() + (rect.width() - w) * 0.5, rect.min_y()),
        rect,
        &boxed,
        icon_size,
        color,
        false,
        false,
        false,
    );
}

/// Whether `pointer` rests inside `rect`.
pub fn is_hovered(pointer: Option<Point>, rect: Rect) -> bool {
    pointer.is_some_and(|p| rect.contains(p))
}

/// Where a tooltip opens relative to the item it describes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TooltipPlacement {
    #[default]
    Below,
    Above,
    Right,
    Left,
}

/// One hoverable item under the pointer: what identifies it (for repaint), where it is, and its
/// tooltip text.
#[derive(Debug, Clone, PartialEq)]
pub struct HoverTarget {
    pub key: String,
    pub rect: Rect,
    pub tooltip: Option<String>,
    pub placement: TooltipPlacement,
}

impl HoverTarget {
    pub fn new(key: impl Into<String>, rect: Rect) -> Self {
        Self {
            key: key.into(),
            rect,
            tooltip: None,
            placement: TooltipPlacement::Below,
        }
    }

    pub fn with_tooltip(mut self, text: impl Into<String>, placement: TooltipPlacement) -> Self {
        let text = text.into();
        self.tooltip = (!text.trim().is_empty()).then_some(text);
        self.placement = placement;
        self
    }
}

/// The delayed workbench tooltip: follows the hovered item and shows after [`TOOLTIP_DELAY`].
#[derive(Debug, Clone, Default)]
pub struct TooltipState {
    target: Option<HoverTarget>,
    since: Option<Instant>,
    shown: bool,
}

impl TooltipState {
    /// Track the item now under the pointer. Moving to another item restarts the delay.
    /// Returns `true` when the visible tooltip changed (so the window should repaint).
    pub fn set_target(&mut self, target: Option<HoverTarget>, now: Instant) -> bool {
        let target = target.filter(|t| t.tooltip.is_some());
        let same = match (&self.target, &target) {
            (Some(a), Some(b)) => a.key == b.key && a.tooltip == b.tooltip,
            (None, None) => true,
            _ => false,
        };
        if same {
            if let (Some(cur), Some(new)) = (&mut self.target, target) {
                cur.rect = new.rect;
            }
            return false;
        }
        let was_shown = self.shown;
        self.since = target.as_ref().map(|_| now);
        self.target = target;
        self.shown = false;
        was_shown
    }

    /// Hide the tooltip and forget the item (pointer left, clicked, or typed).
    pub fn hide(&mut self) -> bool {
        let was_shown = self.shown;
        self.target = None;
        self.since = None;
        self.shown = false;
        was_shown
    }

    /// When the pending tooltip is due, if one is waiting.
    pub fn deadline(&self) -> Option<Instant> {
        if self.shown {
            return None;
        }
        self.target.as_ref()?;
        self.since.map(|s| s + TOOLTIP_DELAY)
    }

    /// Show the pending tooltip once its delay has passed. Returns `true` when it just appeared.
    pub fn poll(&mut self, now: Instant) -> bool {
        match self.deadline() {
            Some(due) if now >= due => {
                self.shown = true;
                true
            }
            _ => false,
        }
    }

    pub fn is_shown(&self) -> bool {
        self.shown && self.target.is_some()
    }

    /// The text of the visible tooltip.
    pub fn visible_text(&self) -> Option<&str> {
        if !self.shown {
            return None;
        }
        self.target.as_ref()?.tooltip.as_deref()
    }

    /// Where the visible tooltip box is drawn inside `window`.
    pub fn box_rect(&self, window: Rect, font: &FontMetrics) -> Option<Rect> {
        let target = self.target.as_ref().filter(|_| self.shown)?;
        let text = target.tooltip.as_deref()?;
        let lines: Vec<&str> = text.lines().collect();
        let text_w = lines
            .iter()
            .map(|l| measure_label_width(l, font, font.font_size))
            .fold(0.0f32, f32::max);
        let w = (text_w + 2.0 * PAD_X).min(window.width().max(1.0));
        let h = lines.len().max(1) as f32 * font.line_height + 2.0 * PAD_Y;
        let a = target.rect;
        let (mut x, mut y) = match target.placement {
            TooltipPlacement::Below => (a.min_x(), a.max_y() + GAP),
            TooltipPlacement::Above => (a.min_x(), a.min_y() - GAP - h),
            TooltipPlacement::Right => (a.max_x() + GAP, a.min_y() + (a.height() - h) * 0.5),
            TooltipPlacement::Left => (a.min_x() - GAP - w, a.min_y() + (a.height() - h) * 0.5),
        };
        // Flip to the other side when there is no room, then keep it inside the window.
        if y + h > window.max_y() && target.placement == TooltipPlacement::Below {
            y = a.min_y() - GAP - h;
        }
        if y < window.min_y() && target.placement == TooltipPlacement::Above {
            y = a.max_y() + GAP;
        }
        if x + w > window.max_x() && target.placement == TooltipPlacement::Right {
            x = a.min_x() - GAP - w;
        }
        x = x.min(window.max_x() - w).max(window.min_x());
        y = y.min(window.max_y() - h).max(window.min_y());
        Some(Rect::from_xywh(x, y, w, h))
    }

    /// Draw the tooltip (VS Code workbench hover: hover widget colours, 3 px corners, shadow).
    pub fn render(
        &self,
        window: Rect,
        theme: &WorkbenchThemeStyles,
        font: &FontMetrics,
        scene: &mut Scene,
    ) {
        let (Some(rect), Some(text)) = (self.box_rect(window, font), self.visible_text()) else {
            return;
        };
        scene.push_finite_rounded_shadow(
            Shadow::new(
                rect,
                Point::new(0.0, 2.0),
                8.0,
                0.0,
                theme.widgets.widget_shadow,
            )
            .with_corner_radius(3.0),
        );
        scene.push_finite_quad(
            Quad::new(rect)
                .with_background(theme.widgets.hover_bg)
                .with_border(theme.widgets.hover_border, 1.0)
                .with_corner_radius(3.0),
        );
        scene.push_clip(rect);
        for (i, line) in text.lines().enumerate() {
            let y = rect.min_y() + PAD_Y + i as f32 * font.line_height;
            let line_rect = Rect::from_xywh(
                rect.min_x() + PAD_X,
                y,
                (rect.width() - 2.0 * PAD_X).max(0.0),
                font.line_height,
            );
            let _ = push_label_glyph_runs(
                scene,
                line,
                Point::new(line_rect.min_x(), y),
                line_rect,
                font,
                font.font_size,
                tooltip_fg(theme),
                false,
                false,
                false,
            );
        }
        scene.pop_clip();
    }
}

fn tooltip_fg(theme: &WorkbenchThemeStyles) -> Rgba {
    theme.interactive.hover_widget_fg
}

/// Pointer hover shared by the workbench parts: where the pointer is, which item it rests on,
/// and the tooltip that item shows.
#[derive(Debug, Clone, Default)]
pub struct PointerHover {
    pub pos: Option<Point>,
    /// Workbench sash under the pointer: it shows `sash.hoverBorder` once the pointer has rested
    /// on it for [`Self::sash_hover_delay`].
    pub sash: Option<WorkbenchSash>,
    /// `workbench.sash.hoverDelay` (`None`: VS Code's default, 300 ms).
    pub sash_hover_delay: Option<Duration>,
    /// Sash under the pointer whose hover border is still waiting for the delay, and when the
    /// pointer reached it.
    pending_sash: Option<(PendingSash, Instant)>,
    /// Workbench bounds of the last pointer move (to re-run it when a sash delay passes).
    bounds: Option<Rect>,
    key: Option<String>,
    revision: u64,
    pub tooltip: TooltipState,
}

/// A sash waiting to show its hover border.
#[derive(Debug, Clone, PartialEq)]
enum PendingSash {
    Workbench(WorkbenchSash),
    EditorGroup(Vec<bool>),
}

/// VS Code's `workbench.sash.hoverDelay` default.
pub const SASH_HOVER_DELAY: Duration = Duration::from_millis(300);

impl PointerHover {
    fn sash_delay(&self) -> Duration {
        self.sash_hover_delay.unwrap_or(SASH_HOVER_DELAY)
    }

    /// Rest the pointer on `sash` (or leave sashes with `None`): returns whether its hover
    /// border shows yet.
    fn rest_on_sash(&mut self, sash: Option<PendingSash>, now: Instant) -> bool {
        let Some(sash) = sash else {
            self.pending_sash = None;
            return false;
        };
        let since = match &self.pending_sash {
            Some((current, since)) if *current == sash => *since,
            _ => now,
        };
        self.pending_sash = Some((sash, since));
        now.saturating_duration_since(since) >= self.sash_delay()
    }

    /// When the hovered sash's border is due, if it is still waiting.
    fn sash_deadline(&self, now: Instant) -> Option<Instant> {
        let (_, since) = self.pending_sash.as_ref()?;
        let due = *since + self.sash_delay();
        (due > now).then_some(due)
    }

    /// Changes whenever the hovered item or the visible tooltip changes (the window repaints).
    pub fn revision(&self) -> u64 {
        self.revision
    }

    fn set(&mut self, pos: Option<Point>, target: Option<HoverTarget>, now: Instant) {
        self.pos = pos;
        let key = target.as_ref().map(|t| t.key.clone());
        let tip_changed = self.tooltip.set_target(target, now);
        if key != self.key || tip_changed {
            self.key = key;
            self.revision = self.revision.wrapping_add(1);
        }
    }
}

impl WorkbenchView {
    /// Track the pointer over the workbench chrome: lights the item under it and arms its tooltip.
    pub fn update_pointer_hover(&mut self, pos: Point, bounds: Rect) {
        let now = Instant::now();
        self.pointer_hover.bounds = Some(bounds);
        self.activity_bar.hover_pos = None;
        self.status_bar.hover_pos = None;
        self.explorer.hover_pos = None;
        self.scm_view.hover_pos = None;
        self.pointer_hover.sash = None;
        self.editor_area.hovered_sash = None;
        // Lists and trees show their overlay scrollbar while the pointer is over them.
        if rustcode_platform::render::scrollbar_pointer_moved(bounds.contains(pos).then_some(pos))
        {
            self.pointer_hover.revision = self.pointer_hover.revision.wrapping_add(1);
        }
        let regions = self.compute_regions(bounds);
        let editor_pos = (bounds.contains(pos) && !self.chrome_hover_blocked()).then_some(pos);
        if self
            .editor_area
            .update_editor_pointer(editor_pos, regions.editor_area)
        {
            self.pointer_hover.revision = self.pointer_hover.revision.wrapping_add(1);
        }
        if self.chrome_hover_blocked() || !bounds.contains(pos) {
            self.pointer_hover.set(Some(pos), None, now);
            return;
        }
        let mut target = None;
        let editor_sash = self
            .editor_area
            .model
            .compute_sashes(regions.editor_area)
            .into_iter()
            .find(|s| s.rect.contains(pos));
        let workbench_sash = self
            .compute_sashes_for_bounds(bounds)
            .into_iter()
            .find(|(_, r)| r.contains(pos));
        let pending = match (&workbench_sash, &editor_sash) {
            (Some((kind, _)), _) => Some(PendingSash::Workbench(*kind)),
            (None, Some(sash)) => Some(PendingSash::EditorGroup(sash.split_path.clone())),
            (None, None) => None,
        };
        // Sashes light up only after the pointer rests on them (`workbench.sash.hoverDelay`).
        let sash_lit = self.pointer_hover.rest_on_sash(pending, now);
        if let Some((kind, rect)) = workbench_sash {
            if sash_lit {
                self.pointer_hover.sash = Some(kind);
            }
            target = Some(HoverTarget::new(
                format!("sash:{kind:?}:{}", if sash_lit { "lit" } else { "wait" }),
                rect,
            ));
        } else if let Some(sash) = editor_sash {
            target = Some(HoverTarget::new(
                format!(
                    "editor-sash:{:?}:{}",
                    sash.split_path,
                    if sash_lit { "lit" } else { "wait" }
                ),
                sash.rect,
            ));
            if sash_lit {
                self.editor_area.hovered_sash = Some(sash.split_path);
            }
        } else if self.layout.is_activity_bar_effectively_visible()
            && regions.activity_bar.contains(pos)
        {
            self.activity_bar.hover_pos = Some(pos);
            target = self.activity_bar.hover_target_at(pos, regions.activity_bar);
        } else if self.layout.status_bar_visible && regions.status_bar.contains(pos) {
            self.status_bar.hover_pos = Some(pos);
            let font = self.last_ui_font();
            target = match self.merged_status_bar() {
                Some(merged) => {
                    let mut view = StatusBarView::new(merged);
                    view.localizer = self.status_bar.localizer.clone();
                    view.hover_target_at(pos, regions.status_bar, &font)
                }
                None => self
                    .status_bar
                    .hover_target_at(pos, regions.status_bar, &font),
            };
        } else if self.layout.panel_visible && regions.panel.contains(pos) {
            target = self
                .panel_tab_bounds
                .read()
                .iter()
                .find(|(_, r)| r.contains(pos))
                .and_then(|(id, rect)| {
                    let tip = match id.as_str() {
                        "maximize" if self.layout.panel_maximized => "Restore Panel Size",
                        "maximize" => "Maximize Panel Size",
                        "close" => "Hide Panel",
                        _ => return None,
                    };
                    Some(
                        HoverTarget::new(format!("panel:{id}"), toolbar_hover_rect(*rect))
                            .with_tooltip(tip, TooltipPlacement::Below),
                    )
                })
                .or_else(|| {
                    // Terminal actions in the panel title bar.
                    let terminal_active = ViewPlacementRegistry::normalize_view_id(
                        &self.layout.active_panel_tab,
                    ) == "terminal";
                    let title_row = Rect::from_xywh(
                        regions.panel.min_x(),
                        regions.panel.min_y(),
                        regions.panel.width(),
                        26.0,
                    );
                    if !terminal_active || !title_row.contains(pos) {
                        return None;
                    }
                    let (key, rect, tip) = self.terminal_panel.toolbar_hover_target(pos)?;
                    Some(
                        HoverTarget::new(format!("terminal:{key}"), toolbar_hover_rect(rect))
                            .with_tooltip(tip, TooltipPlacement::Below),
                    )
                });
        } else if self.layout.sidebar_visible && regions.sidebar.contains(pos) {
            match ViewPlacementRegistry::normalize_view_id(&self.layout.active_sidebar_view) {
                "scm" => {
                    self.scm_view.hover_pos = Some(pos);
                    target = self.scm_view.hover_target_at(pos);
                }
                "explorer" => {
                    self.explorer.hover_pos = Some(pos);
                    target = self.explorer.hover_target_at(pos, regions.sidebar);
                }
                _ => {}
            }
        }
        self.pointer_hover.set(Some(pos), target, now);
    }

    /// Forget the pointer (it left the window). Returns `true` when something was lit.
    pub fn clear_pointer_hover(&mut self) -> bool {
        let before = self.pointer_hover.revision();
        let had_pos = self.pointer_hover.pos.is_some();
        self.activity_bar.hover_pos = None;
        self.status_bar.hover_pos = None;
        self.explorer.hover_pos = None;
        self.scm_view.hover_pos = None;
        self.pointer_hover.sash = None;
        self.pointer_hover.pending_sash = None;
        self.editor_area.hovered_sash = None;
        let editor_changed = self.editor_area.update_editor_pointer(None, Rect::zero());
        let sliders_changed = rustcode_platform::render::scrollbar_pointer_moved(None);
        self.pointer_hover.set(None, None, Instant::now());
        had_pos || editor_changed || sliders_changed || before != self.pointer_hover.revision()
    }

    /// `true` while something animates on its own (scrollbar sliders fading out), so the
    /// window keeps repainting.
    pub fn is_animating(&self, now: Instant) -> bool {
        self.editor_area.is_scrollbar_fading(now)
            || rustcode_platform::render::scrollbars_animating(now)
    }

    /// Hide the tooltip without moving the hover (a click, key press or scroll).
    pub fn dismiss_tooltip(&mut self) {
        if self.pointer_hover.tooltip.hide() {
            self.pointer_hover.revision = self.pointer_hover.revision.wrapping_add(1);
        }
    }

    /// Changes whenever the hovered chrome item or its tooltip changes.
    pub fn hover_revision(&self) -> u64 {
        self.pointer_hover.revision()
    }

    /// Show a tooltip whose delay has passed. Returns `true` when one just appeared.
    pub fn poll_tooltip(&mut self, now: Instant) -> bool {
        let mut changed = false;
        if self.pointer_hover.tooltip.poll(now) {
            self.pointer_hover.revision = self.pointer_hover.revision.wrapping_add(1);
            changed = true;
        }
        // A sash the pointer rests on lights up once its hover delay has passed.
        if self.pointer_hover.pending_sash.is_some()
            && self.pointer_hover.sash_deadline(now).is_none()
            && self.pointer_hover.sash.is_none()
            && self.editor_area.hovered_sash.is_none()
        {
            if let Some(pos) = self.pointer_hover.pos {
                if let Some(bounds) = self.pointer_hover.bounds {
                    self.update_pointer_hover(pos, bounds);
                    changed = true;
                }
            }
        }
        changed
    }

    /// When a pending tooltip, or the hover border of the sash under the pointer, is due.
    pub fn tooltip_deadline(&self) -> Option<Instant> {
        let sash = self.pointer_hover.sash_deadline(Instant::now());
        match (self.pointer_hover.tooltip.deadline(), sash) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// Menus, pickers and dialogs take the pointer: chrome under them does not light up.
    fn chrome_hover_blocked(&self) -> bool {
        self.is_command_palette_open
            || self.prompt_overlay.is_open()
            || self.refactor_preview.is_visible
            || self.notifications.has_modal()
            || self.context_menu.is_open
            || self.activity_bar.is_popup_open()
            || self.status_bar.has_overlay_open()
            || (self.layout.title_bar_visible && self.title_bar.is_dropdown_open())
            || self.active_sash.is_some()
    }
}

const PAD_X: f32 = 8.0;
const PAD_Y: f32 = 4.0;
const GAP: f32 = 4.0;

#[cfg(test)]
mod tests {
    use super::*;

    fn target(key: &str, tip: &str) -> HoverTarget {
        HoverTarget::new(key, Rect::from_xywh(10.0, 10.0, 100.0, 22.0))
            .with_tooltip(tip, TooltipPlacement::Below)
    }

    #[test]
    fn tooltip_shows_only_after_the_hover_delay() {
        let mut tip = TooltipState::default();
        let t0 = Instant::now();
        tip.set_target(Some(target("a", "/ws/a.rs")), t0);
        assert!(!tip.poll(t0 + Duration::from_millis(100)));
        assert!(tip.visible_text().is_none());
        assert_eq!(tip.deadline(), Some(t0 + TOOLTIP_DELAY));
        assert!(tip.poll(t0 + Duration::from_millis(520)));
        assert_eq!(tip.visible_text(), Some("/ws/a.rs"));
        assert_eq!(tip.deadline(), None);
    }

    #[test]
    fn moving_to_another_item_restarts_the_delay_and_leaving_hides() {
        let mut tip = TooltipState::default();
        let t0 = Instant::now();
        tip.set_target(Some(target("a", "A")), t0);
        tip.poll(t0 + Duration::from_millis(600));
        // Same item again keeps it visible.
        assert!(!tip.set_target(Some(target("a", "A")), t0 + Duration::from_millis(700)));
        assert!(tip.is_shown());
        // Another item hides it until its own delay passes.
        assert!(tip.set_target(Some(target("b", "B")), t0 + Duration::from_millis(800)));
        assert!(!tip.is_shown());
        assert!(tip.poll(t0 + Duration::from_millis(1400)));
        assert_eq!(tip.visible_text(), Some("B"));
        assert!(tip.set_target(None, t0 + Duration::from_millis(1500)));
        assert!(tip.deadline().is_none());
    }

    #[test]
    fn items_without_text_never_get_a_tooltip() {
        let mut tip = TooltipState::default();
        let t0 = Instant::now();
        tip.set_target(
            Some(HoverTarget::new("row", Rect::from_xywh(0.0, 0.0, 9.0, 9.0))),
            t0,
        );
        assert!(tip.deadline().is_none());
        assert!(!tip.poll(t0 + Duration::from_secs(2)));
    }

    #[test]
    fn tooltip_box_stays_inside_the_window_and_renders_its_text() {
        let font = FontMetrics::default_ui();
        let theme = WorkbenchThemeStyles::dark_default();
        let window = Rect::from_xywh(0.0, 0.0, 300.0, 200.0);
        let mut tip = TooltipState::default();
        let t0 = Instant::now();
        let near_bottom = HoverTarget::new("s", Rect::from_xywh(250.0, 180.0, 40.0, 20.0))
            .with_tooltip("Status item", TooltipPlacement::Above);
        tip.set_target(Some(near_bottom), t0);
        tip.poll(t0 + TOOLTIP_DELAY);
        let r = tip.box_rect(window, &font).expect("visible");
        assert!(r.max_x() <= window.max_x() + 0.01 && r.min_x() >= 0.0);
        assert!(r.max_y() <= 180.0);
        let mut scene = Scene::new();
        tip.render(window, &theme, &font, &mut scene);
        assert!(scene.contains_text("Status item"));
    }

    #[test]
    fn toolbar_hover_is_a_rounded_22px_square() {
        let theme = WorkbenchThemeStyles::dark_default();
        let mut scene = Scene::new();
        let r = toolbar_hover_rect(Rect::from_xywh(0.0, 0.0, 28.0, 35.0));
        assert_eq!((r.width(), r.height()), (22.0, 22.0));
        push_toolbar_hover(&mut scene, r, &theme);
        let q = scene.quads()[0];
        assert_eq!(q.background, Some(theme.interactive.toolbar_hover_bg));
        assert!(q.corner_radii.top_left >= TOOLBAR_HOVER_RADIUS - 0.01);
    }

    fn move_to(wb: &mut WorkbenchView, pos: Point, bounds: Rect) {
        use rustcode_platform::render::{InputEvent, MouseMoveEvent, View};
        let _ = wb.handle_event(
            &InputEvent::MouseMove(MouseMoveEvent { position: pos }),
            bounds,
        );
    }

    #[test]
    fn activity_bar_icon_brightens_and_shows_title_with_shortcut() {
        use rustcode_platform::render::View;
        let mut wb = WorkbenchView::new();
        let bounds = Rect::from_xywh(0.0, 0.0, 1280.0, 800.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_ui();
        let mut scene = Scene::new();
        wb.render(bounds, &theme, &font, &mut scene);
        let regions = wb.compute_regions(bounds);
        // The second entry (Search) is not the active one, so it is drawn dim until hovered.
        let (_, slot) = wb.activity_bar.item_rects(regions.activity_bar)[1];
        let rev = wb.hover_revision();
        move_to(
            &mut wb,
            Point::new(slot.min_x() + 10.0, slot.min_y() + 10.0),
            bounds,
        );
        assert!(wb.hover_revision() != rev, "hovering a new item repaints");
        assert!(wb.tooltip_deadline().is_some());

        let mut lit = Scene::new();
        wb.activity_bar
            .render(regions.activity_bar, &theme, &font, &mut lit);
        let search_glyph = rustcode_platform::render::codicon("search")
            .unwrap()
            .to_string();
        let run = lit
            .glyph_runs()
            .into_iter()
            .find(|r| r.text == search_glyph)
            .expect("search icon");
        assert_eq!(run.color, theme.activity_bar_fg);
        // The icon's line box is its slot, so it sits on the slot's centre.
        assert_eq!(run.origin.y, slot.min_y());
        assert_eq!(run.line_height, Some(slot.height()));

        assert!(wb.poll_tooltip(Instant::now() + TOOLTIP_DELAY));
        let mut with_tip = Scene::new();
        wb.render(bounds, &theme, &font, &mut with_tip);
        let expected = if cfg!(target_os = "macos") {
            "Search (\u{21e7}\u{2318}F)"
        } else {
            "Search (Ctrl+Shift+F)"
        };
        assert!(with_tip.contains_text(expected));

        // Leaving the window takes the light and the tooltip away.
        assert!(wb.clear_pointer_hover());
        let mut gone = Scene::new();
        wb.render(bounds, &theme, &font, &mut gone);
        assert!(!gone.contains_text(expected));
    }

    #[test]
    fn status_bar_item_with_a_command_gets_the_hover_background() {
        use rustcode_platform::render::View;
        let mut wb = WorkbenchView::new();
        let bounds = Rect::from_xywh(0.0, 0.0, 1280.0, 800.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_ui();
        let mut scene = Scene::new();
        wb.render(bounds, &theme, &font, &mut scene);
        let regions = wb.compute_regions(bounds);
        let ui = wb.last_ui_font();
        let (item, rect) = wb
            .status_bar
            .item_rects(regions.status_bar, &ui)
            .into_iter()
            .find(|(i, _)| i.command.is_some())
            .expect("a clickable status bar item");
        move_to(
            &mut wb,
            Point::new(rect.min_x() + 2.0, rect.min_y() + 5.0),
            bounds,
        );
        let mut lit = Scene::new();
        wb.render(bounds, &theme, &font, &mut lit);
        let hover = crate::statusbar::StatusBarView::item_hover_rect(rect, regions.status_bar);
        assert!(
            lit.quads()
                .iter()
                .any(|q| q.bounds == hover && q.background == Some(theme.statusbar_item_hover_bg)),
            "status item {} should light up",
            item.id
        );
    }

    #[test]
    fn menus_and_palette_block_chrome_hover() {
        let mut wb = WorkbenchView::new();
        let bounds = Rect::from_xywh(0.0, 0.0, 1280.0, 800.0);
        wb.is_command_palette_open = true;
        let regions = wb.compute_regions(bounds);
        let p = Point::new(
            regions.activity_bar.min_x() + 5.0,
            regions.activity_bar.min_y() + 5.0,
        );
        move_to(&mut wb, p, bounds);
        assert!(wb.activity_bar.hover_pos.is_none());
        assert!(wb.tooltip_deadline().is_none());
    }

    /// Hand-test note P3: the side bar sash is an invisible 4 px drag area, coloured with
    /// `sash.hoverBorder` only while the pointer is over it.
    #[test]
    fn workbench_sash_is_invisible_until_hovered() {
        use rustcode_platform::render::View;
        let mut wb = WorkbenchView::new();
        let bounds = Rect::from_xywh(0.0, 0.0, 1280.0, 800.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_ui();
        let (kind, rect) = wb
            .compute_sashes_for_bounds(bounds)
            .into_iter()
            .find(|(k, _)| *k == WorkbenchSash::Sidebar)
            .expect("side bar sash");
        assert!((rect.width() - 4.0).abs() < 0.01);
        let sash_quads = |wb: &WorkbenchView| {
            let mut scene = Scene::new();
            wb.render(bounds, &theme, &font, &mut scene);
            scene
                .quads()
                .iter()
                .filter(|q| q.bounds == rect && q.background == Some(theme.sash_hover))
                .count()
        };
        assert_eq!(sash_quads(&wb), 0);
        let rev = wb.hover_revision();
        move_to(
            &mut wb,
            Point::new(rect.min_x() + 2.0, rect.min_y() + 200.0),
            bounds,
        );
        // The border waits for `workbench.sash.hoverDelay` (300 ms) before it shows.
        assert_eq!(wb.pointer_hover.sash, None);
        assert_eq!(sash_quads(&wb), 0);
        let due = wb.tooltip_deadline().expect("sash border is scheduled");
        let wait = due.saturating_duration_since(Instant::now());
        assert!(wait <= SASH_HOVER_DELAY && wait >= SASH_HOVER_DELAY / 2, "{wait:?}");
        assert!(!wb.poll_tooltip(Instant::now()));
        assert_eq!(wb.pointer_hover.sash, None);

        wb.pointer_hover.sash_hover_delay = Some(Duration::ZERO);
        assert!(wb.poll_tooltip(Instant::now()));
        assert_eq!(wb.pointer_hover.sash, Some(kind));
        assert_ne!(wb.hover_revision(), rev, "lighting the sash repaints");
        assert_eq!(sash_quads(&wb), 1);
        assert!(wb.clear_pointer_hover());
        assert_eq!(sash_quads(&wb), 0);
    }
}
