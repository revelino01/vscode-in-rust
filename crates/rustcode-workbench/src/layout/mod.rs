//! Workbench layout models matching VS Code's shell regions.
//!
//! Supports:
//! - `workbench.sideBar.location` (`Left` / `Right`), swapping Primary and Secondary Sidebars
//! - `workbench.activityBar.location` (`Default` / `Top` / `Bottom` / `Hidden`)
//! - Flexible view-container placement across Primary Sidebar, Secondary Sidebar, and Panel
//! - Panel positions (`Bottom` / `Top` / `Left` / `Right`) and Maximize Panel
//! - Centered Layout with configurable max width & side margins
//! - Full `ZenModeConfig` (`full_screen`, `center_layout`, `hide_line_numbers`, `hide_tabs`,
//!   `hide_status_bar`, `hide_activity_bar`, `hide_layout`, `silent_notifications`, `restore`)
//!   plus double-`Esc` exit timing helper ([`ZenModeEscTracker`])
//! - Floating / Auxiliary editor window management ([`AuxiliaryWindowManager`])

pub mod auxiliary;
pub mod views;

pub use auxiliary::{
    AuxiliaryEditorEntry, AuxiliaryWindowBounds, AuxiliaryWindowEvent, AuxiliaryWindowId,
    AuxiliaryWindowManager, AuxiliaryWindowSpec,
};
pub use views::{ViewLocation, ViewPlacementEntry, ViewPlacementRegistry};

use parking_lot::{Mutex, RwLock};
use rustcode_platform::render::{Point, Rect};
use serde::{Deserialize, Serialize};
use std::ops::{Deref, DerefMut};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// VS Code command ID for toggling maximized panel height/width.
pub const CMD_TOGGLE_MAXIMIZED_PANEL: &str = "workbench.action.toggleMaximizedPanel";

/// Legacy 3-way panel position enum preserved for backwards compatibility with existing callers.
/// Use [`PanelDockPosition`] (and [`WorkbenchLayout::effective_panel_position`]) for full 4-way
/// `Bottom` / `Top` / `Left` / `Right` positioning.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum PanelPosition {
    #[default]
    Bottom,
    Left,
    Right,
}

impl PanelPosition {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Bottom => "bottom",
            Self::Left => "left",
            Self::Right => "right",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "left" => Self::Left,
            "right" => Self::Right,
            _ => Self::Bottom,
        }
    }
}

/// Full 4-way panel dock position (`workbench.panel.defaultLocation`), including `Top`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum PanelDockPosition {
    #[default]
    Bottom,
    Top,
    Left,
    Right,
}

impl PanelDockPosition {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Bottom => "bottom",
            Self::Top => "top",
            Self::Left => "left",
            Self::Right => "right",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "top" => Self::Top,
            "left" => Self::Left,
            "right" => Self::Right,
            _ => Self::Bottom,
        }
    }

    pub fn is_horizontal(self) -> bool {
        matches!(self, Self::Bottom | Self::Top)
    }

    pub fn to_legacy_panel_position(self) -> PanelPosition {
        match self {
            Self::Bottom | Self::Top => PanelPosition::Bottom,
            Self::Left => PanelPosition::Left,
            Self::Right => PanelPosition::Right,
        }
    }
}

impl From<PanelPosition> for PanelDockPosition {
    fn from(value: PanelPosition) -> Self {
        match value {
            PanelPosition::Bottom => Self::Bottom,
            PanelPosition::Left => Self::Left,
            PanelPosition::Right => Self::Right,
        }
    }
}

/// Primary Sidebar location (`workbench.sideBar.location`).
/// When `Right`, Primary Sidebar (and vertical Activity Bar) move to the right side of the
/// window while the Secondary Sidebar swaps to the left side.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum SideBarLocation {
    #[default]
    Left,
    Right,
}

impl SideBarLocation {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Right => "right",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        if s.trim().eq_ignore_ascii_case("right") {
            Self::Right
        } else {
            Self::Left
        }
    }

    pub fn opposite(self) -> Self {
        match self {
            Self::Left => Self::Right,
            Self::Right => Self::Left,
        }
    }
}

/// Activity Bar placement (`workbench.activityBar.location`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ActivityBarLocation {
    /// Traditional vertical bar adjacent to the Primary Sidebar.
    #[default]
    Default,
    /// Compact horizontal bar embedded inside the top header of the Primary Sidebar.
    Top,
    /// Compact horizontal bar embedded inside the bottom footer of the Primary Sidebar.
    Bottom,
    /// Activity Bar completely hidden.
    Hidden,
}

impl ActivityBarLocation {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Top => "top",
            Self::Bottom => "bottom",
            Self::Hidden => "hidden",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "top" => Self::Top,
            "bottom" => Self::Bottom,
            "hidden" => Self::Hidden,
            _ => Self::Default,
        }
    }

    pub fn is_compact(self) -> bool {
        matches!(self, Self::Top | Self::Bottom)
    }
}

/// Configuration for Centered Editor Layout (`workbench.editor.centeredLayout*`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CenteredLayoutConfig {
    pub enabled: bool,
    /// Maximum logical pixel width of the centered editor region.
    pub max_width: f32,
    /// Minimum proportional margin on each side (`0.0..=0.4`, e.g. `0.15` = 15% each side).
    pub side_margin_ratio: f32,
    /// Auto-disable margins when multiple editor groups are open side-by-side.
    pub auto_resize: bool,
}

impl Default for CenteredLayoutConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            max_width: 960.0,
            side_margin_ratio: 0.15,
            auto_resize: true,
        }
    }
}

impl CenteredLayoutConfig {
    /// Computes `(left_margin, centered_editor, right_margin)` inside `editor_area`.
    pub fn apply(&self, editor_area: Rect) -> (Rect, Rect, Rect) {
        if !self.enabled || !editor_area.is_finite_positive() {
            return (Rect::zero(), editor_area, Rect::zero());
        }
        let ratio = if self.side_margin_ratio.is_finite() {
            self.side_margin_ratio.clamp(0.0, 0.4)
        } else {
            0.15
        };
        let max_w = if self.max_width.is_finite() {
            self.max_width.clamp(240.0, 4096.0)
        } else {
            960.0
        };
        let min_content_w = 320.0f32.min(editor_area.width());
        let target_by_ratio = editor_area.width() * (1.0 - 2.0 * ratio);
        let content_w = target_by_ratio
            .min(max_w)
            .clamp(min_content_w, editor_area.width());
        let side_w = ((editor_area.width() - content_w) * 0.5).max(0.0);
        let left = Rect::from_xywh(
            editor_area.min_x(),
            editor_area.min_y(),
            side_w,
            editor_area.height(),
        );
        let center = Rect::from_xywh(
            editor_area.min_x() + side_w,
            editor_area.min_y(),
            content_w,
            editor_area.height(),
        );
        let right = Rect::from_xywh(
            center.max_x(),
            editor_area.min_y(),
            (editor_area.max_x() - center.max_x()).max(0.0),
            editor_area.height(),
        );
        (left, center, right)
    }
}

/// Full VS Code `zenMode.*` configuration options.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZenModeConfig {
    /// Enter OS full-screen mode when activating Zen Mode (`zenMode.fullScreen`).
    pub full_screen: bool,
    /// Enable Centered Layout in Zen Mode (`zenMode.centerLayout`).
    pub center_layout: bool,
    /// Hide editor line numbers in Zen Mode (`zenMode.hideLineNumbers`).
    pub hide_line_numbers: bool,
    /// Hide editor tab bar in Zen Mode (`zenMode.showTabs = "none"`).
    pub hide_tabs: bool,
    /// Hide Status Bar in Zen Mode (`zenMode.hideStatusBar`).
    pub hide_status_bar: bool,
    /// Hide Activity Bar in Zen Mode (`zenMode.hideActivityBar`).
    pub hide_activity_bar: bool,
    /// Hide Primary/Secondary Sidebars, Panel, and Title Bar (`zenMode.hideLayout`).
    pub hide_layout: bool,
    /// Suppress non-error notifications while in Zen Mode (`zenMode.silentNotifications`).
    pub silent_notifications: bool,
    /// Restore Zen Mode across restarts (`zenMode.restore`).
    pub restore: bool,
}

impl Default for ZenModeConfig {
    fn default() -> Self {
        Self {
            full_screen: true,
            center_layout: true,
            hide_line_numbers: true,
            hide_tabs: true,
            hide_status_bar: true,
            hide_activity_bar: true,
            hide_layout: true,
            silent_notifications: true,
            restore: true,
        }
    }
}

/// Tracks double-`Esc` presses to exit Zen Mode within a configurable time window (default 500ms).
#[derive(Debug, Clone)]
pub struct ZenModeEscTracker {
    last_escape: Option<Instant>,
    pub window: Duration,
}

impl Default for ZenModeEscTracker {
    fn default() -> Self {
        Self::new(Duration::from_millis(500))
    }
}

impl ZenModeEscTracker {
    pub fn new(window: Duration) -> Self {
        Self {
            last_escape: None,
            window,
        }
    }

