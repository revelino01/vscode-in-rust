//! Activity Bar icon strip, view containers, Manage/Accounts popup menus, compact Top/Bottom
//! layouts, and GPUI ActivityBarView component.

use crate::hover::{is_hovered, HoverTarget, TooltipPlacement};
use crate::layout::{ActivityBarLocation, SideBarLocation};
use parking_lot::RwLock;
use rustcode_platform::render::{
    codicon, CursorShape, Edges, EventResult, FontMetrics, GlyphRun, InputEvent, KeyCode,
    MouseButton, Point, Quad, Rect, Rgba, Scene, Shadow, View, WorkbenchThemeStyles,
    CODICON_FONT_FAMILY,
};
use rustcode_platform::Localizer;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActivityBarItem {
    pub id: String,
    pub title: String,
    pub icon: String,
    pub view_container_id: String,
    pub badge: Option<u32>,
}

#[derive(Debug, Clone)]
pub struct ActivityBar {
    pub items: Vec<ActivityBarItem>,
    pub active_item_index: usize,
}

impl Default for ActivityBar {
    fn default() -> Self {
        Self::new()
    }
}

impl ActivityBar {
    pub fn new() -> Self {
        Self {
            items: vec![
                ActivityBarItem {
                    id: "workbench.view.explorer".to_string(),
                    title: "Explorer".to_string(),
                    icon: "files".to_string(),
                    view_container_id: "explorer".to_string(),
                    badge: None,
                },
                ActivityBarItem {
                    id: "workbench.view.search".to_string(),
                    title: "Search".to_string(),
                    icon: "search".to_string(),
                    view_container_id: "search".to_string(),
                    badge: None,
                },
                ActivityBarItem {
                    id: "workbench.view.scm".to_string(),
                    title: "Source Control".to_string(),
                    icon: "source-control".to_string(),
                    view_container_id: "scm".to_string(),
                    badge: None,
                },
                ActivityBarItem {
                    id: "workbench.view.debug".to_string(),
                    title: "Run and Debug".to_string(),
                    icon: "debug".to_string(),
                    view_container_id: "debug".to_string(),
                    badge: None,
                },
                ActivityBarItem {
                    id: "workbench.view.extensions".to_string(),
                    title: "Extensions".to_string(),
                    icon: "extensions".to_string(),
                    view_container_id: "extensions".to_string(),
                    badge: None,
                },
                ActivityBarItem {
                    id: "workbench.view.testing".to_string(),
                    title: "Testing".to_string(),
                    icon: "beaker".to_string(),
                    view_container_id: "testing".to_string(),
                    badge: None,
                },
                ActivityBarItem {
                    id: "workbench.view.remote".to_string(),
                    title: "Remote Explorer".to_string(),
                    icon: "remote-explorer".to_string(),
                    view_container_id: "remote".to_string(),
                    badge: None,
                },
            ],
            active_item_index: 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActivityBarAction {
    SelectView(String),
    ToggleSidebar,
    Accounts,
    Manage,
}

/// Which global activity-bar popup menu is currently open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActivityBarPopupKind {
    Manage,
    Accounts,
}

/// A single row inside the Manage or Accounts popup menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActivityBarPopupItem {
    pub id: String,
    pub label: String,
    pub shortcut: String,
    pub command_id: String,
    pub is_separator: bool,
    pub enabled: bool,
}

impl ActivityBarPopupItem {
    pub fn command(
        id: impl Into<String>,
        label: impl Into<String>,
        command_id: impl Into<String>,
        shortcut: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            shortcut: shortcut.into(),
            command_id: command_id.into(),
            is_separator: false,
            enabled: true,
        }
    }

    pub fn separator() -> Self {
        Self {
            id: String::new(),
            label: String::new(),
            shortcut: String::new(),
            command_id: String::new(),
            is_separator: true,
            enabled: false,
        }
    }

    pub fn disabled_header(id: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            shortcut: String::new(),
            command_id: String::new(),
            is_separator: false,
            enabled: false,
        }
    }

    pub fn is_selectable(&self) -> bool {
        !self.is_separator && self.enabled && !self.command_id.is_empty()
    }
}

/// Authenticated account summary displayed in the Accounts popup menu.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActivityBarAccountInfo {
    pub id: String,
    pub label: String,
    pub provider: String,
}

/// Command/action emitted when the user activates an entry inside the Manage or Accounts popup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActivityBarMenuAction {
    ExecuteCommand(String),
}

/// Open state for the Activity Bar's Manage (`settings-gear`) or Accounts popup menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActivityBarPopupMenu {
    pub kind: ActivityBarPopupKind,
    pub items: Vec<ActivityBarPopupItem>,
    pub hovered_index: Option<usize>,
    pub selected_index: Option<usize>,
}

impl ActivityBarPopupMenu {
    pub fn first_selectable(&self) -> Option<usize> {
        self.items.iter().position(|i| i.is_selectable())
    }

    pub fn move_selection(&mut self, delta: isize) {
        let len = self.items.len();
        if len == 0 {
            self.selected_index = None;
            return;
        }
        let start = self
            .selected_index
            .or(self.hovered_index)
            .unwrap_or(if delta >= 0 { len - 1 } else { 0 });
        for step in 1..=len {
            let candidate = if delta >= 0 {
                (start + step) % len
            } else {
                (start + len - (step % len)) % len
            };
            if self.items[candidate].is_selectable() {
                self.selected_index = Some(candidate);
                self.hovered_index = Some(candidate);
                return;
            }
        }
    }

    pub fn active_item(&self) -> Option<&ActivityBarPopupItem> {
        self.selected_index
            .or(self.hovered_index)
            .and_then(|idx| self.items.get(idx))
            .filter(|i| i.is_selectable())
    }
}

/// Height of one vertical activity bar entry.
const SLOT_H: f32 = 48.0;
/// Modern UI: 36 px entries with an 8 px gap between them.
const MODERN_SLOT_H: f32 = 36.0;
const MODERN_SLOT_GAP: f32 = 8.0;
/// Modern UI: space above the first and below the last entry.
const MODERN_EDGE: f32 = 3.0;
/// Width of one compact horizontal activity bar entry (`Top` / `Bottom` location).
const COMPACT_SLOT_W: f32 = 32.0;
/// Codicon size inside a vertical entry.
const ICON_SIZE: f32 = 24.0;
/// Codicon size inside a compact horizontal entry.
const COMPACT_ICON_SIZE: f32 = 16.0;
const POPUP_W: f32 = 260.0;
const POPUP_ROW_H: f32 = 24.0;
const POPUP_SEP_H: f32 = 9.0;