    /// Record an `Esc` key press at `now`. Returns `true` if a second `Esc` occurred within
    /// `self.window`, signalling that Zen Mode should exit (and resetting the tracker).
    pub fn on_escape_at(&mut self, now: Instant) -> bool {
        if let Some(prev) = self.last_escape {
            if now.saturating_duration_since(prev) <= self.window {
                self.last_escape = None;
                return true;
            }
        }
        self.last_escape = Some(now);
        false
    }

    /// Record an `Esc` key press using `Instant::now()`.
    pub fn on_escape(&mut self) -> bool {
        self.on_escape_at(Instant::now())
    }

    pub fn reset(&mut self) {
        self.last_escape = None;
    }
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ZenModeSnapshot {
    pub sidebar_visible: bool,
    pub secondary_sidebar_visible: bool,
    pub panel_visible: bool,
    pub status_bar_visible: bool,
    pub activity_bar_visible: bool,
    pub title_bar_visible: bool,
    #[serde(default)]
    pub centered_layout: bool,
    #[serde(default = "default_true")]
    pub tabs_visible: bool,
    #[serde(default = "default_true")]
    pub line_numbers_visible: bool,
    #[serde(default)]
    pub full_screen: bool,
    #[serde(default)]
    pub silent_notifications: bool,
    #[serde(default)]
    pub activity_bar_location: ActivityBarLocation,
}

/// Draggable sash identifier computed by [`WorkbenchLayout::compute_sashes`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayoutSashKind {
    PrimarySidebar,
    SecondarySidebar,
    Panel,
}

/// Concrete draggable sash rectangle and orientation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LayoutSash {
    pub kind: LayoutSashKind,
    pub rect: Rect,
    pub is_vertical: bool,
}

/// Computed shell geometry for a workbench window honoring sidebar swap, compact activity bar,
/// 4-way panel position, panel maximize, and centered editor layout.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WorkbenchLayoutGeometry {
    pub title_bar: Rect,
    /// Full-width workbench banner directly beneath the title bar (e.g. Restricted Mode banner).
    pub banner: Rect,
    pub activity_bar: Rect,
    /// Full Primary Sidebar bounding box (including embedded Top/Bottom Activity Bar when compact).
    pub primary_sidebar: Rect,
    /// Primary Sidebar inner content area excluding embedded Top/Bottom compact Activity Bar.
    pub primary_sidebar_content: Rect,
    pub secondary_sidebar: Rect,
    pub panel: Rect,
    pub editor_area: Rect,
    pub centered_left_margin: Rect,
    pub centered_editor_area: Rect,
    pub centered_right_margin: Rect,
    pub status_bar: Rect,
}

fn default_secondary_sidebar_width() -> f32 {
    260.0
}

fn default_secondary_sidebar_view() -> String {
    "outline".to_string()
}