/// Entries pinned to the bottom (or right in compact mode) of the bar, listed from the end inward.
const GLOBAL_ENTRIES: [(&str, ActivityBarAction); 2] = [
    ("settings-gear", ActivityBarAction::Manage),
    ("account", ActivityBarAction::Accounts),
];

/// Default keyboard shortcut VS Code shows in a view container's tooltip.
fn view_shortcut(view_container_id: &str) -> Option<&'static str> {
    let mac = cfg!(target_os = "macos");
    Some(match (view_container_id, mac) {
        ("explorer", false) => "Ctrl+Shift+E",
        ("explorer", true) => "\u{21e7}\u{2318}E",
        ("search", false) => "Ctrl+Shift+F",
        ("search", true) => "\u{21e7}\u{2318}F",
        ("scm", false) => "Ctrl+Shift+G",
        ("scm", true) => "\u{2303}\u{21e7}G",
        ("debug", false) => "Ctrl+Shift+D",
        ("debug", true) => "\u{21e7}\u{2318}D",
        ("extensions", false) => "Ctrl+Shift+X",
        ("extensions", true) => "\u{21e7}\u{2318}X",
        _ => return None,
    })
}

/// Codicon name for a view container.
fn view_icon(view_container_id: &str, fallback: &str) -> char {
    let name = match view_container_id {
        "explorer" => "files",
        "search" => "search",
        "scm" => "source-control",
        "debug" => "debug-alt",
        "extensions" => "extensions",
        "testing" => "beaker",
        "remote" => "remote-explorer",
        "outline" => "symbol-class",
        "timeline" => "history",
        "hierarchy" => "type-hierarchy",
        "terminal" => "terminal",
        "problems" => "warning",
        "output" => "output",
        _ => fallback,
    };
    codicon(name)
        .or_else(|| codicon("window"))
        .unwrap_or('?')
}

pub struct ActivityBarView {
    pub model: ActivityBar,
    pub last_action: Option<ActivityBarAction>,
    pub localizer: Localizer,
    /// Placement (`Default`, `Top`, `Bottom`, `Hidden`) from `workbench.activityBar.location`.
    pub location: ActivityBarLocation,
    /// Primary Sidebar side (`Left` / `Right`) from `workbench.sideBar.location`.
    pub sidebar_location: SideBarLocation,
    /// Currently open Manage / Accounts popup menu, if any.
    pub active_popup: Option<ActivityBarPopupMenu>,
    /// Last command emitted from the Manage / Accounts popup menu.
    pub last_menu_action: Option<ActivityBarMenuAction>,
    /// Signed-in accounts shown in the Accounts popup menu.
    pub accounts: Vec<ActivityBarAccountInfo>,
    /// Whether the Activity Bar currently holds keyboard focus (e.g. via `F6` part cycling).
    pub is_focused: bool,
    /// Index of the keyboard-focused Activity Bar view entry.
    pub focused_item_index: Option<usize>,
    /// Entries follow the Modern UI's 36 px layout (`workbench.experimental.modernUI`).
    pub modern: bool,
    /// Pointer position while it rests over the bar (hover brightens the icon under it).
    pub hover_pos: Option<Point>,
    last_font: RwLock<FontMetrics>,
}

impl Default for ActivityBarView {
    fn default() -> Self {
        Self::new(ActivityBar::new())
    }
}

impl ActivityBarView {
    pub fn new(model: ActivityBar) -> Self {
        Self {
            model,
            last_action: None,
            localizer: Localizer::default(),
            location: ActivityBarLocation::Default,
            sidebar_location: SideBarLocation::Left,
            active_popup: None,
            last_menu_action: None,
            accounts: Vec::new(),
            is_focused: false,
            focused_item_index: None,
            modern: false,
            hover_pos: None,
            last_font: RwLock::new(FontMetrics::default_monospace()),
        }
    }

    /// The entry under `pos` with its tooltip (VS Code: title and keyboard shortcut).
    pub fn hover_target_at(&self, pos: Point, bounds: Rect) -> Option<HoverTarget> {
        if !bounds.contains(pos) {
            return None;
        }
        let placement = match self.location {
            ActivityBarLocation::Top => TooltipPlacement::Below,
            ActivityBarLocation::Bottom => TooltipPlacement::Above,
            _ => match self.sidebar_location {
                SideBarLocation::Left => TooltipPlacement::Right,
                SideBarLocation::Right => TooltipPlacement::Left,
            },
        };
        if let Some((idx, rect)) = self
            .item_rects(bounds)
            .into_iter()
            .find(|(_, r)| r.contains(pos))
        {
            let item = self.model.items.get(idx)?;
            let title = self.localized_title(item);
            let tip = match view_shortcut(&item.view_container_id) {
                Some(keys) => format!("{title} ({keys})"),
                None => title,
            };
            return Some(
                HoverTarget::new(format!("activity:{}", item.id), rect)
                    .with_tooltip(tip, placement),
            );
        }
        self.global_entry_rects(bounds)
            .into_iter()
            .find(|(r, _, _)| r.contains(pos))
            .map(|(rect, icon, action)| {
                let tip = match action {
                    ActivityBarAction::Accounts => {
                        self.localizer.t("activityBar.accounts", "Accounts")
                    }
                    _ => self.localizer.t("activityBar.manage", "Manage"),
                };
                HoverTarget::new(format!("activity:{icon}"), rect).with_tooltip(tip, placement)
            })
    }

    /// Update keyboard focus state (`F6` / `Shift+F6`), syncing the focused slot to the active item.
    pub fn set_focused(&mut self, focused: bool) {
        self.is_focused = focused;
        if focused {
            let count = self.model.items.len();
            if count == 0 {
                self.focused_item_index = None;
            } else {
                let default_idx = self.model.active_item_index.min(count - 1);
                self.focused_item_index =
                    Some(self.focused_item_index.unwrap_or(default_idx).min(count - 1));
            }
        } else {
            self.focused_item_index = None;
        }
    }

    pub fn localized_title(&self, item: &ActivityBarItem) -> String {
        let key = match item.view_container_id.as_str() {
            "explorer" => Some("activityBar.explorer"),
            "search" => Some("activityBar.search"),
            "scm" => Some("activityBar.scm"),
            "debug" => Some("activityBar.debug"),
            "extensions" => Some("activityBar.extensions"),
            "testing" => Some("activityBar.testing"),
            _ => None,
        };
        match key {
            Some(k) => self.localizer.t(k, &item.title),
            None => item.title.clone(),
        }
    }

    pub fn active_item(&self) -> Option<&ActivityBarItem> {
        self.model.items.get(self.model.active_item_index)
    }

    pub fn set_active_index(&mut self, index: usize) {
        if index < self.model.items.len() {
            self.model.active_item_index = index;
        }
    }

    pub fn set_badge(&mut self, item_id: &str, badge: Option<u32>) {
        if let Some(item) = self.model.items.iter_mut().find(|i| i.id == item_id) {
            item.badge = badge;
        }
    }

    pub fn set_location(&mut self, location: ActivityBarLocation) {
        self.location = location;
        if location == ActivityBarLocation::Hidden {
            self.close_popup();
        }
    }

    pub fn set_sidebar_location(&mut self, sidebar_location: SideBarLocation) {
        self.sidebar_location = sidebar_location;
    }

    pub fn take_menu_action(&mut self) -> Option<ActivityBarMenuAction> {
        self.last_menu_action.take()
    }

    pub fn is_popup_open(&self) -> bool {
        self.active_popup.is_some()
    }

    pub fn close_popup(&mut self) {
        self.active_popup = None;
    }

    /// Build the standard VS Code Manage (`settings-gear`) menu items.
    pub fn manage_menu_items(&self) -> Vec<ActivityBarPopupItem> {
        let mod_key = if cfg!(target_os = "macos") { "Cmd" } else { "Ctrl" };
        vec![
            ActivityBarPopupItem::command(
                "manage.commandPalette",
                "Command Palette...",
                "workbench.action.showCommands",
                format!("{mod_key}+Shift+P"),
            ),
            ActivityBarPopupItem::separator(),
            ActivityBarPopupItem::command(
                "manage.profiles",
                "Profiles",
                "workbench.profiles.actions.switchProfile",
                "",
            ),
            ActivityBarPopupItem::command(
                "manage.settings",
                "Settings",
                "workbench.action.openSettings",
                format!("{mod_key}+,"),
            ),
            ActivityBarPopupItem::command(
                "manage.extensions",
                "Extensions",
                "workbench.view.extensions",
                format!("{mod_key}+Shift+X"),
            ),
            ActivityBarPopupItem::command(
                "manage.keybindings",
                "Keyboard Shortcuts",
                "workbench.action.openGlobalKeybindings",
                format!("{mod_key}+K {mod_key}+S"),
            ),
            ActivityBarPopupItem::command(
                "manage.snippets",
                "Snippets",
                "workbench.action.openSnippets",
                "",
            ),
            ActivityBarPopupItem::command(
                "manage.tasks",
                "Tasks",
                "workbench.action.tasks.runTask",
                "",
            ),
            ActivityBarPopupItem::separator(),
            ActivityBarPopupItem::command(
                "manage.colorTheme",
                "Themes: Color Theme",
                "workbench.action.selectTheme",
                format!("{mod_key}+K {mod_key}+T"),
            ),
            ActivityBarPopupItem::command(
                "manage.iconTheme",
                "Themes: File Icon Theme",
                "workbench.action.selectIconTheme",
                "",
            ),
            ActivityBarPopupItem::separator(),
            ActivityBarPopupItem::command(
                "manage.updates",
                "Check for Updates...",
                "update.checkForUpdate",
                "",
            ),
        ]
    }

    /// Build the standard VS Code Accounts popup menu items.
    pub fn accounts_menu_items(&self) -> Vec<ActivityBarPopupItem> {
        let mut items = Vec::new();
        if self.accounts.is_empty() {
            items.push(ActivityBarPopupItem::disabled_header(
                "accounts.none",
                "You are not signed in to any accounts",
            ));
        } else {
            for acc in &self.accounts {
                items.push(ActivityBarPopupItem::command(
                    format!("accounts.session.{}", acc.id),
                    format!("{} ({})", acc.label, acc.provider),
                    format!("workbench.action.accounts.manage:{}", acc.id),
                    "",
                ));
            }
        }
        items.push(ActivityBarPopupItem::separator());
        items.push(ActivityBarPopupItem::command(
            "accounts.signIn",
            "Sign in to Sync Settings...",
            "workbench.userDataSync.actions.turnOn",
            "",
        ));
        items.push(ActivityBarPopupItem::command(
            "accounts.cloudChanges",
            "Turn on Cloud Changes...",
            "workbench.editSessions.actions.turnOn",
            "",
        ));
        items.push(ActivityBarPopupItem::separator());
        items.push(ActivityBarPopupItem::command(
            "accounts.trustedExtensions",
            "Manage Trusted Extensions",
            "workbench.action.manageTrustedDomain",
            "",
        ));
        items
    }

    pub fn open_manage_menu(&mut self) {
        let items = self.manage_menu_items();
        let first = items.iter().position(|i| i.is_selectable());
        self.active_popup = Some(ActivityBarPopupMenu {
            kind: ActivityBarPopupKind::Manage,
            items,
            hovered_index: first,
            selected_index: first,
        });
    }

    pub fn open_accounts_menu(&mut self) {
        let items = self.accounts_menu_items();
        let first = items.iter().position(|i| i.is_selectable());
        self.active_popup = Some(ActivityBarPopupMenu {
            kind: ActivityBarPopupKind::Accounts,
            items,
            hovered_index: first,
            selected_index: first,
        });
    }

    pub fn toggle_popup(&mut self, kind: ActivityBarPopupKind) {
        if self.active_popup.as_ref().is_some_and(|p| p.kind == kind) {
            self.close_popup();
        } else {
            match kind {
                ActivityBarPopupKind::Manage => self.open_manage_menu(),
                ActivityBarPopupKind::Accounts => self.open_accounts_menu(),
            }
        }
    }

    /// Edge padding, entry height and distance between entries of the vertical bar.
    fn vertical_metrics(&self) -> (f32, f32, f32) {
        if self.modern {
            (MODERN_EDGE, MODERN_SLOT_H, MODERN_SLOT_H + MODERN_SLOT_GAP)
        } else {
            (0.0, SLOT_H, SLOT_H)
        }
    }