fn default_panel_width() -> f32 {
    300.0
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkbenchLayout {
    pub sidebar_visible: bool,
    pub panel_visible: bool,
    pub status_bar_visible: bool,
    pub activity_bar_visible: bool,
    pub sidebar_width: f32,
    pub panel_height: f32,
    pub active_sidebar_view: String,
    pub active_panel_tab: String,
    #[serde(default)]
    pub secondary_sidebar_visible: bool,
    #[serde(default = "default_secondary_sidebar_width")]
    pub secondary_sidebar_width: f32,
    #[serde(default = "default_secondary_sidebar_view")]
    pub active_secondary_sidebar_view: String,
    #[serde(default)]
    pub panel_position: PanelPosition,
    #[serde(default = "default_panel_width")]
    pub panel_width: f32,
    #[serde(default)]
    pub title_bar_visible: bool,
    #[serde(default)]
    pub zoom_level: f32,
    #[serde(default)]
    pub zen_mode: bool,
    #[serde(default)]
    pub zen_snapshot: Option<ZenModeSnapshot>,
    #[serde(default)]
    pub sidebar_location: SideBarLocation,
    #[serde(default)]
    pub activity_bar_location: ActivityBarLocation,
    #[serde(default)]
    pub panel_dock_position: PanelDockPosition,
    #[serde(default)]
    pub panel_maximized: bool,
    #[serde(default)]
    pub centered_layout: CenteredLayoutConfig,
    #[serde(default)]
    pub zen_config: ZenModeConfig,
    #[serde(default)]
    pub full_screen: bool,
    #[serde(default = "default_true")]
    pub tabs_visible: bool,
    #[serde(default = "default_true")]
    pub line_numbers_visible: bool,
    #[serde(default)]
    pub silent_notifications: bool,
    #[serde(default)]
    pub view_placements: ViewPlacementRegistry,
    /// `workbench.experimental.modernUI`: parts are cards separated by gaps. Follows the
    /// setting, so it is never saved with the layout.
    #[serde(skip)]
    pub modern_ui: bool,
    /// `window.density.layout: compact`: the cards meet without gaps.
    #[serde(skip)]
    pub modern_compact: bool,
}

/// Distances the layout uses, which differ between the classic and the Modern UI look.
#[derive(Debug, Clone, Copy, PartialEq)]
struct PartMetrics {
    title_h: f32,
    status_h: f32,
    activity_w: f32,
    /// Space between two neighbouring cards.
    gap: f32,
    /// Space between a card and the window edge or status bar.
    outer: f32,
}

impl Default for WorkbenchLayout {
    fn default() -> Self {
        Self::new()
    }
}

impl WorkbenchLayout {
    pub const TITLE_BAR_HEIGHT: f32 = 32.0;
    pub const BANNER_HEIGHT: f32 = 26.0;
    pub const STATUS_BAR_HEIGHT: f32 = 22.0;
    pub const ACTIVITY_BAR_WIDTH: f32 = 48.0;
    pub const COMPACT_ACTIVITY_BAR_HEIGHT: f32 = 35.0;
    /// Title bar height in the Modern UI (VS Code's `DEFAULT_CUSTOM_TITLEBAR_HEIGHT`).
    pub const MODERN_TITLE_BAR_HEIGHT: f32 = 35.0;
    /// The 22 px status bar plus the padding the Modern UI puts around its items.
    pub const MODERN_STATUS_BAR_HEIGHT: f32 = 28.0;
    /// 36 px items plus an 8 px lane.
    pub const MODERN_ACTIVITY_BAR_WIDTH: f32 = 44.0;
    /// `panels.spacing`: the gap between Modern UI cards.
    pub const MODERN_CARD_GAP: f32 = 4.0;

    fn metrics(&self) -> PartMetrics {
        if self.modern_ui {
            let gap = if self.modern_compact || self.zen_mode {
                0.0
            } else {
                Self::MODERN_CARD_GAP
            };
            PartMetrics {
                title_h: Self::MODERN_TITLE_BAR_HEIGHT,
                status_h: Self::MODERN_STATUS_BAR_HEIGHT,
                activity_w: Self::MODERN_ACTIVITY_BAR_WIDTH,
                gap,
                outer: gap,
            }
        } else {
            PartMetrics {
                title_h: Self::TITLE_BAR_HEIGHT,
                status_h: Self::STATUS_BAR_HEIGHT,
                activity_w: Self::ACTIVITY_BAR_WIDTH,
                gap: 0.0,
                outer: 0.0,
            }
        }
    }

    pub fn new() -> Self {
        Self {
            sidebar_visible: true,
            panel_visible: false,
            status_bar_visible: true,
            activity_bar_visible: true,
            sidebar_width: 280.0,
            panel_height: 220.0,
            active_sidebar_view: "workbench.view.explorer".to_string(),
            active_panel_tab: "terminal".to_string(),
            secondary_sidebar_visible: false,
            secondary_sidebar_width: default_secondary_sidebar_width(),
            active_secondary_sidebar_view: default_secondary_sidebar_view(),
            panel_position: PanelPosition::Bottom,
            panel_width: default_panel_width(),
            title_bar_visible: false,
            zoom_level: 0.0,
            zen_mode: false,
            zen_snapshot: None,
            sidebar_location: SideBarLocation::Left,
            activity_bar_location: ActivityBarLocation::Default,
            panel_dock_position: PanelDockPosition::Bottom,
            panel_maximized: false,
            centered_layout: CenteredLayoutConfig::default(),
            zen_config: ZenModeConfig::default(),
            full_screen: false,
            tabs_visible: true,
            line_numbers_visible: true,
            silent_notifications: false,
            view_placements: ViewPlacementRegistry::new(),
            modern_ui: false,
            modern_compact: false,
        }
    }

    pub fn toggle_sidebar(&mut self) {
        self.sidebar_visible = !self.sidebar_visible;
    }

    pub fn toggle_panel(&mut self) {
        self.panel_visible = !self.panel_visible;
        if !self.panel_visible {
            self.panel_maximized = false;
        }
    }

    pub fn set_sidebar_view(&mut self, view_id: &str) {
        if self.active_sidebar_view == view_id && self.sidebar_visible {
            self.sidebar_visible = false;
        } else {
            self.active_sidebar_view = view_id.to_string();
            self.sidebar_visible = true;
        }
    }

    pub fn set_panel_tab(&mut self, tab_id: &str) {
        self.active_panel_tab = tab_id.to_string();
        self.panel_visible = true;
    }

    pub fn toggle_secondary_sidebar(&mut self) {
        self.secondary_sidebar_visible = !self.secondary_sidebar_visible;
    }

    pub fn set_secondary_sidebar_view(&mut self, view_id: &str) {
        if self.active_secondary_sidebar_view == view_id && self.secondary_sidebar_visible {
            self.secondary_sidebar_visible = false;
        } else {
            self.active_secondary_sidebar_view = view_id.to_string();
            self.secondary_sidebar_visible = true;
        }
    }

    pub fn set_panel_position(&mut self, pos: PanelPosition) {
        self.panel_position = pos;
        self.panel_dock_position = PanelDockPosition::from(pos);
    }

    /// Set full 4-way panel dock position (`Bottom`, `Top`, `Left`, `Right`), keeping the legacy
    /// `panel_position` field synchronized.
    pub fn set_panel_dock_position(&mut self, pos: PanelDockPosition) {
        self.panel_dock_position = pos;
        self.panel_position = pos.to_legacy_panel_position();
    }

    /// Effective 4-way panel dock position. Honors `PanelDockPosition::Top` as well as direct
    /// mutations to `self.panel_position`.
    pub fn effective_panel_position(&self) -> PanelDockPosition {
        if self.panel_dock_position == PanelDockPosition::Top {
            PanelDockPosition::Top
        } else {
            PanelDockPosition::from(self.panel_position)
        }
    }

    /// Toggle maximized panel (`workbench.action.toggleMaximizedPanel`).
    /// Opens the panel automatically if currently hidden.
    pub fn toggle_maximized_panel(&mut self) -> bool {
        if !self.panel_visible {
            self.panel_visible = true;
            self.panel_maximized = true;
        } else {
            self.panel_maximized = !self.panel_maximized;
        }
        self.panel_maximized
    }

    pub fn set_sidebar_location(&mut self, location: SideBarLocation) {
        self.sidebar_location = location;
    }

    pub fn toggle_sidebar_location(&mut self) -> SideBarLocation {
        self.sidebar_location = self.sidebar_location.opposite();
        self.sidebar_location
    }

    pub fn set_activity_bar_location(&mut self, location: ActivityBarLocation) {
        self.activity_bar_location = location;
        self.activity_bar_visible = location != ActivityBarLocation::Hidden;
    }

    /// Whether the Activity Bar is effectively visible on screen.
    ///
    /// Compact (`Top` / `Bottom`) placement is embedded inside the Primary Sidebar header/footer,
    /// so it is only visible when `sidebar_visible` is also `true`.
    pub fn is_activity_bar_effectively_visible(&self) -> bool {
        if !self.activity_bar_visible {
            return false;
        }
        match self.activity_bar_location {
            ActivityBarLocation::Default => true,
            ActivityBarLocation::Top | ActivityBarLocation::Bottom => self.sidebar_visible,
            ActivityBarLocation::Hidden => false,
        }
    }

    /// Move any built-in or extension-contributed view container to `target`, activating it in
    /// the destination region and selecting a fallback view in the source region if needed.
    pub fn move_view_to_location(&mut self, view_id: &str, target: ViewLocation) -> bool {
        let norm = ViewPlacementRegistry::normalize_view_id(view_id).to_string();
        let prev = self.view_placements.location_of(&norm);
        let changed = self.view_placements.move_view(&norm, target);
        match target {
            ViewLocation::PrimarySidebar => {
                self.active_sidebar_view = norm.clone();
                self.sidebar_visible = true;
            }
            ViewLocation::SecondarySidebar => {
                self.active_secondary_sidebar_view = norm.clone();
                self.secondary_sidebar_visible = true;
            }
            ViewLocation::Panel => {
                self.active_panel_tab = norm.clone();
                self.panel_visible = true;
            }
        }
        // If we moved the currently active view out of its old region, switch that region to a
        // remaining view in that region (if any).
        if prev != target {
            let remaining = self.view_placements.views_in(prev);
            match prev {
                ViewLocation::PrimarySidebar
                    if ViewPlacementRegistry::normalize_view_id(&self.active_sidebar_view)
                        == norm =>
                {
                    if let Some(first) = remaining.first() {
                        self.active_sidebar_view = first.view_id.clone();
                    }
                }
                ViewLocation::SecondarySidebar
                    if ViewPlacementRegistry::normalize_view_id(&self.active_secondary_sidebar_view)
                        == norm =>
                {
                    if let Some(first) = remaining.first() {
                        self.active_secondary_sidebar_view = first.view_id.clone();
                    }
                }
                ViewLocation::Panel
                    if ViewPlacementRegistry::normalize_view_id(&self.active_panel_tab) == norm =>
                {
                    if let Some(first) = remaining.first() {
                        self.active_panel_tab = first.view_id.clone();
                    }
                }
                _ => {}
            }
        }
        changed
    }

    pub fn toggle_centered_layout(&mut self) -> bool {
        self.centered_layout.enabled = !self.centered_layout.enabled;
        self.centered_layout.enabled
    }

    pub fn set_centered_layout_max_width(&mut self, max_width: f32) {
        if max_width.is_finite() {
            self.centered_layout.max_width = max_width.clamp(240.0, 4096.0);
        }
    }

    pub fn set_centered_layout_side_margin_ratio(&mut self, ratio: f32) {
        if ratio.is_finite() {
            self.centered_layout.side_margin_ratio = ratio.clamp(0.0, 0.4);
        }
    }

    pub fn toggle_title_bar(&mut self) {
        self.title_bar_visible = !self.title_bar_visible;
    }

    /// Extra scale of the title bar. As in VS Code it does not shrink when zoomed out, so the
    /// window controls keep their size.
    pub fn title_scale(&self) -> f32 {
        (1.0 / self.zoom_factor()).max(1.0)
    }

    pub fn zoom_factor(&self) -> f32 {
        if self.zoom_level == 0.0 {
            1.0
        } else {
            1.2_f32.powf(self.zoom_level.clamp(-5.0, 5.0))
        }
    }

    pub fn zoom_in(&mut self) {
        self.zoom_level = (self.zoom_level + 1.0).clamp(-5.0, 5.0);
    }

    pub fn zoom_out(&mut self) {
        self.zoom_level = (self.zoom_level - 1.0).clamp(-5.0, 5.0);
    }

    pub fn zoom_reset(&mut self) {
        self.zoom_level = 0.0;
    }

    pub fn toggle_zen_mode(&mut self) {
        if !self.zen_mode {
            self.zen_snapshot = Some(ZenModeSnapshot {
                sidebar_visible: self.sidebar_visible,
                secondary_sidebar_visible: self.secondary_sidebar_visible,
                panel_visible: self.panel_visible,
                status_bar_visible: self.status_bar_visible,
                activity_bar_visible: self.activity_bar_visible,
                title_bar_visible: self.title_bar_visible,
                centered_layout: self.centered_layout.enabled,
                tabs_visible: self.tabs_visible,
                line_numbers_visible: self.line_numbers_visible,
                full_screen: self.full_screen,
                silent_notifications: self.silent_notifications,
                activity_bar_location: self.activity_bar_location,
            });
            self.zen_mode = true;
            if self.zen_config.hide_layout {
                self.sidebar_visible = false;
                self.secondary_sidebar_visible = false;
                self.panel_visible = false;
                self.panel_maximized = false;
                self.title_bar_visible = false;
            }
            if self.zen_config.hide_status_bar {
                self.status_bar_visible = false;
            }
            if self.zen_config.hide_activity_bar {
                self.activity_bar_visible = false;
            }
            if self.zen_config.center_layout {
                self.centered_layout.enabled = true;
            }
            if self.zen_config.hide_tabs {
                self.tabs_visible = false;
            }
            if self.zen_config.hide_line_numbers {
                self.line_numbers_visible = false;
            }
            if self.zen_config.full_screen {
                self.full_screen = true;
            }
            if self.zen_config.silent_notifications {
                self.silent_notifications = true;
            }
        } else {
            self.zen_mode = false;
            if let Some(snap) = self.zen_snapshot.take() {
                self.sidebar_visible = snap.sidebar_visible;
                self.secondary_sidebar_visible = snap.secondary_sidebar_visible;
                self.panel_visible = snap.panel_visible;
                self.status_bar_visible = snap.status_bar_visible;
                self.activity_bar_visible = snap.activity_bar_visible;
                self.title_bar_visible = snap.title_bar_visible;
                self.centered_layout.enabled = snap.centered_layout;
                self.tabs_visible = snap.tabs_visible;
                self.line_numbers_visible = snap.line_numbers_visible;
                self.full_screen = snap.full_screen;
                self.silent_notifications = snap.silent_notifications;
                self.activity_bar_location = snap.activity_bar_location;
            }
        }
    }

    /// Compute full shell regions for `bounds`, honoring `sidebar_location`,
    /// `activity_bar_location`, `effective_panel_position()`, `panel_maximized`, and
    /// `centered_layout`.
    pub fn compute_regions(&self, bounds: Rect) -> WorkbenchLayoutGeometry {
        self.compute_regions_with_banner(bounds, 0.0)
    }

    /// Compute full shell regions for `bounds` with an optional full-width banner strip of
    /// `banner_height` placed directly beneath the title bar and above the activity bar,
    /// sidebars, editor area, and panel.
    pub fn compute_regions_with_banner(
        &self,
        bounds: Rect,
        banner_height: f32,
    ) -> WorkbenchLayoutGeometry {
        let sanitize = |r: Rect| {
            if r.is_finite_positive() {
                r
            } else {
                Rect::zero()
            }
        };

        if !bounds.is_finite_positive() {
            return WorkbenchLayoutGeometry {
                title_bar: Rect::zero(),
                banner: Rect::zero(),
                activity_bar: Rect::zero(),
                primary_sidebar: Rect::zero(),
                primary_sidebar_content: Rect::zero(),
                secondary_sidebar: Rect::zero(),
                panel: Rect::zero(),
                editor_area: Rect::zero(),
                centered_left_margin: Rect::zero(),
                centered_editor_area: Rect::zero(),
                centered_right_margin: Rect::zero(),
                status_bar: Rect::zero(),
            };
        }

        let m = self.metrics();
        let title_h = if self.title_bar_visible {
            (m.title_h * self.title_scale()).min(bounds.height())
        } else {
            0.0
        };
        let status_h = if self.status_bar_visible {
            m.status_h.min((bounds.height() - title_h).max(0.0))
        } else {
            0.0
        };
        let remaining_h = (bounds.height() - title_h - status_h).max(0.0);
        let banner_h = if banner_height.is_finite() && banner_height > 0.0 && remaining_h > 80.0 {
            banner_height.min(remaining_h)
        } else {
            0.0
        };

        let title_bar = sanitize(Rect::from_xywh(
            bounds.min_x(),
            bounds.min_y(),
            bounds.width(),
            title_h,
        ));
        let banner = sanitize(Rect::from_xywh(
            bounds.min_x(),
            bounds.min_y() + title_h,
            bounds.width(),
            banner_h,
        ));
        let status_bar = sanitize(Rect::from_xywh(
            bounds.min_x(),
            bounds.max_y() - status_h,
            bounds.width(),
            status_h,
        ));

        // The cards touch the title bar or banner above them and keep `outer` below; with neither
        // on top they keep it from the window edge as well.
        let top_gap = if title_h + banner_h > 0.0 { 0.0 } else { m.outer };
        let top_y = bounds.min_y() + title_h + banner_h + top_gap;
        let main_h =
            (bounds.height() - title_h - banner_h - status_h - top_gap - m.outer).max(0.0);
        let left_edge = bounds.min_x() + m.outer;
        let right_edge = bounds.max_x() - m.outer;
        let full_w = (right_edge - left_edge).max(0.0);

        let show_vertical_activity_bar = self.activity_bar_visible
            && self.activity_bar_location == ActivityBarLocation::Default;
        let vertical_act_w = if show_vertical_activity_bar {
            m.activity_w.min(full_w)
        } else {
            0.0
        };

        let max_primary_w = (full_w - vertical_act_w - 160.0).max(0.0);
        let primary_w = if self.sidebar_visible {
            self.sidebar_width.clamp(0.0, max_primary_w)
        } else {
            0.0
        };

        let max_secondary_w = (full_w - vertical_act_w - primary_w - 160.0).max(0.0);
        let secondary_w = if self.secondary_sidebar_visible {
            self.secondary_sidebar_width.clamp(0.0, max_secondary_w)
        } else {
            0.0
        };

        // The activity bar and the primary side bar meet without a gap and read as one card.
        let primary_side_w = vertical_act_w + primary_w;
        let primary_side_gap = if primary_side_w > 0.0 { m.gap } else { 0.0 };
        let secondary_gap = if secondary_w > 0.0 { m.gap } else { 0.0 };
        let center_w =
            (full_w - primary_side_w - primary_side_gap - secondary_w - secondary_gap).max(0.0);
        let column = |x: f32, w: f32| sanitize(Rect::from_xywh(x, top_y, w, main_h));
        let (vertical_act_rect, primary_sidebar, secondary_sidebar, center_x) =
            match self.sidebar_location {
                SideBarLocation::Left => (
                    column(left_edge, vertical_act_w),
                    column(left_edge + vertical_act_w, primary_w),
                    column(right_edge - secondary_w, secondary_w),
                    left_edge + primary_side_w + primary_side_gap,
                ),
                SideBarLocation::Right => (
                    column(right_edge - vertical_act_w, vertical_act_w),
                    column(right_edge - primary_side_w, primary_w),
                    column(left_edge, secondary_w),
                    left_edge + secondary_w + secondary_gap,
                ),
            };

        // Compact Top/Bottom Activity Bar lives inside the Primary Sidebar header or footer.
        let (activity_bar, primary_sidebar_content) = match self.activity_bar_location {
            ActivityBarLocation::Default => (vertical_act_rect, primary_sidebar),
            ActivityBarLocation::Hidden => (Rect::zero(), primary_sidebar),
            ActivityBarLocation::Top => {
                if self.activity_bar_visible && primary_sidebar.is_finite_positive() {
                    let strip_h = Self::COMPACT_ACTIVITY_BAR_HEIGHT.min(primary_sidebar.height());
                    let bar = sanitize(Rect::from_xywh(
                        primary_sidebar.min_x(),
                        primary_sidebar.min_y(),
                        primary_sidebar.width(),
                        strip_h,
                    ));
                    let content = sanitize(Rect::from_xywh(
                        primary_sidebar.min_x(),
                        primary_sidebar.min_y() + strip_h,
                        primary_sidebar.width(),
                        (primary_sidebar.height() - strip_h).max(0.0),
                    ));
                    (bar, content)
                } else {
                    (Rect::zero(), primary_sidebar)
                }
            }
            ActivityBarLocation::Bottom => {
                if self.activity_bar_visible && primary_sidebar.is_finite_positive() {
                    let strip_h = Self::COMPACT_ACTIVITY_BAR_HEIGHT.min(primary_sidebar.height());
                    let content_h = (primary_sidebar.height() - strip_h).max(0.0);
                    let content = sanitize(Rect::from_xywh(
                        primary_sidebar.min_x(),
                        primary_sidebar.min_y(),
                        primary_sidebar.width(),
                        content_h,
                    ));
                    let bar = sanitize(Rect::from_xywh(
                        primary_sidebar.min_x(),
                        primary_sidebar.min_y() + content_h,
                        primary_sidebar.width(),
                        strip_h,
                    ));
                    (bar, content)
                } else {
                    (Rect::zero(), primary_sidebar)
                }
            }
        };

        let (panel, editor_area) = if !self.panel_visible {
            (
                Rect::zero(),
                sanitize(Rect::from_xywh(center_x, top_y, center_w, main_h)),
            )
        } else if self.panel_maximized {
            (
                sanitize(Rect::from_xywh(center_x, top_y, center_w, main_h)),
                Rect::zero(),
            )
        } else {
            let panel_h = self.panel_height.clamp(0.0, (main_h - 100.0).max(0.0));
            let panel_w = self.panel_width.clamp(0.0, (center_w - 160.0).max(0.0));
            let editor_h = (main_h - panel_h - m.gap).max(0.0);
            let editor_w = (center_w - panel_w - m.gap).max(0.0);
            let part = |x: f32, y: f32, w: f32, h: f32| sanitize(Rect::from_xywh(x, y, w, h));
            match self.effective_panel_position() {
                PanelDockPosition::Bottom => (
                    part(center_x, top_y + main_h - panel_h, center_w, panel_h),
                    part(center_x, top_y, center_w, editor_h),
                ),
                PanelDockPosition::Top => (
                    part(center_x, top_y, center_w, panel_h),
                    part(center_x, top_y + panel_h + m.gap, center_w, editor_h),
                ),
                PanelDockPosition::Left => (
                    part(center_x, top_y, panel_w, main_h),
                    part(center_x + panel_w + m.gap, top_y, editor_w, main_h),
                ),
                PanelDockPosition::Right => (
                    part(center_x + editor_w + m.gap, top_y, panel_w, main_h),
                    part(center_x, top_y, editor_w, main_h),
                ),
            }
        };

        let (centered_left_margin, centered_editor_area, centered_right_margin) =
            self.centered_layout.apply(editor_area);

        WorkbenchLayoutGeometry {
            title_bar,
            banner,
            activity_bar,
            primary_sidebar,
            primary_sidebar_content,
            secondary_sidebar,
            panel,
            editor_area,
            centered_left_margin: sanitize(centered_left_margin),
            centered_editor_area: sanitize(centered_editor_area),
            centered_right_margin: sanitize(centered_right_margin),
            status_bar,
        }
    }

    /// Compute draggable sash hit rects honoring `sidebar_location` and 4-way `panel_dock_position`.
    pub fn compute_sashes(&self, bounds: Rect) -> Vec<LayoutSash> {
        self.compute_sashes_with_banner(bounds, 0.0)
    }

    /// Compute draggable sash hit rects accounting for an optional full-width banner below the title bar.
    pub fn compute_sashes_with_banner(
        &self,
        bounds: Rect,
        banner_height: f32,
    ) -> Vec<LayoutSash> {
        let g = self.compute_regions_with_banner(bounds, banner_height);
        // Sashes are 4 px wide and centred on the border, or in the gap between two cards.
        let half_gap = self.metrics().gap * 0.5;
        let mut sashes = Vec::new();
        if self.sidebar_visible && g.primary_sidebar.is_finite_positive() {
            let x = match self.sidebar_location {
                SideBarLocation::Left => g.primary_sidebar.max_x() + half_gap - 2.0,
                SideBarLocation::Right => g.primary_sidebar.min_x() - half_gap - 2.0,
            };
            sashes.push(LayoutSash {
                kind: LayoutSashKind::PrimarySidebar,
                rect: Rect::from_xywh(x, g.primary_sidebar.min_y(), 4.0, g.primary_sidebar.height()),
                is_vertical: true,
            });
        }
        if self.secondary_sidebar_visible && g.secondary_sidebar.is_finite_positive() {
            let x = match self.sidebar_location {
                SideBarLocation::Left => g.secondary_sidebar.min_x() - half_gap - 2.0,
                SideBarLocation::Right => g.secondary_sidebar.max_x() + half_gap - 2.0,
            };
            sashes.push(LayoutSash {
                kind: LayoutSashKind::SecondarySidebar,
                rect: Rect::from_xywh(
                    x,
                    g.secondary_sidebar.min_y(),
                    4.0,
                    g.secondary_sidebar.height(),
                ),
                is_vertical: true,
            });
        }
        if self.panel_visible && !self.panel_maximized && g.panel.is_finite_positive() {
            let (rect, is_vertical) = match self.effective_panel_position() {
                PanelDockPosition::Bottom => (
                    Rect::from_xywh(g.panel.min_x(), g.panel.min_y() - half_gap - 2.0, g.panel.width(), 4.0),
                    false,
                ),
                PanelDockPosition::Top => (
                    Rect::from_xywh(g.panel.min_x(), g.panel.max_y() + half_gap - 2.0, g.panel.width(), 4.0),
                    false,
                ),
                PanelDockPosition::Left => (
                    Rect::from_xywh(g.panel.max_x() + half_gap - 2.0, g.panel.min_y(), 4.0, g.panel.height()),
                    true,
                ),
                PanelDockPosition::Right => (
                    Rect::from_xywh(g.panel.min_x() - half_gap - 2.0, g.panel.min_y(), 4.0, g.panel.height()),
                    true,
                ),
            };
            sashes.push(LayoutSash {
                kind: LayoutSashKind::Panel,
                rect,
                is_vertical,
            });
        }
        sashes
    }

    /// Hit-test `pos` against computed sashes.
    pub fn hit_test_sash(&self, pos: Point, bounds: Rect) -> Option<LayoutSashKind> {
        if !pos.x.is_finite() || !pos.y.is_finite() {
            return None;
        }
        self.compute_sashes(bounds)
            .into_iter()
            .find(|s| s.rect.contains(pos))
            .map(|s| s.kind)
    }

    /// Apply a sash drag at pointer `pos` within `bounds`, honoring `sidebar_location` and
    /// 4-way `panel_dock_position`.
    pub fn apply_sash_drag(&mut self, sash: LayoutSashKind, pos: Point, bounds: Rect) {
        self.apply_sash_drag_with_banner(sash, pos, bounds, 0.0);
    }

    /// Apply a sash drag accounting for an optional full-width banner below the title bar.
    pub fn apply_sash_drag_with_banner(
        &mut self,
        sash: LayoutSashKind,
        pos: Point,
        bounds: Rect,
        banner_height: f32,
    ) {
        if !pos.x.is_finite() || !pos.y.is_finite() || !bounds.is_finite_positive() {
            return;
        }
        let g = self.compute_regions_with_banner(bounds, banner_height);
        let m = self.metrics();
        let half_gap = m.gap * 0.5;
        let vert_act_w = if self.activity_bar_visible
            && self.activity_bar_location == ActivityBarLocation::Default
        {
            g.activity_bar.width()
        } else {
            0.0
        };
        let left_edge = bounds.min_x() + m.outer;
        let right_edge = bounds.max_x() - m.outer;
        let full_w = (right_edge - left_edge).max(0.0);
        match sash {
            LayoutSashKind::PrimarySidebar => {
                let sec_w = g.secondary_sidebar.width();
                let max_w = (full_w - vert_act_w - sec_w - 160.0).max(120.0);
                let raw_w = match self.sidebar_location {
                    SideBarLocation::Left => pos.x - half_gap - (left_edge + vert_act_w),
                    SideBarLocation::Right => (right_edge - vert_act_w) - pos.x - half_gap,
                };
                self.sidebar_width = raw_w.clamp(120.0, max_w);
            }
            LayoutSashKind::SecondarySidebar => {
                let pri_w = g.primary_sidebar.width();
                let max_w = (full_w - vert_act_w - pri_w - 160.0).max(120.0);
                let raw_w = match self.sidebar_location {
                    SideBarLocation::Left => right_edge - pos.x - half_gap,
                    SideBarLocation::Right => pos.x - half_gap - left_edge,
                };
                self.secondary_sidebar_width = raw_w.clamp(120.0, max_w);
            }
            LayoutSashKind::Panel => {
                // Panel and editor together cover the centre column.
                let center = match (
                    g.panel.is_finite_positive(),
                    g.editor_area.is_finite_positive(),
                ) {
                    (true, true) => {
                        let x0 = g.panel.min_x().min(g.editor_area.min_x());
                        let y0 = g.panel.min_y().min(g.editor_area.min_y());
                        let x1 = g.panel.max_x().max(g.editor_area.max_x());
                        let y1 = g.panel.max_y().max(g.editor_area.max_y());
                        Rect::from_xywh(x0, y0, x1 - x0, y1 - y0)
                    }
                    (true, false) => g.panel,
                    _ => g.editor_area,
                };
                let max_h = (center.height() - 80.0).max(80.0);
                let max_w = (center.width() - 160.0).max(120.0);
                match self.effective_panel_position() {
                    PanelDockPosition::Bottom => {
                        let raw_h = center.max_y() - pos.y - half_gap;
                        self.panel_height = raw_h.clamp(80.0, max_h);
                    }
                    PanelDockPosition::Top => {
                        let raw_h = pos.y - half_gap - center.min_y();
                        self.panel_height = raw_h.clamp(80.0, max_h);
                    }
                    PanelDockPosition::Left => {
                        let raw_w = pos.x - half_gap - center.min_x();
                        self.panel_width = raw_w.clamp(120.0, max_w);
                    }
                    PanelDockPosition::Right => {
                        let raw_w = center.max_x() - pos.x - half_gap;
                        self.panel_width = raw_w.clamp(120.0, max_w);
                    }
                }
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct LayoutHandle(Arc<RwLock<(u64, Arc<WorkbenchLayout>)>>);

impl Default for LayoutHandle {
    fn default() -> Self {
        Self(Arc::new(RwLock::new((0, Arc::new(WorkbenchLayout::new())))))
    }
}

impl LayoutHandle {
    pub fn update<R>(&self, f: impl FnOnce(&mut WorkbenchLayout) -> R) -> R {
        let mut guard = self.0.write();
        let mut next = (*guard.1).clone();
        let res = f(&mut next);
        guard.0 = guard.0.wrapping_add(1);
        guard.1 = Arc::new(next);
        res
    }

    pub fn snapshot(&self) -> WorkbenchLayout {
        (*self.0.read().1).clone()
    }
}

/// Shared layout container supporting direct field access (`Deref<Target = WorkbenchLayout>`)
/// while allowing external command handlers to mutate layout immediately via [`LayoutHandle`].
#[derive(Debug)]
pub struct SharedWorkbenchLayout {
    shared: Arc<RwLock<(u64, Arc<WorkbenchLayout>)>>,
    local: WorkbenchLayout,
    synced_rev: u64,
    pin_pool: Mutex<Vec<Arc<WorkbenchLayout>>>,
}

impl Default for SharedWorkbenchLayout {
    fn default() -> Self {
        Self::new()
    }
}

impl Clone for SharedWorkbenchLayout {
    fn clone(&self) -> Self {
        Self::from_layout((**self).clone())
    }
}

impl PartialEq for SharedWorkbenchLayout {
    fn eq(&self, other: &Self) -> bool {
        (**self) == (**other)
    }
}

impl From<WorkbenchLayout> for SharedWorkbenchLayout {
    fn from(layout: WorkbenchLayout) -> Self {
        Self::from_layout(layout)
    }
}

impl SharedWorkbenchLayout {
    pub fn new() -> Self {
        Self::from_layout(WorkbenchLayout::new())
    }

    pub fn from_layout(layout: WorkbenchLayout) -> Self {
        let arc = Arc::new(layout.clone());
        Self {
            shared: Arc::new(RwLock::new((0, arc))),
            local: layout,
            synced_rev: 0,
            pin_pool: Mutex::new(Vec::new()),
        }
    }

    pub fn handle(&self) -> LayoutHandle {
        LayoutHandle(Arc::clone(&self.shared))
    }

    pub fn mutate<R>(&mut self, f: impl FnOnce(&mut WorkbenchLayout) -> R) -> R {
        self.pin_pool.get_mut().clear();
        let mut guard = self.shared.write();
        if guard.0 != self.synced_rev {
            self.local = (*guard.1).clone();
        }
        let res = f(&mut self.local);
        guard.0 = guard.0.wrapping_add(1);
        guard.1 = Arc::new(self.local.clone());
        self.synced_rev = guard.0;
        res
    }

    pub fn toggle_sidebar(&mut self) {
        self.mutate(|l| l.toggle_sidebar());
    }

    pub fn toggle_panel(&mut self) {
        self.mutate(|l| l.toggle_panel());
    }

    pub fn set_sidebar_view(&mut self, view_id: &str) {
        self.mutate(|l| l.set_sidebar_view(view_id));
    }

    pub fn set_panel_tab(&mut self, tab_id: &str) {
        self.mutate(|l| l.set_panel_tab(tab_id));
    }

    pub fn toggle_secondary_sidebar(&mut self) {
        self.mutate(|l| l.toggle_secondary_sidebar());
    }

    pub fn set_secondary_sidebar_view(&mut self, view_id: &str) {
        self.mutate(|l| l.set_secondary_sidebar_view(view_id));
    }

    pub fn set_panel_position(&mut self, pos: PanelPosition) {
        self.mutate(|l| l.set_panel_position(pos));
    }

    pub fn set_panel_dock_position(&mut self, pos: PanelDockPosition) {
        self.mutate(|l| l.set_panel_dock_position(pos));
    }

    pub fn toggle_maximized_panel(&mut self) -> bool {
        self.mutate(|l| l.toggle_maximized_panel())
    }

    pub fn set_sidebar_location(&mut self, location: SideBarLocation) {
        self.mutate(|l| l.set_sidebar_location(location));
    }

    pub fn set_activity_bar_location(&mut self, location: ActivityBarLocation) {
        self.mutate(|l| l.set_activity_bar_location(location));
    }

    pub fn move_view_to_location(&mut self, view_id: &str, target: ViewLocation) -> bool {
        self.mutate(|l| l.move_view_to_location(view_id, target))
    }

    pub fn toggle_centered_layout(&mut self) -> bool {
        self.mutate(|l| l.toggle_centered_layout())
    }

    pub fn toggle_title_bar(&mut self) {
        self.mutate(|l| l.toggle_title_bar());
    }

    pub fn zoom_in(&mut self) {
        self.mutate(|l| l.zoom_in());
    }

    pub fn zoom_out(&mut self) {
        self.mutate(|l| l.zoom_out());
    }

    pub fn zoom_reset(&mut self) {
        self.mutate(|l| l.zoom_reset());
    }

    pub fn toggle_zen_mode(&mut self) {
        self.mutate(|l| l.toggle_zen_mode());
    }
}

impl Deref for SharedWorkbenchLayout {
    type Target = WorkbenchLayout;

    fn deref(&self) -> &Self::Target {
        let guard = self.shared.read();
        if guard.0 == self.synced_rev {
            return &self.local;
        }
        let snap = Arc::clone(&guard.1);
        drop(guard);
        let ptr = Arc::as_ptr(&snap);
        let mut pool = self.pin_pool.lock();
        if !pool.last().is_some_and(|last| Arc::ptr_eq(last, &snap)) {
            pool.push(snap);
        }
        // SAFETY: `snap` remains stored in `self.pin_pool` (and `Arc<WorkbenchLayout>` is
        // heap-allocated and never mutated in place) until `&mut self` is taken, at which
        // point no `&'a Self::Target` references borrowed from `&'a self` can exist.
        unsafe { &*ptr }
    }
}

impl DerefMut for SharedWorkbenchLayout {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.pin_pool.get_mut().clear();
        let guard = self.shared.read();
        if guard.0 != self.synced_rev {
            self.local = (*guard.1).clone();
            self.synced_rev = guard.0;
        }
        &mut self.local
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_workbench_layout_toggles() {
        let mut layout = WorkbenchLayout::new();
        assert!(layout.sidebar_visible);

        layout.toggle_sidebar();
        assert!(!layout.sidebar_visible);

        // Clicking active view icon toggles sidebar visibility
        layout.set_sidebar_view("workbench.view.explorer");
        assert!(layout.sidebar_visible);
        layout.set_sidebar_view("workbench.view.explorer");
        assert!(!layout.sidebar_visible);
    }

    #[test]
    fn test_shared_workbench_layout_immediate_handle_visibility() {
        let mut shared = SharedWorkbenchLayout::new();
        let handle = shared.handle();
        assert!(shared.sidebar_visible);
        assert!(!shared.panel_visible);

        handle.update(|l| {
            l.toggle_sidebar();
            l.toggle_panel();
        });

        // Visible immediately via Deref without any explicit sync method
        assert!(!shared.sidebar_visible);
        assert!(shared.panel_visible);

        handle.update(|l| {
            l.set_sidebar_view("workbench.view.testing");
        });
        assert!(shared.sidebar_visible);
        assert_eq!(shared.active_sidebar_view, "workbench.view.testing");

        // Local mutations via mutate() are also visible to handle
        shared.mutate(|l| l.sidebar_visible = true);
        assert!(handle.snapshot().sidebar_visible);
    }

    #[test]
    fn test_layout_secondary_sidebar_panel_pos_zoom_and_zen_mode() {
        let mut layout = WorkbenchLayout::new();
        assert!(!layout.secondary_sidebar_visible);
        assert_eq!(layout.panel_position, PanelPosition::Bottom);
        assert!(!layout.title_bar_visible);
        assert_eq!(layout.zoom_factor(), 1.0);

        layout.toggle_secondary_sidebar();
        assert!(layout.secondary_sidebar_visible);
        layout.set_panel_position(PanelPosition::Right);
        assert_eq!(layout.panel_position, PanelPosition::Right);
        layout.toggle_title_bar();
        assert!(layout.title_bar_visible);

        layout.zoom_in();
        assert!((layout.zoom_factor() - 1.2).abs() < 0.001);
        for _ in 0..10 {
            layout.zoom_in();
        }
        assert_eq!(layout.zoom_level, 5.0);
        layout.zoom_reset();
        assert_eq!(layout.zoom_factor(), 1.0);
        for _ in 0..10 {
            layout.zoom_out();
        }
        assert_eq!(layout.zoom_level, -5.0);
        layout.zoom_reset();

        layout.panel_visible = true;
        layout.toggle_zen_mode();
        assert!(layout.zen_mode);
        assert!(!layout.sidebar_visible);
        assert!(!layout.secondary_sidebar_visible);
        assert!(!layout.panel_visible);
        assert!(!layout.status_bar_visible);
        assert!(!layout.activity_bar_visible);
        assert!(!layout.title_bar_visible);

        layout.toggle_zen_mode();
        assert!(!layout.zen_mode);
        assert!(layout.sidebar_visible);
        assert!(layout.secondary_sidebar_visible);
        assert!(layout.panel_visible);
        assert!(layout.status_bar_visible);
        assert!(layout.activity_bar_visible);
        assert!(layout.title_bar_visible);
    }

    #[test]
    fn modern_ui_lays_the_parts_out_as_cards_with_gaps() {
        let mut layout = WorkbenchLayout::new();
        layout.modern_ui = true;
        layout.title_bar_visible = true;
        layout.panel_visible = true;
        layout.secondary_sidebar_visible = true;
        let bounds = Rect::from_xywh(0.0, 0.0, 1400.0, 900.0);
        let gap = WorkbenchLayout::MODERN_CARD_GAP;

        let geo = layout.compute_regions(bounds);
        assert_eq!(geo.title_bar.height(), WorkbenchLayout::MODERN_TITLE_BAR_HEIGHT);
        assert_eq!(geo.status_bar.height(), WorkbenchLayout::MODERN_STATUS_BAR_HEIGHT);
        assert_eq!(geo.activity_bar.width(), WorkbenchLayout::MODERN_ACTIVITY_BAR_WIDTH);
        assert_eq!(geo.editor_area.min_x() - geo.primary_sidebar.max_x(), gap);
        assert_eq!(geo.secondary_sidebar.min_x() - geo.editor_area.max_x(), gap);
        assert_eq!(geo.panel.min_y() - geo.editor_area.max_y(), gap);
        assert_eq!(bounds.max_x() - geo.secondary_sidebar.max_x(), gap);

        // `window.density.layout: compact` drops the gaps.
        layout.modern_compact = true;
        let compact = layout.compute_regions(bounds);
        assert_eq!(compact.editor_area.min_x(), compact.primary_sidebar.max_x());
        assert_eq!(compact.secondary_sidebar.max_x(), bounds.max_x());

        // Zen Mode leaves only the editor, which then fills the window.
        layout.modern_compact = false;
        layout.zen_config.center_layout = false;
        layout.toggle_zen_mode();
        assert_eq!(layout.compute_regions(bounds).editor_area, bounds);
    }

    #[test]
    fn modern_ui_sashes_sit_in_the_gaps_and_resize_by_the_drag_distance() {
        for location in [SideBarLocation::Left, SideBarLocation::Right] {
            let mut layout = WorkbenchLayout::new();
            layout.modern_ui = true;
            layout.panel_visible = true;
            layout.set_sidebar_location(location);
            let bounds = Rect::from_xywh(0.0, 0.0, 1400.0, 900.0);
            let geo = layout.compute_regions(bounds);
            let (edge, grow) = match location {
                SideBarLocation::Left => (
                    (geo.primary_sidebar.max_x() + geo.editor_area.min_x()) * 0.5,
                    40.0,
                ),
                SideBarLocation::Right => (
                    (geo.primary_sidebar.min_x() + geo.editor_area.max_x()) * 0.5,
                    -40.0,
                ),
            };
            let start = Point::new(edge, 200.0);
            assert_eq!(
                layout.hit_test_sash(start, bounds),
                Some(LayoutSashKind::PrimarySidebar)
            );
            let width = layout.sidebar_width;
            layout.apply_sash_drag(LayoutSashKind::PrimarySidebar, start, bounds);
            assert!((layout.sidebar_width - width).abs() <= 0.5, "no jump on press");
            layout.apply_sash_drag(
                LayoutSashKind::PrimarySidebar,
                Point::new(edge + grow, 200.0),
                bounds,
            );
            assert!((layout.sidebar_width - width - 40.0).abs() <= 0.5);
        }
    }

    #[test]
    fn test_sidebar_location_swap_geometry_and_sash_drag() {
        let mut layout = WorkbenchLayout::new();
        layout.sidebar_visible = true;
        layout.secondary_sidebar_visible = true;
        layout.sidebar_width = 240.0;
        layout.secondary_sidebar_width = 200.0;
        let bounds = Rect::from_xywh(0.0, 0.0, 1400.0, 800.0);

        // Default Left: ActivityBar + PrimarySidebar on left, SecondarySidebar on right
        let left_geo = layout.compute_regions(bounds);
        assert_eq!(left_geo.activity_bar.min_x(), 0.0);
        assert_eq!(left_geo.primary_sidebar.min_x(), 48.0);
        assert_eq!(left_geo.secondary_sidebar.max_x(), 1400.0);
        assert!(left_geo.primary_sidebar.max_x() <= left_geo.editor_area.min_x());
        assert!(left_geo.editor_area.max_x() <= left_geo.secondary_sidebar.min_x());

        // Swap to Right: SecondarySidebar on left, PrimarySidebar + ActivityBar on right
        layout.set_sidebar_location(SideBarLocation::Right);
        let right_geo = layout.compute_regions(bounds);
        assert_eq!(right_geo.secondary_sidebar.min_x(), 0.0);
        assert_eq!(right_geo.secondary_sidebar.width(), 200.0);
        assert_eq!(right_geo.activity_bar.max_x(), 1400.0);
        assert_eq!(right_geo.primary_sidebar.max_x(), 1400.0 - 48.0);
        assert!(right_geo.secondary_sidebar.max_x() <= right_geo.editor_area.min_x());
        assert!(right_geo.editor_area.max_x() <= right_geo.primary_sidebar.min_x());

        // Hit-test & drag PrimarySidebar sash on right side (dragging left widens PrimarySidebar)
        let primary_sash_pt = Point::new(right_geo.primary_sidebar.min_x(), 200.0);
        assert_eq!(
            layout.hit_test_sash(primary_sash_pt, bounds),
            Some(LayoutSashKind::PrimarySidebar)
        );
        layout.apply_sash_drag(
            LayoutSashKind::PrimarySidebar,
            Point::new(1400.0 - 48.0 - 320.0, 200.0),
            bounds,
        );
        assert!((layout.sidebar_width - 320.0).abs() < 0.5);

        // Hit-test & drag SecondarySidebar sash on left side (dragging right widens SecondarySidebar)
        let sec_sash_pt = Point::new(right_geo.secondary_sidebar.max_x(), 200.0);
        assert_eq!(
            layout.hit_test_sash(sec_sash_pt, bounds),
            Some(LayoutSashKind::SecondarySidebar)
        );
        layout.apply_sash_drag(
            LayoutSashKind::SecondarySidebar,
            Point::new(280.0, 200.0),
            bounds,
        );
        assert!((layout.secondary_sidebar_width - 280.0).abs() < 0.5);
    }

    #[test]
    fn test_activity_bar_locations_top_bottom_hidden() {
        let mut layout = WorkbenchLayout::new();
        layout.sidebar_visible = true;
        let bounds = Rect::from_xywh(0.0, 0.0, 1200.0, 800.0);

        layout.set_activity_bar_location(ActivityBarLocation::Top);
        let top_geo = layout.compute_regions(bounds);
        assert_eq!(top_geo.primary_sidebar.min_x(), 0.0);
        assert_eq!(top_geo.activity_bar.min_y(), top_geo.primary_sidebar.min_y());
        assert_eq!(
            top_geo.activity_bar.height(),
            WorkbenchLayout::COMPACT_ACTIVITY_BAR_HEIGHT
        );
        assert_eq!(
            top_geo.primary_sidebar_content.min_y(),
            top_geo.activity_bar.max_y()
        );

        layout.set_activity_bar_location(ActivityBarLocation::Bottom);
        let bot_geo = layout.compute_regions(bounds);
        assert_eq!(bot_geo.activity_bar.max_y(), bot_geo.primary_sidebar.max_y());
        assert_eq!(
            bot_geo.primary_sidebar_content.max_y(),
            bot_geo.activity_bar.min_y()
        );

        layout.set_activity_bar_location(ActivityBarLocation::Hidden);
        let hid_geo = layout.compute_regions(bounds);
        assert!(!hid_geo.activity_bar.is_finite_positive());
        assert_eq!(hid_geo.primary_sidebar_content, hid_geo.primary_sidebar);
    }

    #[test]
    fn test_panel_top_position_and_maximize_panel() {
        let mut layout = WorkbenchLayout::new();
        layout.panel_visible = true;
        layout.panel_height = 200.0;
        let bounds = Rect::from_xywh(0.0, 0.0, 1200.0, 800.0);

        layout.set_panel_dock_position(PanelDockPosition::Top);
        assert_eq!(layout.effective_panel_position(), PanelDockPosition::Top);
        let geo = layout.compute_regions(bounds);
        assert_eq!(geo.panel.min_y(), 0.0);
        assert_eq!(geo.panel.height(), 200.0);
        assert_eq!(geo.editor_area.min_y(), 200.0);

        // Dragging Top panel bottom sash downward increases panel height
        let sash_pt = Point::new(geo.panel.min_x() + 50.0, geo.panel.max_y());
        assert_eq!(layout.hit_test_sash(sash_pt, bounds), Some(LayoutSashKind::Panel));
        layout.apply_sash_drag(LayoutSashKind::Panel, Point::new(500.0, 310.0), bounds);
        assert!((layout.panel_height - 310.0).abs() < 0.5);

        // Maximize panel occupies entire center region
        assert!(layout.toggle_maximized_panel());
        let max_geo = layout.compute_regions(bounds);
        assert_eq!(max_geo.panel.height(), 800.0 - WorkbenchLayout::STATUS_BAR_HEIGHT);
        assert!(!max_geo.editor_area.is_finite_positive());

        // Restoring panel restores editor area
        assert!(!layout.toggle_maximized_panel());
        let restored = layout.compute_regions(bounds);
        assert!(restored.editor_area.is_finite_positive());
    }

    #[test]
    fn test_flexible_view_placement_across_regions() {
        let mut layout = WorkbenchLayout::new();
        assert_eq!(
            layout.view_placements.location_of("workbench.view.explorer"),
            ViewLocation::PrimarySidebar
        );
        assert_eq!(
            layout.view_placements.location_of("outline"),
            ViewLocation::SecondarySidebar
        );
        assert_eq!(
            layout.view_placements.location_of("terminal"),
            ViewLocation::Panel
        );

        // Move Explorer to Secondary Sidebar, Terminal to Primary Sidebar, custom extension view to Panel
        assert!(layout.move_view_to_location("explorer", ViewLocation::SecondarySidebar));
        assert_eq!(
            layout.view_placements.location_of("explorer"),
            ViewLocation::SecondarySidebar
        );
        assert_eq!(layout.active_secondary_sidebar_view, "explorer");
        assert!(layout.secondary_sidebar_visible);

        assert!(layout.move_view_to_location("terminal", ViewLocation::PrimarySidebar));
        assert_eq!(
            layout.view_placements.location_of("terminal"),
            ViewLocation::PrimarySidebar
        );
        assert_eq!(layout.active_sidebar_view, "terminal");

        layout
            .view_placements
            .register_view("ext.docker", "Docker", ViewLocation::PrimarySidebar);
        assert!(layout.move_view_to_location("ext.docker", ViewLocation::Panel));
        assert_eq!(
            layout.view_placements.location_of("ext.docker"),
            ViewLocation::Panel
        );
        assert_eq!(layout.active_panel_tab, "ext.docker");

        layout.view_placements.reset_all();
        assert_eq!(
            layout.view_placements.location_of("explorer"),
            ViewLocation::PrimarySidebar
        );
        assert_eq!(
            layout.view_placements.location_of("terminal"),
            ViewLocation::Panel
        );
    }

    #[test]
    fn test_centered_layout_and_zen_mode_config_and_double_esc() {
        let mut layout = WorkbenchLayout::new();
        layout.sidebar_visible = false;
        layout.activity_bar_visible = false;
        layout.status_bar_visible = false;
        let bounds = Rect::from_xywh(0.0, 0.0, 1600.0, 900.0);

        layout.set_centered_layout_max_width(800.0);
        layout.toggle_centered_layout();
        let geo = layout.compute_regions(bounds);
        assert!((geo.centered_editor_area.width() - 800.0).abs() < 0.5);
        assert!((geo.centered_left_margin.width() - 400.0).abs() < 0.5);
        assert!((geo.centered_right_margin.width() - 400.0).abs() < 0.5);

        // Custom ZenModeConfig selectively keeps status bar & tabs visible
        layout.status_bar_visible = true;
        layout.tabs_visible = true;
        layout.line_numbers_visible = true;
        layout.zen_config.hide_status_bar = false;
        layout.zen_config.hide_tabs = false;
        layout.zen_config.hide_line_numbers = true;
        layout.zen_config.silent_notifications = true;
        layout.toggle_zen_mode();
        assert!(layout.zen_mode);
        assert!(layout.status_bar_visible);
        assert!(layout.tabs_visible);
        assert!(!layout.line_numbers_visible);
        assert!(layout.silent_notifications);
        assert!(layout.full_screen);

        layout.toggle_zen_mode();
        assert!(!layout.zen_mode);
        assert!(layout.line_numbers_visible);
        assert!(!layout.silent_notifications);
        assert!(!layout.full_screen);

        // Double-Esc tracker
        let mut tracker = ZenModeEscTracker::new(Duration::from_millis(400));
        let t0 = Instant::now();
        assert!(!tracker.on_escape_at(t0));
        assert!(!tracker.on_escape_at(t0 + Duration::from_millis(600))); // expired, starts new window
        assert!(tracker.on_escape_at(t0 + Duration::from_millis(850))); // within 400ms -> exits!
        assert!(!tracker.on_escape_at(t0 + Duration::from_millis(900))); // reset after trigger
    }

    #[test]
    fn test_auxiliary_window_manager_move_and_reattach() {
        let mut mgr = AuxiliaryWindowManager::new();
        let id = mgr.move_editor_to_new_window(
            AuxiliaryEditorEntry {
                uri: "file:///a.rs".to_string(),
                title: "a.rs".to_string(),
                origin_group_id: 2,
                is_pinned: true,
                cursor_line: 10,
                cursor_column: 4,
            },
            None,
        );
        assert_eq!(mgr.window_count(), 1);
        assert_eq!(mgr.find_window_for_uri("file:///a.rs"), Some(id));
        assert!(mgr.move_editor_to_window(
            id,
            AuxiliaryEditorEntry {
                uri: "file:///b.rs".to_string(),
                title: "b.rs".to_string(),
                origin_group_id: 0,
                is_pinned: false,
                cursor_line: 1,
                cursor_column: 0,
            }
        ));
        assert_eq!(mgr.window(id).unwrap().editors.len(), 2);

        let reattached = mgr.attach_editor_back(id, "file:///a.rs").unwrap();
        assert_eq!(reattached.origin_group_id, 2);
        assert!(reattached.is_pinned);
        assert_eq!(mgr.window_count(), 1);

        // Attaching last editor automatically closes auxiliary window
        let reattached2 = mgr.attach_editor_back(id, "file:///b.rs").unwrap();
        assert_eq!(reattached2.uri, "file:///b.rs");
        assert_eq!(mgr.window_count(), 0);
        let events = mgr.drain_events();
        assert!(events
            .iter()
            .any(|e| matches!(e, AuxiliaryWindowEvent::Closed { id: cid, .. } if *cid == id)));
    }

    #[test]
    fn test_auxiliary_window_self_move_closed_event_and_non_finite_guards() {
        let mut mgr = AuxiliaryWindowManager::new();
        let entry_a = AuxiliaryEditorEntry {
            uri: "file:///solo.rs".to_string(),
            title: "solo.rs".to_string(),
            origin_group_id: 0,
            is_pinned: false,
            cursor_line: 1,
            cursor_column: 0,
        };
        let win_a = mgr.move_editor_to_new_window(entry_a.clone(), None);
        let _ = mgr.drain_events();

        // Moving the sole editor into its own window must NOT destroy the window or lose the editor.
        let mut updated_a = entry_a.clone();
        updated_a.cursor_line = 42;
        assert!(mgr.move_editor_to_window(win_a, updated_a));
        assert_eq!(mgr.window_count(), 1);
        assert_eq!(mgr.window(win_a).unwrap().editors.len(), 1);
        assert_eq!(mgr.window(win_a).unwrap().editors[0].cursor_line, 42);
        let self_move_events = mgr.drain_events();
        assert!(!self_move_events
            .iter()
            .any(|e| matches!(e, AuxiliaryWindowEvent::Closed { .. })));

        // Moving the last editor from win_a into win_b closes win_a AND emits Closed event.
        let win_b = mgr.move_editor_to_new_window(
            AuxiliaryEditorEntry {
                uri: "file:///other.rs".to_string(),
                title: "other.rs".to_string(),
                origin_group_id: 0,
                is_pinned: false,
                cursor_line: 0,
                cursor_column: 0,
            },
            None,
        );
        let _ = mgr.drain_events();
        assert!(mgr.move_editor_to_window(win_b, entry_a));
        assert_eq!(mgr.window_count(), 1);
        assert!(mgr.window(win_a).is_none());
        assert_eq!(mgr.window(win_b).unwrap().editors.len(), 2);
        let move_events = mgr.drain_events();
        assert!(move_events.iter().any(|e| matches!(
            e,
            AuxiliaryWindowEvent::Closed {
                id,
                remaining_editors,
            } if *id == win_a && remaining_editors.is_empty()
        )));

        // Non-finite x/y coordinates in update_bounds must be rejected.
        let orig_bounds = mgr.window(win_b).unwrap().bounds;
        assert!(!mgr.update_bounds(
            win_b,
            AuxiliaryWindowBounds {
                x: f32::NAN,
                y: 100.0,
                width: 800.0,
                height: 600.0,
            },
        ));
        assert!(!mgr.update_bounds(
            win_b,
            AuxiliaryWindowBounds {
                x: 100.0,
                y: f32::INFINITY,
                width: 800.0,
                height: 600.0,
            },
        ));
        assert_eq!(mgr.window(win_b).unwrap().bounds, orig_bounds);

        // CenteredLayoutConfig::apply sanitizes NaN / Infinity inputs cleanly.
        let cfg = CenteredLayoutConfig {
            enabled: true,
            max_width: f32::NAN,
            side_margin_ratio: f32::INFINITY,
            auto_resize: true,
        };
        let (left, center, right) = cfg.apply(Rect::from_xywh(0.0, 0.0, 1400.0, 800.0));
        assert!(left.min_x().is_finite() && left.width().is_finite());
        assert!(center.is_finite_positive());
        assert!(right.min_x().is_finite() && right.width().is_finite());
    }

    #[test]
    fn activity_bar_effective_visibility_honors_compact_sidebar_and_hidden() {
        let mut layout = WorkbenchLayout::new();
        layout.sidebar_visible = false;
        assert!(layout.is_activity_bar_effectively_visible());

        layout.set_activity_bar_location(ActivityBarLocation::Top);
        assert!(!layout.is_activity_bar_effectively_visible());
        layout.sidebar_visible = true;
        assert!(layout.is_activity_bar_effectively_visible());

        layout.set_activity_bar_location(ActivityBarLocation::Bottom);
        layout.sidebar_visible = false;
        assert!(!layout.is_activity_bar_effectively_visible());
        layout.sidebar_visible = true;
        assert!(layout.is_activity_bar_effectively_visible());

        layout.set_activity_bar_location(ActivityBarLocation::Hidden);
        assert!(!layout.is_activity_bar_effectively_visible());

        layout.set_activity_bar_location(ActivityBarLocation::Default);
        layout.activity_bar_visible = false;
        assert!(!layout.is_activity_bar_effectively_visible());
    }

    #[test]
    fn full_width_banner_shifts_all_regions_and_sashes_below_title_bar() {
        let mut layout = WorkbenchLayout::new();
        layout.title_bar_visible = true;
        layout.sidebar_visible = true;
        layout.secondary_sidebar_visible = true;
        layout.panel_visible = true;
        let bounds = Rect::from_xywh(0.0, 0.0, 1280.0, 800.0);

        let no_banner = layout.compute_regions(bounds);
        assert_eq!(no_banner.banner, Rect::zero());
        assert_eq!(no_banner.activity_bar.min_y(), WorkbenchLayout::TITLE_BAR_HEIGHT);

        let with_banner = layout.compute_regions_with_banner(bounds, WorkbenchLayout::BANNER_HEIGHT);
        assert_eq!(with_banner.banner.min_x(), 0.0);
        assert_eq!(with_banner.banner.width(), 1280.0);
        assert_eq!(with_banner.banner.min_y(), WorkbenchLayout::TITLE_BAR_HEIGHT);
        assert_eq!(with_banner.banner.height(), WorkbenchLayout::BANNER_HEIGHT);

        let expected_top = WorkbenchLayout::TITLE_BAR_HEIGHT + WorkbenchLayout::BANNER_HEIGHT;
        assert_eq!(with_banner.activity_bar.min_y(), expected_top);
        assert_eq!(with_banner.primary_sidebar.min_y(), expected_top);
        assert_eq!(with_banner.secondary_sidebar.min_y(), expected_top);
        assert_eq!(with_banner.editor_area.min_y(), expected_top);
        assert_eq!(
            with_banner.activity_bar.height(),
            no_banner.activity_bar.height() - WorkbenchLayout::BANNER_HEIGHT
        );
        assert_eq!(with_banner.status_bar, no_banner.status_bar);

        let sashes = layout.compute_sashes_with_banner(bounds, WorkbenchLayout::BANNER_HEIGHT);
        for sash in sashes {
            if sash.is_vertical {
                assert_eq!(sash.rect.min_y(), expected_top);
            }
        }
    }
}