    /// The rounded square the Modern UI paints behind a hovered or active entry.
    fn modern_item_rect(slot: Rect, compact: bool) -> Rect {
        let side = if compact { 24.0 } else { 32.0 };
        Rect::from_xywh(
            slot.min_x() + (slot.width() - side) * 0.5,
            slot.min_y() + (slot.height() - side) * 0.5,
            side,
            side,
        )
    }

    /// Compute view-container icon slot rectangles for current `self.location`.
    pub fn item_rects(&self, bounds: Rect) -> Vec<(usize, Rect)> {
        if self.location == ActivityBarLocation::Hidden || !bounds.is_finite_positive() {
            return Vec::new();
        }
        let mut rects = Vec::new();
        if self.location.is_compact() {
            let reserved_global = (GLOBAL_ENTRIES.len() as f32) * COMPACT_SLOT_W;
            let max_x = (bounds.max_x() - reserved_global).max(bounds.min_x());
            for idx in 0..self.model.items.len() {
                let x = bounds.min_x() + (idx as f32) * COMPACT_SLOT_W;
                if x + COMPACT_SLOT_W > max_x + 0.5 {
                    break;
                }
                rects.push((
                    idx,
                    Rect::from_xywh(x, bounds.min_y(), COMPACT_SLOT_W, bounds.height()),
                ));
            }
        } else {
            let (edge, slot_h, step) = self.vertical_metrics();
            for idx in 0..self.model.items.len() {
                let y = bounds.min_y() + edge + (idx as f32) * step;
                if y + slot_h > bounds.max_y() {
                    break;
                }
                rects.push((
                    idx,
                    Rect::from_xywh(bounds.min_x(), y, bounds.width(), slot_h),
                ));
            }
        }
        rects
    }

    /// Rects of the bottom (or right, in compact mode) global entries (`settings-gear`, `account`).
    fn global_entry_rects(&self, bounds: Rect) -> Vec<(Rect, &'static str, ActivityBarAction)> {
        if self.location == ActivityBarLocation::Hidden || !bounds.is_finite_positive() {
            return Vec::new();
        }
        if self.location.is_compact() {
            GLOBAL_ENTRIES
                .iter()
                .enumerate()
                .filter_map(|(i, (icon, action))| {
                    let x = bounds.max_x() - (i as f32 + 1.0) * COMPACT_SLOT_W;
                    (x >= bounds.min_x()).then(|| {
                        let rect =
                            Rect::from_xywh(x, bounds.min_y(), COMPACT_SLOT_W, bounds.height());
                        (rect, *icon, action.clone())
                    })
                })
                .collect()
        } else {
            let (edge, slot_h, step) = self.vertical_metrics();
            let views_end = bounds.min_y() + edge + self.model.items.len() as f32 * step;
            GLOBAL_ENTRIES
                .iter()
                .enumerate()
                .filter_map(|(i, (icon, action))| {
                    let y = bounds.max_y() - edge - (i as f32) * step - slot_h;
                    (y >= views_end).then(|| {
                        let rect = Rect::from_xywh(bounds.min_x(), y, bounds.width(), slot_h);
                        (rect, *icon, action.clone())
                    })
                })
                .collect()
        }
    }

    fn popup_item_rects(&self, popup: &ActivityBarPopupMenu, popup_rect: Rect) -> Vec<(usize, Rect)> {
        let mut out = Vec::with_capacity(popup.items.len());
        let mut y = popup_rect.min_y() + 4.0;
        for (idx, item) in popup.items.iter().enumerate() {
            let h = if item.is_separator {
                POPUP_SEP_H
            } else {
                POPUP_ROW_H
            };
            if y + h > popup_rect.max_y() + 1.0 {
                break;
            }
            out.push((
                idx,
                Rect::from_xywh(popup_rect.min_x() + 2.0, y, popup_rect.width() - 4.0, h),
            ));
            y += h;
        }
        out
    }

    /// Compute the viewport-clamped rectangle of the currently open Manage/Accounts popup menu.
    pub fn popup_rect(&self, bar_bounds: Rect, window_bounds: Rect) -> Option<Rect> {
        let popup = self.active_popup.as_ref()?;
        if popup.items.is_empty() || !window_bounds.is_finite_positive() {
            return None;
        }
        let total_h: f32 = popup
            .items
            .iter()
            .map(|i| if i.is_separator { POPUP_SEP_H } else { POPUP_ROW_H })
            .sum::<f32>()
            + 8.0;
        let w = POPUP_W.min(window_bounds.width().max(120.0));
        let h = total_h.min((window_bounds.height() - 16.0).max(POPUP_ROW_H));

        let anchor = self
            .global_entry_rects(bar_bounds)
            .into_iter()
            .find(|(_, _, act)| {
                matches!(
                    (popup.kind, act),
                    (ActivityBarPopupKind::Manage, ActivityBarAction::Manage)
                        | (ActivityBarPopupKind::Accounts, ActivityBarAction::Accounts)
                )
            })
            .map(|(r, _, _)| r)
            .unwrap_or(bar_bounds);

        let (raw_x, raw_y) = if self.location.is_compact() {
            let x = anchor.min_x();
            let y = if self.location == ActivityBarLocation::Top {
                anchor.max_y() + 2.0
            } else {
                anchor.min_y() - h - 2.0
            };
            (x, y)
        } else {
            let x = match self.sidebar_location {
                SideBarLocation::Left => bar_bounds.max_x() + 2.0,
                SideBarLocation::Right => bar_bounds.min_x() - w - 2.0,
            };
            let y = anchor.max_y() - h;
            (x, y)
        };

        let clamped_x = raw_x
            .min((window_bounds.max_x() - w - 4.0).max(window_bounds.min_x()))
            .max(window_bounds.min_x() + 4.0);
        let clamped_y = raw_y
            .min((window_bounds.max_y() - h - 4.0).max(window_bounds.min_y()))
            .max(window_bounds.min_y() + 4.0);
        Some(Rect::from_xywh(clamped_x, clamped_y, w, h))
    }

    pub fn cursor_shape_at(&self, pos: Point, bounds: Rect) -> CursorShape {
        if self.location == ActivityBarLocation::Hidden
            || !bounds.is_finite_positive()
            || !bounds.contains(pos)
        {
            return CursorShape::Default;
        }
        let over_view = self
            .item_rects(bounds)
            .iter()
            .any(|(_, rect)| rect.contains(pos));
        if over_view
            || self
                .global_entry_rects(bounds)
                .iter()
                .any(|(rect, _, _)| rect.contains(pos))
        {
            CursorShape::Pointer
        } else {
            CursorShape::Default
        }
    }

    pub fn cursor_shape_at_with_overlay(
        &self,
        pos: Point,
        bar_bounds: Rect,
        window_bounds: Rect,
    ) -> CursorShape {
        if let Some(popup_rect) = self.popup_rect(bar_bounds, window_bounds) {
            if popup_rect.contains(pos) {
                return CursorShape::Pointer;
            }
        }
        self.cursor_shape_at(pos, bar_bounds)
    }

    fn push_icon_sized(
        scene: &mut Scene,
        glyph: char,
        slot: Rect,
        color: Rgba,
        icon_size: f32,
    ) {
        // The line box is the slot itself, so the glyph's em box sits on the slot's centre.
        let x = slot.min_x() + (slot.width() - icon_size) / 2.0;
        scene.push_finite_text(
            GlyphRun::new(
                glyph.to_string(),
                Point::new(x, slot.min_y()),
                Rect::from_xywh(x, slot.min_y(), icon_size, slot.height()),
                color,
                icon_size,
            )
            .with_font_family(CODICON_FONT_FAMILY)
            .with_line_height(slot.height()),
        );
    }

    /// Render the Manage or Accounts popup overlay on top of the workbench scene.
    pub fn render_popup(
        &self,
        bar_bounds: Rect,
        window_bounds: Rect,
        theme: &WorkbenchThemeStyles,
        font: &FontMetrics,
        scene: &mut Scene,
    ) {
        let Some(popup) = self.active_popup.as_ref() else {
            return;
        };
        let Some(rect) = self.popup_rect(bar_bounds, window_bounds) else {
            return;
        };

        scene.push_shadow(Shadow {
            bounds: rect,
            offset: Point::new(0.0, 2.0),
            blur: 10.0,
            spread: 0.0,
            color: Rgba::new(0.0, 0.0, 0.0, 0.4),
        });
        scene.push_finite_quad(
            Quad::new(rect)
                .with_background(theme.command_palette_bg)
                .with_border_edges(theme.command_palette_border, Edges::all(1.0)),
        );

        let rows = self.popup_item_rects(popup, rect);
        for (idx, row_rect) in rows {
            let Some(item) = popup.items.get(idx) else {
                continue;
            };
            if item.is_separator {
                let sep_y = row_rect.min_y() + row_rect.height() * 0.5;
                scene.push_finite_quad(
                    Quad::new(Rect::from_xywh(
                        row_rect.min_x() + 6.0,
                        sep_y,
                        (row_rect.width() - 12.0).max(0.0),
                        1.0,
                    ))
                    .with_background(theme.panel_border),
                );
                continue;
            }
            let is_highlighted =
                popup.selected_index == Some(idx) || popup.hovered_index == Some(idx);
            if is_highlighted && item.is_selectable() {
                scene.push_finite_quad(
                    Quad::new(row_rect).with_background(theme.command_palette_selected_bg),
                );
            }
            let fg = if item.enabled {
                theme.command_palette_fg
            } else {
                theme.breadcrumb_fg
            };
            let text_y = row_rect.min_y() + ((row_rect.height() - font.line_height) * 0.5).max(0.0);
            scene.push_finite_text(
                GlyphRun::new(
                    item.label.clone(),
                    Point::new(row_rect.min_x() + 10.0, text_y),
                    row_rect,
                    fg,
                    font.font_size,
                )
                .with_font_metrics(font),
            );
            if !item.shortcut.is_empty() {
                let sw = font.text_width_sized(&item.shortcut, font.font_size * 0.88);
                scene.push_finite_text(
                    GlyphRun::new(
                        item.shortcut.clone(),
                        Point::new(
                            (row_rect.max_x() - sw - 10.0).max(row_rect.min_x()),
                            text_y,
                        ),
                        row_rect,
                        theme.breadcrumb_fg,
                        font.font_size * 0.88,
                    )
                    .with_font_metrics(font),
                );
            }
        }
    }

    /// Dispatch input events for both the Activity Bar strip AND its open Manage/Accounts popup.
    pub fn handle_event_with_overlay(
        &mut self,
        event: &InputEvent,
        bar_bounds: Rect,
        window_bounds: Rect,
    ) -> EventResult {
        if self.location == ActivityBarLocation::Hidden {
            return EventResult::Ignored;
        }
        if self.active_popup.is_some() {
            match event {
                InputEvent::KeyDown(k) => match k.key {
                    KeyCode::Escape => {
                        self.close_popup();
                        return EventResult::Consumed;
                    }
                    KeyCode::ArrowDown => {
                        if let Some(popup) = &mut self.active_popup {
                            popup.move_selection(1);
                        }
                        return EventResult::Consumed;
                    }
                    KeyCode::ArrowUp => {
                        if let Some(popup) = &mut self.active_popup {
                            popup.move_selection(-1);
                        }
                        return EventResult::Consumed;
                    }
                    KeyCode::Enter => {
                        let cmd = self
                            .active_popup
                            .as_ref()
                            .and_then(|p| p.active_item())
                            .map(|item| item.command_id.clone());
                        self.close_popup();
                        if let Some(command_id) = cmd {
                            self.last_menu_action =
                                Some(ActivityBarMenuAction::ExecuteCommand(command_id));
                        }
                        return EventResult::Consumed;
                    }
                    _ => {}
                },
                InputEvent::MouseMove(mm) => {
                    if let Some(popup_rect) = self.popup_rect(bar_bounds, window_bounds) {
                        if popup_rect.contains(mm.position) {
                            if let Some(popup) = self.active_popup.clone() {
                                let rows = self.popup_item_rects(&popup, popup_rect);
                                if let Some((idx, _)) =
                                    rows.into_iter().find(|(_, r)| r.contains(mm.position))
                                {
                                    if let Some(active) = &mut self.active_popup {
                                        if active
                                            .items
                                            .get(idx)
                                            .is_some_and(|i| i.is_selectable())
                                        {
                                            active.hovered_index = Some(idx);
                                            active.selected_index = Some(idx);
                                        }
                                    }
                                }
                            }
                            return EventResult::Consumed;
                        }
                    }
                }
                InputEvent::MouseDown(mouse) if mouse.button == MouseButton::Left => {
                    if let Some(popup_rect) = self.popup_rect(bar_bounds, window_bounds) {
                        if popup_rect.contains(mouse.position) {
                            let clicked_cmd = self.active_popup.as_ref().and_then(|popup| {
                                let rows = self.popup_item_rects(popup, popup_rect);
                                rows.into_iter()
                                    .find(|(_, r)| r.contains(mouse.position))
                                    .and_then(|(idx, _)| popup.items.get(idx))
                                    .filter(|item| item.is_selectable())
                                    .map(|item| item.command_id.clone())
                            });
                            self.close_popup();
                            if let Some(cmd) = clicked_cmd {
                                self.last_menu_action =
                                    Some(ActivityBarMenuAction::ExecuteCommand(cmd));
                            }
                            return EventResult::Consumed;
                        }
                    }
                    // Clicking outside the popup closes it; if click was on a global button let
                    // handle_event toggle cleanly, otherwise close and consume outside dismiss.
                    if !bar_bounds.contains(mouse.position) {
                        self.close_popup();
                        return EventResult::Consumed;
                    }
                }
                _ => {}
            }
        }
        self.handle_event(event, bar_bounds)
    }
}

impl View for ActivityBarView {
    fn render(
        &self,
        bounds: Rect,
        theme: &WorkbenchThemeStyles,
        font: &FontMetrics,
        scene: &mut Scene,
    ) {
        if self.location == ActivityBarLocation::Hidden || !bounds.is_finite_positive() {
            return;
        }
        *self.last_font.write() = font.clone();

        // Background + `activityBar.border` (or `contrastBorder`) edge towards the side bar
        scene.push_quad(Quad::new(bounds).with_background(theme.activity_bar_bg));
        let border_edges = match self.location {
            ActivityBarLocation::Top => Edges::new(0.0, 0.0, 1.0, 0.0),
            ActivityBarLocation::Bottom => Edges::new(1.0, 0.0, 0.0, 0.0),
            ActivityBarLocation::Default => match self.sidebar_location {
                SideBarLocation::Left => Edges::new(0.0, 1.0, 0.0, 0.0),
                SideBarLocation::Right => Edges::new(0.0, 0.0, 0.0, 1.0),
            },
            ActivityBarLocation::Hidden => Edges::all(0.0),
        };
        let modern = theme.modern;
        if let Some(border) = theme.chrome.activity_bar_border.filter(|_| !modern.enabled) {
            scene.push_quad(Quad::new(bounds).with_border_edges(border, border_edges));
        }

        let is_compact = self.location.is_compact();
        let icon_size = if is_compact {
            COMPACT_ICON_SIZE
        } else {
            ICON_SIZE
        };

        for (idx, slot) in self.item_rects(bounds) {
            let Some(item) = self.model.items.get(idx) else {
                continue;
            };
            let is_active = idx == self.model.active_item_index;
            let hovered = is_hovered(self.hover_pos, slot);

            if modern.enabled {
                if is_active || hovered {
                    let (bg, outline) = if theme.has_contrast_border() {
                        (Rgba::transparent(), theme.focus_outline_color())
                    } else if is_active {
                        (modern.item_active_bg, Rgba::transparent())
                    } else {
                        (modern.item_hover_bg, Rgba::transparent())
                    };
                    scene.push_finite_quad(
                        Quad::new(Self::modern_item_rect(slot, is_compact))
                            .with_background(bg)
                            .with_border(outline, 1.0)
                            .with_corner_radius(modern.item_radius()),
                    );
                }
            } else if is_active {
                let bar_rect = match self.location {
                    ActivityBarLocation::Top => {
                        Rect::from_xywh(slot.min_x(), slot.max_y() - 2.0, slot.width(), 2.0)
                    }
                    ActivityBarLocation::Bottom => {
                        Rect::from_xywh(slot.min_x(), slot.min_y(), slot.width(), 2.0)
                    }
                    ActivityBarLocation::Default => match self.sidebar_location {
                        SideBarLocation::Left => {
                            Rect::from_xywh(slot.min_x(), slot.min_y(), 2.0, slot.height())
                        }
                        SideBarLocation::Right => {
                            Rect::from_xywh(slot.max_x() - 2.0, slot.min_y(), 2.0, slot.height())
                        }
                    },
                    ActivityBarLocation::Hidden => Rect::zero(),
                };
                if bar_rect.is_finite_positive() {
                    scene.push_quad(
                        Quad::new(bar_rect).with_background(theme.activity_bar_active_border),
                    );
                }
            }

            if self.is_focused
                && self
                    .focused_item_index
                    .unwrap_or(self.model.active_item_index)
                    == idx
            {
                let focus_rect = Rect::from_xywh(
                    slot.min_x() + 1.0,
                    slot.min_y() + 1.0,
                    (slot.width() - 2.0).max(1.0),
                    (slot.height() - 2.0).max(1.0),
                );
                scene.push_finite_quad(
                    Quad::new(focus_rect)
                        .with_border_edges(theme.activity_bar_active_border, Edges::all(1.0)),
                );
            }

            let text_color = if modern.enabled && is_active {
                modern.item_active_fg
            } else if modern.enabled && hovered {
                modern.item_hover_fg
            } else if is_active || hovered {
                theme.activity_bar_fg
            } else {
                theme.activity_bar_inactive_fg
            };

            Self::push_icon_sized(
                scene,
                view_icon(&item.view_container_id, &item.icon),
                slot,
                text_color,
                icon_size,
            );

            // Badge indicator if present
            if let Some(badge) = item.badge {
                let badge_str = badge.to_string();
                let badge_size = font.font_size * if is_compact { 0.7 } else { 0.8 };
                let b_w = (font.text_width_sized(&badge_str, badge_size) + 6.0).max(14.0);
                let b_h = if is_compact { 12.0 } else { 14.0 };
                let b_x = slot.max_x() - b_w - 2.0;
                let b_y = slot.max_y() - b_h - if is_compact { 2.0 } else { 6.0 };

                scene.push_quad(
                    Quad::new(Rect::from_xywh(b_x, b_y, b_w, b_h))
                        .with_background(theme.activity_bar_badge_bg)
                        .with_corner_radius(b_h / 2.0),
                );

                scene.push_text(
                    GlyphRun::new(
                        badge_str,
                        Point::new(b_x + 3.0, b_y),
                        Rect::from_xywh(b_x + 3.0, b_y, (b_w - 6.0).max(1.0), b_h),
                        theme.activity_bar_badge_fg,
                        badge_size,
                    )
                    .with_font_metrics(font),
                );
            }
        }

        for (slot, icon, action) in self.global_entry_rects(bounds) {
            let is_open = self.active_popup.as_ref().is_some_and(|p| {
                matches!(
                    (p.kind, &action),
                    (ActivityBarPopupKind::Manage, ActivityBarAction::Manage)
                        | (ActivityBarPopupKind::Accounts, ActivityBarAction::Accounts)
                )
            });
            if modern.enabled && (is_open || is_hovered(self.hover_pos, slot)) {
                scene.push_finite_quad(
                    Quad::new(Self::modern_item_rect(slot, is_compact))
                        .with_background(modern.item_hover_bg)
                        .with_corner_radius(modern.item_radius()),
                );
            }
            let color = if is_open || is_hovered(self.hover_pos, slot) {
                theme.activity_bar_fg
            } else {
                theme.activity_bar_inactive_fg
            };
            if let Some(glyph) = codicon(icon) {
                Self::push_icon_sized(scene, glyph, slot, color, icon_size);
            }
        }
    }

    fn handle_event(&mut self, event: &InputEvent, bounds: Rect) -> EventResult {
        if self.location == ActivityBarLocation::Hidden {
            return EventResult::Ignored;
        }
        match event {
            InputEvent::MouseDown(mouse) => {
                if !bounds.contains(mouse.position) {
                    return EventResult::Ignored;
                }
                if let Some((_, _, action)) = self
                    .global_entry_rects(bounds)
                    .into_iter()
                    .find(|(rect, _, _)| rect.contains(mouse.position))
                {
                    match action {
                        ActivityBarAction::Manage => self.toggle_popup(ActivityBarPopupKind::Manage),
                        ActivityBarAction::Accounts => {
                            self.toggle_popup(ActivityBarPopupKind::Accounts)
                        }
                        _ => {}
                    }
                    self.last_action = Some(action);
                    return EventResult::Consumed;
                }
                if let Some((idx, _)) = self
                    .item_rects(bounds)
                    .into_iter()
                    .find(|(_, rect)| rect.contains(mouse.position))
                {
                    self.close_popup();
                    self.focused_item_index = self.is_focused.then_some(idx);
                    if idx == self.model.active_item_index {
                        self.last_action = Some(ActivityBarAction::ToggleSidebar);
                    } else {
                        self.model.active_item_index = idx;
                        let v_id = self.model.items[idx].view_container_id.clone();
                        self.last_action = Some(ActivityBarAction::SelectView(v_id));
                    }
                    EventResult::Consumed
                } else {
                    EventResult::Ignored
                }
            }
            InputEvent::KeyDown(key) if self.is_focused => {
                let count = self.model.items.len();
                if count == 0 {
                    return EventResult::Ignored;
                }
                let cur = self
                    .focused_item_index
                    .unwrap_or(self.model.active_item_index)
                    .min(count - 1);
                match key.key {
                    KeyCode::ArrowDown | KeyCode::ArrowRight => {
                        self.focused_item_index = Some((cur + 1) % count);
                        EventResult::Consumed
                    }
                    KeyCode::ArrowUp | KeyCode::ArrowLeft => {
                        self.focused_item_index = Some((cur + count - 1) % count);
                        EventResult::Consumed
                    }
                    KeyCode::Home => {
                        self.focused_item_index = Some(0);
                        EventResult::Consumed
                    }
                    KeyCode::End => {
                        self.focused_item_index = Some(count - 1);
                        EventResult::Consumed
                    }
                    KeyCode::Enter | KeyCode::Char(' ') => {
                        self.close_popup();
                        if cur == self.model.active_item_index {
                            self.last_action = Some(ActivityBarAction::ToggleSidebar);
                        } else {
                            self.model.active_item_index = cur;
                            let v_id = self.model.items[cur].view_container_id.clone();
                            self.last_action = Some(ActivityBarAction::SelectView(v_id));
                        }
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
    use rustcode_platform::keybindings::Modifiers;
    use rustcode_platform::render::{KeyEvent, MouseEvent, MouseMoveEvent};

    #[test]
    fn test_activity_bar_draws_theme_border_towards_side_bar() {
        let themes = rustcode_platform::ThemeService::new();
        let font = FontMetrics::default_monospace();
        let bounds = Rect::from_xywh(0.0, 0.0, 48.0, 600.0);
        let right_borders = |theme: &WorkbenchThemeStyles| {
            let mut scene = Scene::new();
            ActivityBarView::default().render(bounds, theme, &font, &mut scene);
            scene
                .quads()
                .into_iter()
                .filter(|q| q.bounds == bounds && q.border_width.right > 0.0)
                .filter_map(|q| q.border_color)
                .collect::<Vec<_>>()
        };
        let modern =
            WorkbenchThemeStyles::from_theme(themes.get_theme("Default Dark Modern").unwrap());
        assert_eq!(right_borders(&modern), vec![Rgba::from_hex("#2B2B2B").unwrap()]);
        let plus =
            WorkbenchThemeStyles::from_theme(themes.get_theme("Default Dark+").unwrap());
        assert!(right_borders(&plus).is_empty());
    }

    #[test]
    fn test_activity_bar_view_render_and_click() {
        let mut view = ActivityBarView::default();
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();

        let bounds = Rect::from_xywh(0.0, 0.0, 48.0, 600.0);
        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);

        assert!(!scene.quads().is_empty());
        let files = codicon("files").unwrap().to_string();
        assert!(scene.contains_text(&files));

        // Click search icon (slot 1)
        let click_ev = InputEvent::MouseDown(MouseEvent::new(
            Point::new(24.0, 48.0 + 20.0),
            MouseButton::Left,
        ));
        let res = view.handle_event(&click_ev, bounds);
        assert_eq!(res, EventResult::Consumed);
        assert_eq!(view.model.active_item_index, 1);
        assert_eq!(
            view.last_action,
            Some(ActivityBarAction::SelectView("search".to_string()))
        );

        // Click active search icon again -> ToggleSidebar
        let res2 = view.handle_event(&click_ev, bounds);
        assert_eq!(res2, EventResult::Consumed);
        assert_eq!(view.last_action, Some(ActivityBarAction::ToggleSidebar));
    }

    #[test]
    fn test_activity_bar_manage_and_accounts_entries() {
        let mut view = ActivityBarView::default();
        let bounds = Rect::from_xywh(0.0, 0.0, 48.0, 600.0);
        for (y, action) in [
            (600.0 - 24.0, ActivityBarAction::Manage),
            (600.0 - 72.0, ActivityBarAction::Accounts),
        ] {
            let click = InputEvent::MouseDown(MouseEvent::new(Point::new(24.0, y), MouseButton::Left));
            assert_eq!(view.handle_event(&click, bounds), EventResult::Consumed);
            assert_eq!(view.last_action, Some(action));
        }
        assert_eq!(view.model.active_item_index, 0);
    }

    #[test]
    fn test_activity_bar_testing_index_5_and_badge() {
        let mut view = ActivityBarView::default();
        assert_eq!(view.model.items.len(), 7);
        assert_eq!(view.model.items[4].id, "workbench.view.extensions");
        assert_eq!(view.model.items[5].id, "workbench.view.testing");
        assert_eq!(view.model.items[5].title, "Testing");

        view.set_badge("workbench.view.testing", Some(3));
        assert_eq!(view.model.items[5].badge, Some(3));

        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();
        let bounds = Rect::from_xywh(0.0, 0.0, 48.0, 600.0);
        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);
        let beaker = codicon("beaker").unwrap().to_string();
        assert!(scene.contains_text(&beaker));
        assert!(scene.contains_text("3"));

        let click_testing = InputEvent::MouseDown(MouseEvent::new(
            Point::new(24.0, 5.0 * 48.0 + 20.0),
            MouseButton::Left,
        ));
        assert_eq!(
            view.handle_event(&click_testing, bounds),
            EventResult::Consumed
        );
        assert_eq!(view.model.active_item_index, 5);
        assert_eq!(
            view.last_action,
            Some(ActivityBarAction::SelectView("testing".to_string()))
        );
    }

    #[test]
    fn test_activity_bar_manage_and_accounts_popup_navigation_and_click() {
        let mut view = ActivityBarView::default();
        view.accounts.push(ActivityBarAccountInfo {
            id: "gh-1".to_string(),
            label: "octocat".to_string(),
            provider: "GitHub".to_string(),
        });
        let bar_bounds = Rect::from_xywh(0.0, 0.0, 48.0, 600.0);
        let win_bounds = Rect::from_xywh(0.0, 0.0, 1200.0, 700.0);
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();

        // Click Manage gear -> opens Manage popup
        let manage_click = InputEvent::MouseDown(MouseEvent::new(
            Point::new(24.0, 600.0 - 24.0),
            MouseButton::Left,
        ));
        assert_eq!(
            view.handle_event_with_overlay(&manage_click, bar_bounds, win_bounds),
            EventResult::Consumed
        );
        assert!(view.is_popup_open());
        assert_eq!(
            view.active_popup.as_ref().unwrap().kind,
            ActivityBarPopupKind::Manage
        );

        let mut scene = Scene::new();
        view.render_popup(bar_bounds, win_bounds, &theme, &font, &mut scene);
        assert!(scene.contains_text("Command Palette..."));
        assert!(scene.contains_text("Settings"));
        assert!(scene.contains_text("Keyboard Shortcuts"));

        // ArrowDown skips separator to Profiles, then ArrowDown -> Settings, Enter executes
        let down = InputEvent::KeyDown(KeyEvent::new(KeyCode::ArrowDown, Modifiers::none()));
        view.handle_event_with_overlay(&down, bar_bounds, win_bounds);
        view.handle_event_with_overlay(&down, bar_bounds, win_bounds);
        let enter = InputEvent::KeyDown(KeyEvent::new(KeyCode::Enter, Modifiers::none()));
        view.handle_event_with_overlay(&enter, bar_bounds, win_bounds);
        assert!(!view.is_popup_open());
        assert_eq!(
            view.take_menu_action(),
            Some(ActivityBarMenuAction::ExecuteCommand(
                "workbench.action.openSettings".to_string()
            ))
        );

        // Open Accounts popup and hover/click signed-in account
        let accounts_click = InputEvent::MouseDown(MouseEvent::new(
            Point::new(24.0, 600.0 - 72.0),
            MouseButton::Left,
        ));
        view.handle_event_with_overlay(&accounts_click, bar_bounds, win_bounds);
        assert_eq!(
            view.active_popup.as_ref().unwrap().kind,
            ActivityBarPopupKind::Accounts
        );
        let popup_rect = view.popup_rect(bar_bounds, win_bounds).unwrap();
        let first_row_pt = Point::new(popup_rect.min_x() + 20.0, popup_rect.min_y() + 12.0);
        assert_eq!(
            view.cursor_shape_at_with_overlay(first_row_pt, bar_bounds, win_bounds),
            CursorShape::Pointer
        );
        view.handle_event_with_overlay(
            &InputEvent::MouseMove(MouseMoveEvent {
                position: first_row_pt,
            }),
            bar_bounds,
            win_bounds,
        );
        view.handle_event_with_overlay(
            &InputEvent::MouseDown(MouseEvent::new(first_row_pt, MouseButton::Left)),
            bar_bounds,
            win_bounds,
        );
        assert!(!view.is_popup_open());
        assert_eq!(
            view.take_menu_action(),
            Some(ActivityBarMenuAction::ExecuteCommand(
                "workbench.action.accounts.manage:gh-1".to_string()
            ))
        );
    }

    #[test]
    fn test_activity_bar_compact_top_bottom_and_hidden() {
        let mut view = ActivityBarView::default();
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();

        // Compact Top horizontal strip inside sidebar header
        view.set_location(ActivityBarLocation::Top);
        let strip = Rect::from_xywh(0.0, 0.0, 300.0, 35.0);
        let mut scene = Scene::new();
        view.render(strip, &theme, &font, &mut scene);
        assert!(!scene.is_empty());

        // Click horizontal slot 1 (Search)
        let click_search = InputEvent::MouseDown(MouseEvent::new(
            Point::new(COMPACT_SLOT_W + 10.0, 16.0),
            MouseButton::Left,
        ));
        assert_eq!(view.handle_event(&click_search, strip), EventResult::Consumed);
        assert_eq!(
            view.last_action,
            Some(ActivityBarAction::SelectView("search".to_string()))
        );

        // Hidden mode renders nothing and ignores input
        view.set_location(ActivityBarLocation::Hidden);
        let mut hidden_scene = Scene::new();
        view.render(strip, &theme, &font, &mut hidden_scene);
        assert!(hidden_scene.is_empty());
        assert_eq!(view.handle_event(&click_search, strip), EventResult::Ignored);
    }
}
