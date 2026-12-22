//! Persistent storage service (`StorageBackend`, `InMemoryStorageBackend`, and
//! `#[cfg(feature = "desktop")] SqliteStorageService` backed by `rusqlite`).

use crate::fs::{paths_equivalent, strip_windows_verbatim_prefix};
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use thiserror::Error;

pub const DEFAULT_MAX_RECENT_WORKSPACES: usize = 20;

#[derive(Debug, Error)]
pub enum StorageError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("Database error: {0}")]
    Database(String),

    #[error("Serialization error: {0}")]
    Serialization(#[from] serde_json::Error),

    #[error("Invalid storage input: {0}")]
    InvalidInput(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MementoScope {
    Global,
    Workspace(String),
}

#[cfg(feature = "desktop")]
impl MementoScope {
    fn as_parts(&self) -> (&'static str, &str) {
        match self {
            Self::Global => ("global", ""),
            Self::Workspace(key) => ("workspace", key.as_str()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct PersistedTabState {
    pub uri: String,
    #[serde(default)]
    pub cursor_line: usize,
    #[serde(default)]
    pub cursor_col: usize,
    #[serde(default)]
    pub scroll_top: f32,
    #[serde(default)]
    pub scroll_left: f32,
}

fn default_panel_position_string() -> String {
    "bottom".to_string()
}

fn default_secondary_sidebar_width() -> f32 {
    260.0
}

fn default_panel_width() -> f32 {
    300.0
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct PersistedWorkspaceState {
    #[serde(default)]
    pub open_files: Vec<String>,
    #[serde(default)]
    pub active_tab_index: Option<usize>,
    #[serde(default)]
    pub tab_states: Vec<PersistedTabState>,
    #[serde(default)]
    pub sidebar_visible: bool,
    #[serde(default)]
    pub sidebar_width: f32,
    #[serde(default)]
    pub panel_visible: bool,
    #[serde(default)]
    pub panel_height: f32,
    #[serde(default)]
    pub active_theme_id: Option<String>,
    #[serde(default)]
    pub secondary_sidebar_visible: bool,
    #[serde(default = "default_secondary_sidebar_width")]
    pub secondary_sidebar_width: f32,
    #[serde(default = "default_panel_position_string")]
    pub panel_position: String,
    #[serde(default = "default_panel_width")]
    pub panel_width: f32,
    #[serde(default)]
    pub title_bar_visible: bool,
    #[serde(default)]
    pub zoom_level: f32,
    #[serde(default)]
    pub zen_mode: bool,
    /// URI of the tab that had focus, which is steadier than its index.
    #[serde(default)]
    pub active_uri: Option<String>,
    /// Explorer folders that were open, as paths.
    #[serde(default)]
    pub expanded_folders: Vec<String>,
}

pub const WINDOW_STATE_MEMENTO_EXT: &str = "rustcode.window";
pub const WINDOW_STATE_MEMENTO_KEY: &str = "windowState";
pub const WORKBENCH_LAYOUT_MEMENTO_EXT: &str = "rustcode.workbench";
pub const WORKBENCH_LAYOUT_MEMENTO_KEY: &str = "workbenchLayout";
pub const WORKBENCH_LAYOUT_SCHEMA_VERSION: u32 = 1;
pub const MAX_SPLIT_TREE_DEPTH: usize = 32;
pub const MAX_SPLIT_LAYOUT_JSON_BYTES: usize = 4 * 1024 * 1024;
pub const SQLITE_BUSY_TIMEOUT_MS: u32 = 5_000;
pub const MIN_RESTORED_WINDOW_WIDTH: u32 = 320;
pub const MIN_RESTORED_WINDOW_HEIGHT: u32 = 240;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum SplitOrientation {
    #[default]
    Horizontal,
    Vertical,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum SidebarLocation {
    #[default]
    Left,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum PanelLocation {
    #[default]
    Bottom,
    Top,
    Left,
    Right,
}

impl PanelLocation {
    pub fn from_config_str(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "top" => Self::Top,
            "left" => Self::Left,
            "right" => Self::Right,
            _ => Self::Bottom,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Bottom => "bottom",
            Self::Top => "top",
            Self::Left => "left",
            Self::Right => "right",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct PersistedEditorTab {
    pub uri: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view_type: Option<String>,
    #[serde(default)]
    pub cursor_line: usize,
    #[serde(default)]
    pub cursor_col: usize,
    #[serde(default)]
    pub scroll_top: f32,
    #[serde(default)]
    pub scroll_left: f32,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub preview: bool,
    #[serde(default)]
    pub sticky: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct PersistedEditorGroup {
    #[serde(default)]
    pub id: u64,
    #[serde(default)]
    pub tabs: Vec<PersistedEditorTab>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_tab_index: Option<usize>,
    #[serde(default)]
    pub locked: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_tab_index: Option<usize>,
}

impl PersistedEditorGroup {
    pub fn sanitize(&mut self) {
        for tab in &mut self.tabs {
            if !tab.scroll_top.is_finite() || tab.scroll_top < 0.0 {
                tab.scroll_top = 0.0;
            }
            if !tab.scroll_left.is_finite() || tab.scroll_left < 0.0 {
                tab.scroll_left = 0.0;
            }
        }
        self.active_tab_index = if self.tabs.is_empty() {
            None
        } else {
            self.active_tab_index
                .map(|idx| idx.min(self.tabs.len() - 1))
                .or(Some(0))
        };
        self.preview_tab_index = self
            .preview_tab_index
            .filter(|&idx| idx < self.tabs.len());
    }
}

/// Arbitrary recursive editor split tree supporting horizontal/vertical splits and ratios.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum PersistedSplitNode {
    Leaf {
        group: PersistedEditorGroup,
    },
    Split {
        #[serde(default)]
        orientation: SplitOrientation,
        #[serde(default)]
        ratios: Vec<f32>,
        #[serde(default)]
        children: Vec<PersistedSplitNode>,
    },
}

impl Default for PersistedSplitNode {
    fn default() -> Self {
        Self::Leaf {
            group: PersistedEditorGroup {
                id: 1,
                ..Default::default()
            },
        }
    }
}

fn normalize_ratios(ratios: &mut Vec<f32>, count: usize) {
    if count == 0 {
        ratios.clear();
        return;
    }
    if ratios.len() != count {
        let eq = 1.0 / (count as f32);
        *ratios = vec![eq; count];
        return;
    }
    let mut sum = 0.0f32;
    for r in ratios.iter_mut() {
        if !r.is_finite() || *r <= 0.0 {
            *r = 0.0;
        } else {
            sum += *r;
        }
    }
    if sum <= 0.0 || !sum.is_finite() {
        let eq = 1.0 / (count as f32);
        for r in ratios.iter_mut() {
            *r = eq;
        }
    } else {
        for r in ratios.iter_mut() {
            *r /= sum;
        }
    }
}

impl PersistedSplitNode {
    pub fn depth(&self) -> usize {
        match self {
            Self::Leaf { .. } => 1,
            Self::Split { children, .. } => {
                1 + children.iter().map(Self::depth).max().unwrap_or(0)
            }
        }
    }

    pub fn group_count(&self) -> usize {
        match self {
            Self::Leaf { .. } => 1,
            Self::Split { children, .. } => children.iter().map(Self::group_count).sum(),
        }
    }

    pub fn collect_groups(&self, out: &mut Vec<PersistedEditorGroup>) {
        match self {
            Self::Leaf { group } => out.push(group.clone()),
            Self::Split { children, .. } => {
                for child in children {
                    child.collect_groups(out);
                }
            }
        }
    }

    pub fn first_group_id(&self) -> Option<u64> {
        match self {
            Self::Leaf { group } => Some(group.id),
            Self::Split { children, .. } => children.iter().find_map(Self::first_group_id),
        }
    }

    pub fn contains_group_id(&self, id: u64) -> bool {
        match self {
            Self::Leaf { group } => group.id == id,
            Self::Split { children, .. } => children.iter().any(|c| c.contains_group_id(id)),
        }
    }

    /// Normalize split ratios, clamp tab indices, collapse empty/singleton splits,
    /// and cap recursion depth at `max_depth` without panicking.
    pub fn sanitize(&mut self, max_depth: usize) {
        self.sanitize_at_depth(1, max_depth.max(1));
    }

    fn sanitize_at_depth(&mut self, cur_depth: usize, max_depth: usize) {
        match self {
            Self::Leaf { group } => group.sanitize(),
            Self::Split {
                ratios, children, ..
            } => {
                if children.is_empty() {
                    *self = Self::default();
                    return;
                }
                if cur_depth >= max_depth {
                    let mut flattened = Vec::new();
                    for child in children.iter() {
                        child.collect_groups(&mut flattened);
                    }
                    let mut merged = flattened.into_iter().next().unwrap_or_default();
                    merged.sanitize();
                    *self = Self::Leaf { group: merged };
                    return;
                }
                for child in children.iter_mut() {
                    child.sanitize_at_depth(cur_depth + 1, max_depth);
                }
                if children.len() == 1 {
                    let single = children.remove(0);
                    *self = single;
                    return;
                }
                normalize_ratios(ratios, children.len());
            }
        }
    }
}

fn default_sidebar_width() -> f32 {
    260.0
}

fn default_panel_height() -> f32 {
    220.0
}

fn default_true_bool() -> bool {
    true
}

fn default_menu_bar_visibility() -> String {
    "classic".to_string()
}

fn default_layout_schema_version() -> u32 {
    WORKBENCH_LAYOUT_SCHEMA_VERSION
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PersistedSidebarLayout {
    #[serde(default = "default_true_bool")]
    pub visible: bool,
    #[serde(default)]
    pub location: SidebarLocation,
    #[serde(default = "default_sidebar_width")]
    pub width: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_viewlet_id: Option<String>,
}

impl Default for PersistedSidebarLayout {
    fn default() -> Self {
        Self {
            visible: true,
            location: SidebarLocation::Left,
            width: default_sidebar_width(),
            active_viewlet_id: Some("workbench.view.explorer".to_string()),
        }
    }
}

impl PersistedSidebarLayout {
    pub fn default_secondary() -> Self {
        Self {
            visible: false,
            location: SidebarLocation::Right,
            width: default_secondary_sidebar_width(),
            active_viewlet_id: None,
        }
    }

    pub fn sanitize(&mut self) {
        if !self.width.is_finite() || self.width < 120.0 {
            self.width = default_sidebar_width();
        } else {
            self.width = self.width.min(2000.0);
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PersistedPanelLayout {
    #[serde(default)]
    pub visible: bool,
    #[serde(default)]
    pub location: PanelLocation,
    #[serde(default = "default_panel_height")]
    pub height: f32,
    #[serde(default = "default_panel_width")]
    pub width: f32,
    #[serde(default)]
    pub maximized: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_panel_id: Option<String>,
}

impl Default for PersistedPanelLayout {
    fn default() -> Self {
        Self {
            visible: false,
            location: PanelLocation::Bottom,
            height: default_panel_height(),
            width: default_panel_width(),
            maximized: false,
            active_panel_id: Some("workbench.panel.terminal".to_string()),
        }
    }
}

impl PersistedPanelLayout {
    pub fn sanitize(&mut self) {
        if !self.height.is_finite() || self.height < 80.0 {
            self.height = default_panel_height();
        } else {
            self.height = self.height.min(2000.0);
        }
        if !self.width.is_finite() || self.width < 160.0 {
            self.width = default_panel_width();
        } else {
            self.width = self.width.min(2000.0);
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct PersistedViewPlacement {
    pub view_id: String,
    pub container_id: String,
    #[serde(default)]
    pub order: usize,
    #[serde(default = "default_true_bool")]
    pub visible: bool,
    #[serde(default)]
    pub collapsed: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum PersistedTerminalSplitNode {
    Pane {
        terminal_id: String,
        #[serde(default)]
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        profile: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<String>,
    },
    Split {
        #[serde(default)]
        orientation: SplitOrientation,
        #[serde(default)]
        ratios: Vec<f32>,
        #[serde(default)]
        children: Vec<PersistedTerminalSplitNode>,
    },
}

impl PersistedTerminalSplitNode {
    pub fn sanitize(&mut self, max_depth: usize) {
        self.sanitize_at_depth(1, max_depth.max(1));
    }

    fn sanitize_at_depth(&mut self, cur_depth: usize, max_depth: usize) {
        if let Self::Split {
            ratios, children, ..
        } = self
        {
            if children.is_empty() {
                *self = Self::Pane {
                    terminal_id: "term-0".to_string(),
                    name: "Terminal".to_string(),
                    profile: None,
                    cwd: None,
                };
                return;
            }
            if cur_depth >= max_depth {
                let first = children.remove(0);
                *self = first;
                if let Self::Split { .. } = self {
                    *self = Self::Pane {
                        terminal_id: "term-0".to_string(),
                        name: "Terminal".to_string(),
                        profile: None,
                        cwd: None,
                    };
                }
                return;
            }
            for child in children.iter_mut() {
                child.sanitize_at_depth(cur_depth + 1, max_depth);
            }
            if children.len() == 1 {
                *self = children.remove(0);
                return;
            }
            normalize_ratios(ratios, children.len());
        }
    }
}

fn default_terminal_sidebar_width() -> f32 {
    160.0
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PersistedTerminalLayout {
    #[serde(default)]
    pub tabs: Vec<PersistedTerminalSplitNode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_tab_index: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_terminal_id: Option<String>,
    #[serde(default)]
    pub sidebar_visible: bool,
    #[serde(default = "default_terminal_sidebar_width")]
    pub sidebar_width: f32,
}

impl Default for PersistedTerminalLayout {
    fn default() -> Self {
        Self {
            tabs: Vec::new(),
            active_tab_index: None,
            active_terminal_id: None,
            sidebar_visible: false,
            sidebar_width: default_terminal_sidebar_width(),
        }
    }
}

impl PersistedTerminalLayout {
    pub fn sanitize(&mut self) {
        for tab in &mut self.tabs {
            tab.sanitize(MAX_SPLIT_TREE_DEPTH);
        }
        self.active_tab_index = if self.tabs.is_empty() {
            None
        } else {
            self.active_tab_index
                .map(|i| i.min(self.tabs.len() - 1))
                .or(Some(0))
        };
        if !self.sidebar_width.is_finite() || self.sidebar_width < 80.0 {
            self.sidebar_width = default_terminal_sidebar_width();
        } else {
            self.sidebar_width = self.sidebar_width.min(600.0);
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct PersistedAuxiliaryWindow {
    pub window_id: String,
    #[serde(default)]
    pub geometry: PersistedWindowState,
    #[serde(default)]
    pub editor_layout: PersistedSplitNode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_group_id: Option<u64>,
    #[serde(default)]
    pub always_on_top: bool,
}

impl PersistedAuxiliaryWindow {
    pub fn sanitize(&mut self) {
        self.geometry = sanitize_window_state(self.geometry.clone(), &[]);
        self.editor_layout.sanitize(MAX_SPLIT_TREE_DEPTH);
        self.active_group_id = self
            .active_group_id
            .filter(|&id| self.editor_layout.contains_group_id(id))
            .or_else(|| self.editor_layout.first_group_id());
    }
}

/// Full recursive workbench split-layout persistence model with schema versioning and
/// corrupt-JSON recovery.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PersistedWorkbenchLayout {
    #[serde(default = "default_layout_schema_version")]
    pub schema_version: u32,
    #[serde(default)]
    pub editor_layout: PersistedSplitNode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_group_id: Option<u64>,
    #[serde(default)]
    pub primary_sidebar: PersistedSidebarLayout,
    #[serde(default = "PersistedSidebarLayout::default_secondary")]
    pub secondary_sidebar: PersistedSidebarLayout,
    #[serde(default)]
    pub panel: PersistedPanelLayout,
    #[serde(default = "default_true_bool")]
    pub activity_bar_visible: bool,
    #[serde(default = "default_true_bool")]
    pub status_bar_visible: bool,
    #[serde(default = "default_true_bool")]
    pub title_bar_visible: bool,
    #[serde(default = "default_menu_bar_visibility")]
    pub menu_bar_visibility: String,
    #[serde(default)]
    pub zoom_level: f32,
    #[serde(default)]
    pub zen_mode: bool,
    #[serde(default)]
    pub centered_layout: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_theme_id: Option<String>,
    #[serde(default)]
    pub view_placements: Vec<PersistedViewPlacement>,
    #[serde(default)]
    pub terminal_layout: PersistedTerminalLayout,
    #[serde(default)]
    pub auxiliary_windows: Vec<PersistedAuxiliaryWindow>,
}

impl Default for PersistedWorkbenchLayout {
    fn default() -> Self {
        Self {
            schema_version: WORKBENCH_LAYOUT_SCHEMA_VERSION,
            editor_layout: PersistedSplitNode::default(),
            active_group_id: Some(1),
            primary_sidebar: PersistedSidebarLayout::default(),
            secondary_sidebar: PersistedSidebarLayout::default_secondary(),
            panel: PersistedPanelLayout::default(),
            activity_bar_visible: true,
            status_bar_visible: true,
            title_bar_visible: true,
            menu_bar_visibility: default_menu_bar_visibility(),
            zoom_level: 0.0,
            zen_mode: false,
            centered_layout: false,
            active_theme_id: None,
            view_placements: Vec::new(),
            terminal_layout: PersistedTerminalLayout::default(),
            auxiliary_windows: Vec::new(),
        }
    }
}

fn json_nesting_exceeds(raw: &str, max_depth: usize) -> bool {
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    for b in raw.bytes() {
        if in_string {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
            continue;
        }
        match b {
            b'"' => in_string = true,
            b'{' | b'[' => {
                depth += 1;
                if depth > max_depth {
                    return true;
                }
            }
            b'}' | b']' => {
                depth = depth.saturating_sub(1);
            }
            _ => {}
        }
    }
    false
}

impl PersistedWorkbenchLayout {
    /// Migrate a legacy flat [`PersistedWorkspaceState`] into a full [`PersistedWorkbenchLayout`].
    pub fn from_legacy_workspace_state(state: &PersistedWorkspaceState) -> Self {
        let tabs: Vec<PersistedEditorTab> = if !state.tab_states.is_empty() {
            state
                .tab_states
                .iter()
                .map(|t| PersistedEditorTab {
                    uri: t.uri.clone(),
                    cursor_line: t.cursor_line,
                    cursor_col: t.cursor_col,
                    scroll_top: t.scroll_top,
                    scroll_left: t.scroll_left,
                    ..Default::default()
                })
                .collect()
        } else {
            state
                .open_files
                .iter()
                .map(|uri| PersistedEditorTab {
                    uri: uri.clone(),
                    ..Default::default()
                })
                .collect()
        };
        let mut layout = Self {
            editor_layout: PersistedSplitNode::Leaf {
                group: PersistedEditorGroup {
                    id: 1,
                    tabs,
                    active_tab_index: state.active_tab_index,
                    locked: false,
                    preview_tab_index: None,
                },
            },
            active_group_id: Some(1),
            primary_sidebar: PersistedSidebarLayout {
                visible: state.sidebar_visible,
                width: state.sidebar_width,
                ..Default::default()
            },
            secondary_sidebar: PersistedSidebarLayout {
                visible: state.secondary_sidebar_visible,
                location: SidebarLocation::Right,
                width: state.secondary_sidebar_width,
                active_viewlet_id: None,
            },
            panel: PersistedPanelLayout {
                visible: state.panel_visible,
                location: PanelLocation::from_config_str(&state.panel_position),
                height: state.panel_height,
                width: state.panel_width,
                maximized: false,
                active_panel_id: Some("workbench.panel.terminal".to_string()),
            },
            title_bar_visible: state.title_bar_visible,
            zoom_level: state.zoom_level,
            zen_mode: state.zen_mode,
            active_theme_id: state.active_theme_id.clone(),
            ..Default::default()
        };
        layout.sanitize();
        layout
    }

    pub fn sanitize(&mut self) {
        self.schema_version = WORKBENCH_LAYOUT_SCHEMA_VERSION;
        self.editor_layout.sanitize(MAX_SPLIT_TREE_DEPTH);
        self.active_group_id = self
            .active_group_id
            .filter(|&id| self.editor_layout.contains_group_id(id))
            .or_else(|| self.editor_layout.first_group_id());
        self.primary_sidebar.sanitize();
        self.secondary_sidebar.sanitize();
        self.panel.sanitize();
        if !self.zoom_level.is_finite() {
            self.zoom_level = 0.0;
        } else {
            self.zoom_level = self.zoom_level.clamp(-8.0, 8.0);
        }
        self.terminal_layout.sanitize();
        for aux in &mut self.auxiliary_windows {
            aux.sanitize();
        }
    }

    /// Deserialize a layout JSON string, recovering cleanly to [`Self::default()`] when
    /// the payload is malformed, oversized, excessively nested, or has an unsupported schema version.
    /// Returns `(layout, recovered_from_corrupt)`.
    pub fn from_json_recovering(raw: &str) -> (Self, bool) {
        if raw.trim().is_empty()
            || raw.len() > MAX_SPLIT_LAYOUT_JSON_BYTES
            || json_nesting_exceeds(raw, MAX_SPLIT_TREE_DEPTH * 4 + 16)
        {
            return (Self::default(), true);
        }
        let Ok(val) = serde_json::from_str::<Value>(raw) else {
            return (Self::default(), true);
        };
        Self::from_value_recovering(val)
    }

    /// Deserialize a layout from a JSON [`Value`], returning `(layout, recovered_from_corrupt)`.
    pub fn from_value_recovering(val: Value) -> (Self, bool) {
        let Some(obj) = val.as_object() else {
            return (Self::default(), true);
        };
        if let Some(ver_val) = obj.get("schemaVersion") {
            let Some(ver) = ver_val.as_u64() else {
                return (Self::default(), true);
            };
            if ver == 0 || ver > u64::from(WORKBENCH_LAYOUT_SCHEMA_VERSION) {
                return (Self::default(), true);
            }
        }
        match serde_json::from_value::<Self>(val) {
            Ok(mut layout) => {
                layout.sanitize();
                (layout, false)
            }
            Err(_) => (Self::default(), true),
        }
    }

    pub fn to_json_string(&self) -> Result<String, StorageError> {
        let mut sanitized = self.clone();
        sanitized.sanitize();
        let json = serde_json::to_string(&sanitized)?;
        if json.len() > MAX_SPLIT_LAYOUT_JSON_BYTES {
            return Err(StorageError::InvalidInput(format!(
                "Workbench layout JSON exceeds maximum size of {} bytes",
                MAX_SPLIT_LAYOUT_JSON_BYTES
            )));
        }
        Ok(json)
    }
}

/// Persist a full recursive [`PersistedWorkbenchLayout`] atomically via `StorageBackend`.
pub fn save_workbench_layout(
    storage: &dyn StorageBackend,
    workspace_key: &str,
    layout: &PersistedWorkbenchLayout,
) -> Result<(), StorageError> {
    validate_workspace_key(workspace_key)?;
    let json = layout.to_json_string()?;
    let val: Value = serde_json::from_str(&json)?;
    storage.memento_update(
        MementoScope::Workspace(workspace_key.to_string()),
        WORKBENCH_LAYOUT_MEMENTO_EXT,
        WORKBENCH_LAYOUT_MEMENTO_KEY,
        Some(val),
    )
}

/// Load a persisted [`PersistedWorkbenchLayout`] (strict error if corrupt).
pub fn load_workbench_layout(
    storage: &dyn StorageBackend,
    workspace_key: &str,
) -> Result<Option<PersistedWorkbenchLayout>, StorageError> {
    validate_workspace_key(workspace_key)?;
    let Some(val) = storage.memento_get(
        MementoScope::Workspace(workspace_key.to_string()),
        WORKBENCH_LAYOUT_MEMENTO_EXT,
        WORKBENCH_LAYOUT_MEMENTO_KEY,
    )?
    else {
        return Ok(None);
    };
    let (layout, recovered) = PersistedWorkbenchLayout::from_value_recovering(val);
    if recovered {
        return Err(StorageError::InvalidInput(
            "Persisted workbench layout is corrupt or has unsupported schemaVersion".to_string(),
        ));
    }
    Ok(Some(layout))
}

/// Load a persisted [`PersistedWorkbenchLayout`], automatically falling back to legacy
/// `PersistedWorkspaceState` when absent and recovering cleanly to defaults on corrupt payloads.
/// Returns `(layout, recovered_from_corrupt)`.
pub fn load_workbench_layout_recovering(
    storage: &dyn StorageBackend,
    workspace_key: &str,
) -> Result<(PersistedWorkbenchLayout, bool), StorageError> {
    validate_workspace_key(workspace_key)?;
    match storage.memento_get(
        MementoScope::Workspace(workspace_key.to_string()),
        WORKBENCH_LAYOUT_MEMENTO_EXT,
        WORKBENCH_LAYOUT_MEMENTO_KEY,
    ) {
        Ok(Some(val)) => Ok(PersistedWorkbenchLayout::from_value_recovering(val)),
        Ok(None) => {
            if let Ok(Some(legacy)) = storage.load_workspace_state(workspace_key) {
                Ok((
                    PersistedWorkbenchLayout::from_legacy_workspace_state(&legacy),
                    false,
                ))
            } else {
                Ok((PersistedWorkbenchLayout::default(), false))
            }
        }
        Err(StorageError::Serialization(_)) => Ok((PersistedWorkbenchLayout::default(), true)),
        Err(other) => Err(other),
    }
}

/// Atomically persist [`PersistedWorkbenchLayout`] to a JSON file via temp-file + rename.
pub fn save_workbench_layout_to_file(
    path: &Path,
    layout: &PersistedWorkbenchLayout,
) -> Result<(), StorageError> {
    let json = layout.to_json_string()?;
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    let tmp_name = format!(
        ".{}.tmp.{}.{}",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("layout"),
        std::process::id(),
        uuid::Uuid::new_v4()
    );
    let tmp_path = path.with_file_name(tmp_name);
    std::fs::write(&tmp_path, json.as_bytes())?;
    if let Err(err) = std::fs::rename(&tmp_path, path) {
        if path.exists() {
            let _ = std::fs::remove_file(path);
            if let Err(err2) = std::fs::rename(&tmp_path, path) {
                let _ = std::fs::remove_file(&tmp_path);
                return Err(err2.into());
            }
        } else {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(err.into());
        }
    }
    Ok(())
}

/// Load a [`PersistedWorkbenchLayout`] from disk with corrupt-JSON recovery.
/// Returns `(layout, recovered_from_corrupt)`. Missing file returns `(default, false)`.
pub fn load_workbench_layout_from_file(path: &Path) -> (PersistedWorkbenchLayout, bool) {
    match std::fs::read_to_string(path) {
        Ok(raw) => PersistedWorkbenchLayout::from_json_recovering(&raw),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            (PersistedWorkbenchLayout::default(), false)
        }
        Err(_) => (PersistedWorkbenchLayout::default(), true),
    }
}

fn default_window_width() -> u32 {
    1280
}

fn default_window_height() -> u32 {
    800
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedWindowState {
    #[serde(default)]
    pub x: Option<i32>,
    #[serde(default)]
    pub y: Option<i32>,
    #[serde(default = "default_window_width")]
    pub width: u32,
    #[serde(default = "default_window_height")]
    pub height: u32,
    #[serde(default)]
    pub maximized: bool,
    #[serde(default)]
    pub fullscreen: bool,
}

impl Default for PersistedWindowState {
    fn default() -> Self {
        Self {
            x: None,
            y: None,
            width: default_window_width(),
            height: default_window_height(),
            maximized: false,
            fullscreen: false,
        }
    }
}

/// Parsed value of the `window.restoreWindows` setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum WindowRestoreMode {
    #[default]
    All,
    Preserve,
    Folders,
    One,
    None,
}

impl WindowRestoreMode {
    /// Parses `window.restoreWindows` from configuration, defaulting to `All`.
    pub fn from_config_str(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "preserve" => Self::Preserve,
            "folders" => Self::Folders,
            "one" => Self::One,
            "none" => Self::None,
            _ => Self::All,
        }
    }

    /// Whether saved window size/position/maximized/fullscreen state should be restored.
    pub fn should_restore_window_geometry(self) -> bool {
        !matches!(self, Self::None)
    }

    /// Whether persisted tabs/layout should be restored for this session.
    pub fn should_restore_workbench_session(self, has_workspace_root: bool) -> bool {
        match self {
            Self::None => false,
            Self::Folders => has_workspace_root,
            Self::All | Self::Preserve | Self::One => true,
        }
    }
}

/// Returns `true` if `(x, y, width, height)` overlaps at least one monitor rect `(mx, my, mw, mh)`
/// by at least 64x48 pixels (or when `monitors` is empty).
pub fn is_rect_on_any_monitor(
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    monitors: &[(i32, i32, u32, u32)],
) -> bool {
    if width == 0 || height == 0 {
        return false;
    }
    if monitors.is_empty() {
        return true;
    }
    let right = i64::from(x) + i64::from(width);
    let bottom = i64::from(y) + i64::from(height);
    monitors.iter().any(|&(mx, my, mw, mh)| {
        if mw == 0 || mh == 0 {
            return false;
        }
        let m_right = i64::from(mx) + i64::from(mw);
        let m_bottom = i64::from(my) + i64::from(mh);
        let overlap_w = right.min(m_right) - i64::from(x).max(i64::from(mx));
        let overlap_h = bottom.min(m_bottom) - i64::from(y).max(i64::from(my));
        overlap_w >= 64 && overlap_h >= 48
    })
}

/// Enforces minimum window dimensions and clears off-screen positions against `monitors`.
pub fn sanitize_window_state(
    mut state: PersistedWindowState,
    monitors: &[(i32, i32, u32, u32)],
) -> PersistedWindowState {
    state.width = state.width.max(MIN_RESTORED_WINDOW_WIDTH);
    state.height = state.height.max(MIN_RESTORED_WINDOW_HEIGHT);
    if let (Some(x), Some(y)) = (state.x, state.y) {
        if !is_rect_on_any_monitor(x, y, state.width, state.height, monitors) {
            state.x = None;
            state.y = None;
        }
    } else {
        state.x = None;
        state.y = None;
    }
    state
}

/// Persists window geometry/mode into `StorageBackend` memento storage (global + optional workspace).
pub fn save_window_state(
    storage: &dyn StorageBackend,
    workspace_key: Option<&str>,
    state: &PersistedWindowState,
) -> Result<(), StorageError> {
    let val = serde_json::to_value(state)?;
    storage.memento_update(
        MementoScope::Global,
        WINDOW_STATE_MEMENTO_EXT,
        WINDOW_STATE_MEMENTO_KEY,
        Some(val.clone()),
    )?;
    if let Some(key) = workspace_key.filter(|k| !k.trim().is_empty()) {
        storage.memento_update(
            MementoScope::Workspace(key.to_string()),
            WINDOW_STATE_MEMENTO_EXT,
            WINDOW_STATE_MEMENTO_KEY,
            Some(val),
        )?;
    }
    Ok(())
}

/// Loads persisted window geometry/mode, preferring the workspace scope when available.
pub fn load_window_state(
    storage: &dyn StorageBackend,
    workspace_key: Option<&str>,
) -> Result<Option<PersistedWindowState>, StorageError> {
    if let Some(key) = workspace_key.filter(|k| !k.trim().is_empty()) {
        if let Some(val) = storage.memento_get(
            MementoScope::Workspace(key.to_string()),
            WINDOW_STATE_MEMENTO_EXT,
            WINDOW_STATE_MEMENTO_KEY,
        )? {
            let parsed: PersistedWindowState = serde_json::from_value(val)?;
            return Ok(Some(parsed));
        }
    }
    if let Some(val) = storage.memento_get(
        MementoScope::Global,
        WINDOW_STATE_MEMENTO_EXT,
        WINDOW_STATE_MEMENTO_KEY,
    )? {
        let parsed: PersistedWindowState = serde_json::from_value(val)?;
        return Ok(Some(parsed));
    }
    Ok(None)
}

pub trait StorageBackend: Send + Sync {
    fn recent_workspaces(&self) -> Result<Vec<PathBuf>, StorageError>;
    fn add_recent_workspace(&self, path: &Path) -> Result<(), StorageError>;
    fn save_workspace_state(
        &self,
        workspace_key: &str,
        state: &PersistedWorkspaceState,
    ) -> Result<(), StorageError>;
    fn load_workspace_state(
        &self,
        workspace_key: &str,
    ) -> Result<Option<PersistedWorkspaceState>, StorageError>;
    fn memento_get(
        &self,
        scope: MementoScope,
        ext_id: &str,
        key: &str,
    ) -> Result<Option<Value>, StorageError>;
    fn memento_update(
        &self,
        scope: MementoScope,
        ext_id: &str,
        key: &str,
        value: Option<Value>,
    ) -> Result<(), StorageError>;
    fn memento_keys(&self, scope: MementoScope, ext_id: &str) -> Result<Vec<String>, StorageError>;
}

fn normalize_workspace_path(path: &Path) -> Result<PathBuf, StorageError> {
    if path.as_os_str().is_empty() {
        return Err(StorageError::InvalidInput(
            "Workspace path cannot be empty".to_string(),
        ));
    }
    Ok(strip_windows_verbatim_prefix(path.to_path_buf()))
}

fn validate_workspace_key(workspace_key: &str) -> Result<(), StorageError> {
    if workspace_key.trim().is_empty() {
        return Err(StorageError::InvalidInput(
            "Workspace key cannot be empty".to_string(),
        ));
    }
    Ok(())
}

#[derive(Debug, Default)]
struct InMemoryState {
    recent_workspaces: Vec<PathBuf>,
    workspace_states: HashMap<String, PersistedWorkspaceState>,
    memento: HashMap<(MementoScope, String), HashMap<String, Value>>,
}

#[derive(Debug, Clone)]
pub struct InMemoryStorageBackend {
    max_recent_workspaces: usize,
    inner: Arc<RwLock<InMemoryState>>,
}

impl Default for InMemoryStorageBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl InMemoryStorageBackend {
    pub fn new() -> Self {
        Self::with_max_recent_workspaces(DEFAULT_MAX_RECENT_WORKSPACES)
    }

    pub fn with_max_recent_workspaces(max_recent_workspaces: usize) -> Self {
        Self {
            max_recent_workspaces,
            inner: Arc::new(RwLock::new(InMemoryState::default())),
        }
    }

    pub fn max_recent_workspaces(&self) -> usize {
        self.max_recent_workspaces
    }
}

impl StorageBackend for InMemoryStorageBackend {
    fn recent_workspaces(&self) -> Result<Vec<PathBuf>, StorageError> {
        Ok(self.inner.read().recent_workspaces.clone())
    }

    fn add_recent_workspace(&self, path: &Path) -> Result<(), StorageError> {
        let normalized = normalize_workspace_path(path)?;
        let mut guard = self.inner.write();
        guard
            .recent_workspaces
            .retain(|existing| !paths_equivalent(existing, &normalized));
        if self.max_recent_workspaces > 0 {
            guard.recent_workspaces.insert(0, normalized);
            guard
                .recent_workspaces
                .truncate(self.max_recent_workspaces);
        }
        Ok(())
    }

    fn save_workspace_state(
        &self,
        workspace_key: &str,
        state: &PersistedWorkspaceState,
    ) -> Result<(), StorageError> {
        validate_workspace_key(workspace_key)?;
        self.inner
            .write()
            .workspace_states
            .insert(workspace_key.to_string(), state.clone());
        Ok(())
    }

    fn load_workspace_state(
        &self,
        workspace_key: &str,
    ) -> Result<Option<PersistedWorkspaceState>, StorageError> {
        validate_workspace_key(workspace_key)?;
        Ok(self
            .inner
            .read()
            .workspace_states
            .get(workspace_key)
            .cloned())
    }

    fn memento_get(
        &self,
        scope: MementoScope,
        ext_id: &str,
        key: &str,
    ) -> Result<Option<Value>, StorageError> {
        let guard = self.inner.read();
        Ok(guard
            .memento
            .get(&(scope, ext_id.to_string()))
            .and_then(|map| map.get(key))
            .cloned())
    }

    fn memento_update(
        &self,
        scope: MementoScope,
        ext_id: &str,
        key: &str,
        value: Option<Value>,
    ) -> Result<(), StorageError> {
        let mut guard = self.inner.write();
        let entry = guard
            .memento
            .entry((scope, ext_id.to_string()))
            .or_default();
        match value {
            Some(v) => {
                entry.insert(key.to_string(), v);
            }
            None => {
                entry.remove(key);
            }
        }
        Ok(())
    }

    fn memento_keys(&self, scope: MementoScope, ext_id: &str) -> Result<Vec<String>, StorageError> {
        let guard = self.inner.read();
        let mut keys: Vec<String> = guard
            .memento
            .get(&(scope, ext_id.to_string()))
            .map(|map| map.keys().cloned().collect())
            .unwrap_or_default();
        keys.sort();
        Ok(keys)
    }
}

#[cfg(feature = "desktop")]
mod sqlite_impl {
    use super::*;
    use parking_lot::Mutex;
    use rusqlite::{params, Connection, OptionalExtension};
    use std::time::{SystemTime, UNIX_EPOCH};

    pub struct SqliteStorageService {
        conn: Mutex<Connection>,
        db_path: Option<PathBuf>,
        max_recent_workspaces: usize,
    }

    impl std::fmt::Debug for SqliteStorageService {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("SqliteStorageService")
                .field("db_path", &self.db_path)
                .field("max_recent_workspaces", &self.max_recent_workspaces)
                .finish()
        }
    }

    fn map_sqlite_err(err: rusqlite::Error) -> StorageError {
        StorageError::Database(err.to_string())
    }

    fn current_unix_millis() -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0)
    }

    impl SqliteStorageService {
        pub fn open(db_path: impl AsRef<Path>) -> Result<Self, StorageError> {
            Self::open_with_max_recent(db_path, DEFAULT_MAX_RECENT_WORKSPACES)
        }

        pub fn open_with_max_recent(
            db_path: impl AsRef<Path>,
            max_recent_workspaces: usize,
        ) -> Result<Self, StorageError> {
            let path = strip_windows_verbatim_prefix(db_path.as_ref().to_path_buf());
            if path.as_os_str().is_empty() {
                return Err(StorageError::InvalidInput(
                    "SQLite database path cannot be empty".to_string(),
                ));
            }
            if path.is_dir() {
                return Err(StorageError::InvalidInput(format!(
                    "SQLite database path is a directory: {}",
                    path.display()
                )));
            }
            if let Some(parent) = path.parent() {
                if !parent.as_os_str().is_empty() {
                    std::fs::create_dir_all(parent)?;
                }
            }

            let conn = Connection::open(&path).map_err(map_sqlite_err)?;
            let service = Self {
                conn: Mutex::new(conn),
                db_path: Some(path),
                max_recent_workspaces,
            };
            service.init_schema()?;
            Ok(service)
        }

        pub fn open_in_memory() -> Result<Self, StorageError> {
            Self::open_in_memory_with_max_recent(DEFAULT_MAX_RECENT_WORKSPACES)
        }

        pub fn open_in_memory_with_max_recent(
            max_recent_workspaces: usize,
        ) -> Result<Self, StorageError> {
            let conn = Connection::open_in_memory().map_err(map_sqlite_err)?;
            let service = Self {
                conn: Mutex::new(conn),
                db_path: None,
                max_recent_workspaces,
            };
            service.init_schema()?;
            Ok(service)
        }

        pub fn db_path(&self) -> Option<&Path> {
            self.db_path.as_deref()
        }

        pub fn max_recent_workspaces(&self) -> usize {
            self.max_recent_workspaces
        }

        /// Query the active SQLite `journal_mode` pragma (e.g. `"wal"` for file-backed databases).
        pub fn journal_mode(&self) -> Result<String, StorageError> {
            let conn = self.conn.lock();
            conn.query_row("PRAGMA journal_mode;", [], |row| row.get::<_, String>(0))
                .map(|m| m.to_ascii_lowercase())
                .map_err(map_sqlite_err)
        }

        /// Query the active SQLite `busy_timeout` pragma in milliseconds.
        pub fn busy_timeout_ms(&self) -> Result<i64, StorageError> {
            let conn = self.conn.lock();
            conn.query_row("PRAGMA busy_timeout;", [], |row| row.get::<_, i64>(0))
                .map_err(map_sqlite_err)
        }

        /// Query the active SQLite `synchronous` pragma value (`1` = `NORMAL`).
        pub fn synchronous_mode(&self) -> Result<i64, StorageError> {
            let conn = self.conn.lock();
            conn.query_row("PRAGMA synchronous;", [], |row| row.get::<_, i64>(0))
                .map_err(map_sqlite_err)
        }

        /// Query whether SQLite `foreign_keys` enforcement is enabled.
        pub fn foreign_keys_enabled(&self) -> Result<bool, StorageError> {
            let conn = self.conn.lock();
            conn.query_row("PRAGMA foreign_keys;", [], |row| row.get::<_, i64>(0))
                .map(|v| v != 0)
                .map_err(map_sqlite_err)
        }

        fn init_schema(&self) -> Result<(), StorageError> {
            let conn = self.conn.lock();
            conn.busy_timeout(std::time::Duration::from_millis(u64::from(
                SQLITE_BUSY_TIMEOUT_MS,
            )))
            .map_err(map_sqlite_err)?;
            conn.execute_batch(
                "
                PRAGMA journal_mode = WAL;
                PRAGMA busy_timeout = 5000;
                PRAGMA synchronous = NORMAL;
                PRAGMA foreign_keys = ON;
                CREATE TABLE IF NOT EXISTS recent_workspaces (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    path TEXT NOT NULL UNIQUE,
                    sort_order INTEGER NOT NULL
                );
                CREATE INDEX IF NOT EXISTS idx_recent_workspaces_order
                    ON recent_workspaces(sort_order DESC, id DESC);
                CREATE TABLE IF NOT EXISTS workspace_states (
                    workspace_key TEXT PRIMARY KEY,
                    state_json TEXT NOT NULL,
                    updated_at INTEGER NOT NULL
                );
                CREATE TABLE IF NOT EXISTS memento_kv (
                    scope_kind TEXT NOT NULL,
                    scope_key TEXT NOT NULL,
                    ext_id TEXT NOT NULL,
                    key TEXT NOT NULL,
                    value_json TEXT NOT NULL,
                    PRIMARY KEY (scope_kind, scope_key, ext_id, key)
                );
                ",
            )
            .map_err(map_sqlite_err)?;
            Ok(())
        }
    }

    impl StorageBackend for SqliteStorageService {
        fn recent_workspaces(&self) -> Result<Vec<PathBuf>, StorageError> {
            let conn = self.conn.lock();
            let mut stmt = conn
                .prepare("SELECT path FROM recent_workspaces ORDER BY sort_order DESC, id DESC")
                .map_err(map_sqlite_err)?;
            let rows = stmt
                .query_map([], |row| row.get::<_, String>(0))
                .map_err(map_sqlite_err)?;
            let mut out = Vec::new();
            for row in rows {
                let path_str = row.map_err(map_sqlite_err)?;
                out.push(PathBuf::from(path_str));
            }
            Ok(out)
        }

        fn add_recent_workspace(&self, path: &Path) -> Result<(), StorageError> {
            let normalized = normalize_workspace_path(path)?;
            let path_str = normalized.to_string_lossy().into_owned();

            let mut conn = self.conn.lock();
            let tx = conn.transaction().map_err(map_sqlite_err)?;

            let mut existing_ids: Vec<(i64, String)> = Vec::new();
            {
                let mut stmt = tx
                    .prepare("SELECT id, path FROM recent_workspaces")
                    .map_err(map_sqlite_err)?;
                let rows = stmt
                    .query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)))
                    .map_err(map_sqlite_err)?;
                for row in rows {
                    existing_ids.push(row.map_err(map_sqlite_err)?);
                }
            }

            for (id, existing_path) in existing_ids {
                if paths_equivalent(Path::new(&existing_path), &normalized) {
                    tx.execute("DELETE FROM recent_workspaces WHERE id = ?1", params![id])
                        .map_err(map_sqlite_err)?;
                }
            }

            if self.max_recent_workspaces > 0 {
                let next_order: i64 = tx
                    .query_row(
                        "SELECT COALESCE(MAX(sort_order), 0) + 1 FROM recent_workspaces",
                        [],
                        |row| row.get(0),
                    )
                    .map_err(map_sqlite_err)?;

                tx.execute(
                    "INSERT INTO recent_workspaces (path, sort_order) VALUES (?1, ?2)",
                    params![path_str, next_order],
                )
                .map_err(map_sqlite_err)?;

                let limit = self.max_recent_workspaces as i64;
                tx.execute(
                    "DELETE FROM recent_workspaces
                     WHERE id NOT IN (
                         SELECT id FROM recent_workspaces
                         ORDER BY sort_order DESC, id DESC
                         LIMIT ?1
                     )",
                    params![limit],
                )
                .map_err(map_sqlite_err)?;
            } else {
                tx.execute("DELETE FROM recent_workspaces", [])
                    .map_err(map_sqlite_err)?;
            }

            tx.commit().map_err(map_sqlite_err)?;
            Ok(())
        }

        fn save_workspace_state(
            &self,
            workspace_key: &str,
            state: &PersistedWorkspaceState,
        ) -> Result<(), StorageError> {
            validate_workspace_key(workspace_key)?;
            let state_json = serde_json::to_string(state)?;
            let updated_at = current_unix_millis();
            let conn = self.conn.lock();
            conn.execute(
                "INSERT INTO workspace_states (workspace_key, state_json, updated_at)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(workspace_key) DO UPDATE SET
                     state_json = excluded.state_json,
                     updated_at = excluded.updated_at",
                params![workspace_key, state_json, updated_at],
            )
            .map_err(map_sqlite_err)?;
            Ok(())
        }

        fn load_workspace_state(
            &self,
            workspace_key: &str,
        ) -> Result<Option<PersistedWorkspaceState>, StorageError> {
            validate_workspace_key(workspace_key)?;
            let conn = self.conn.lock();
            let raw: Option<String> = conn
                .query_row(
                    "SELECT state_json FROM workspace_states WHERE workspace_key = ?1",
                    params![workspace_key],
                    |row| row.get(0),
                )
                .optional()
                .map_err(map_sqlite_err)?;

            match raw {
                Some(json_str) => Ok(Some(serde_json::from_str(&json_str)?)),
                None => Ok(None),
            }
        }

        fn memento_get(
            &self,
            scope: MementoScope,
            ext_id: &str,
            key: &str,
        ) -> Result<Option<Value>, StorageError> {
            let (scope_kind, scope_key) = scope.as_parts();
            let conn = self.conn.lock();
            let raw: Option<String> = conn
                .query_row(
                    "SELECT value_json FROM memento_kv
                     WHERE scope_kind = ?1 AND scope_key = ?2 AND ext_id = ?3 AND key = ?4",
                    params![scope_kind, scope_key, ext_id, key],
                    |row| row.get(0),
                )
                .optional()
                .map_err(map_sqlite_err)?;

            match raw {
                Some(json_str) => Ok(Some(serde_json::from_str(&json_str)?)),
                None => Ok(None),
            }
        }

        fn memento_update(
            &self,
            scope: MementoScope,
            ext_id: &str,
            key: &str,
            value: Option<Value>,
        ) -> Result<(), StorageError> {
            let (scope_kind, scope_key) = scope.as_parts();
            let conn = self.conn.lock();
            match value {
                Some(v) => {
                    let value_json = serde_json::to_string(&v)?;
                    conn.execute(
                        "INSERT INTO memento_kv (scope_kind, scope_key, ext_id, key, value_json)
                         VALUES (?1, ?2, ?3, ?4, ?5)
                         ON CONFLICT(scope_kind, scope_key, ext_id, key) DO UPDATE SET
                             value_json = excluded.value_json",
                        params![scope_kind, scope_key, ext_id, key, value_json],
                    )
                    .map_err(map_sqlite_err)?;
                }
                None => {
                    conn.execute(
                        "DELETE FROM memento_kv
                         WHERE scope_kind = ?1 AND scope_key = ?2 AND ext_id = ?3 AND key = ?4",
                        params![scope_kind, scope_key, ext_id, key],
                    )
                    .map_err(map_sqlite_err)?;
                }
            }
            Ok(())
        }

        fn memento_keys(
            &self,
            scope: MementoScope,
            ext_id: &str,
        ) -> Result<Vec<String>, StorageError> {
            let (scope_kind, scope_key) = scope.as_parts();
            let conn = self.conn.lock();
            let mut stmt = conn
                .prepare(
                    "SELECT key FROM memento_kv
                     WHERE scope_kind = ?1 AND scope_key = ?2 AND ext_id = ?3
                     ORDER BY key ASC",
                )
                .map_err(map_sqlite_err)?;
            let rows = stmt
                .query_map(params![scope_kind, scope_key, ext_id], |row| {
                    row.get::<_, String>(0)
                })
                .map_err(map_sqlite_err)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(map_sqlite_err)?);
            }
            Ok(out)
        }
    }
}

#[cfg(feature = "desktop")]
pub use sqlite_impl::SqliteStorageService;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[cfg(feature = "desktop")]
    struct TempTestDir {
        path: PathBuf,
    }

    #[cfg(feature = "desktop")]
    impl TempTestDir {
        fn new(prefix: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "rustcode_storage_{}_{}",
                prefix,
                uuid::Uuid::new_v4()
            ));
            std::fs::create_dir_all(&path).unwrap();
            Self { path }
        }
    }

    #[cfg(feature = "desktop")]
    impl Drop for TempTestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    fn exercise_backend_contract(backend: &dyn StorageBackend, max_recent: usize) {
        // 1. Recent workspaces: deduplicate, move to front, enforce limit
        assert!(backend.recent_workspaces().unwrap().is_empty());
        for i in 0..(max_recent + 2) {
            let p = PathBuf::from(format!("/ws/project_{}", i));
            backend.add_recent_workspace(&p).unwrap();
        }
        let recents = backend.recent_workspaces().unwrap();
        assert_eq!(recents.len(), max_recent);
        assert_eq!(
            recents[0],
            PathBuf::from(format!("/ws/project_{}", max_recent + 1))
        );

        // Re-adding an older workspace moves it to front without duplicating
        let target = PathBuf::from(format!("/ws/project_{}/", max_recent));
        backend.add_recent_workspace(&target).unwrap();
        let recents_after = backend.recent_workspaces().unwrap();
        assert_eq!(recents_after.len(), max_recent);
        assert!(paths_equivalent(
            &recents_after[0],
            &PathBuf::from(format!("/ws/project_{}", max_recent))
        ));

        // 2. Workspace state save & load
        assert_eq!(backend.load_workspace_state("ws-a").unwrap(), None);
        let state = PersistedWorkspaceState {
            open_files: vec![
                "file:///ws/a/src/main.rs".to_string(),
                "file:///ws/a/Cargo.toml".to_string(),
            ],
            active_tab_index: Some(1),
            tab_states: vec![
                PersistedTabState {
                    uri: "file:///ws/a/src/main.rs".to_string(),
                    cursor_line: 42,
                    cursor_col: 9,
                    scroll_top: 120.5,
                    scroll_left: 4.0,
                },
                PersistedTabState {
                    uri: "file:///ws/a/Cargo.toml".to_string(),
                    cursor_line: 3,
                    cursor_col: 0,
                    scroll_top: 0.0,
                    scroll_left: 0.0,
                },
            ],
            sidebar_visible: true,
            sidebar_width: 280.0,
            panel_visible: true,
            panel_height: 210.0,
            active_theme_id: Some("Dark+ (default dark)".to_string()),
            secondary_sidebar_visible: true,
            secondary_sidebar_width: 250.0,
            panel_position: "right".to_string(),
            panel_width: 320.0,
            title_bar_visible: true,
            zoom_level: 1.0,
            zen_mode: false,
            ..Default::default()
        };
        backend.save_workspace_state("ws-a", &state).unwrap();
        assert_eq!(
            backend.load_workspace_state("ws-a").unwrap().as_ref(),
            Some(&state)
        );

        // 3. Memento global & workspace scopes
        let ext = "publisher.sample-ext";
        let ws_scope = MementoScope::Workspace("ws-a".to_string());
        backend
            .memento_update(MementoScope::Global, ext, "nullKey", Some(Value::Null))
            .unwrap();
        backend
            .memento_update(MementoScope::Global, ext, "flag", Some(json!(true)))
            .unwrap();
        backend
            .memento_update(MementoScope::Global, ext, "count", Some(json!(42)))
            .unwrap();
        backend
            .memento_update(
                MementoScope::Global,
                ext,
                "nested",
                Some(json!({"items": [1, "two", {"three": 3}]})),
            )
            .unwrap();
        backend
            .memento_update(ws_scope.clone(), ext, "wsOnly", Some(json!("hello")))
            .unwrap();

        assert_eq!(
            backend
                .memento_get(MementoScope::Global, ext, "nullKey")
                .unwrap(),
            Some(Value::Null)
        );
        assert_eq!(
            backend
                .memento_get(MementoScope::Global, ext, "nested")
                .unwrap(),
            Some(json!({"items": [1, "two", {"three": 3}]}))
        );
        assert_eq!(
            backend.memento_get(ws_scope.clone(), ext, "flag").unwrap(),
            None
        );
        assert_eq!(
            backend.memento_get(ws_scope.clone(), ext, "wsOnly").unwrap(),
            Some(json!("hello"))
        );

        let mut global_keys = backend.memento_keys(MementoScope::Global, ext).unwrap();
        global_keys.sort();
        assert_eq!(global_keys, vec!["count", "flag", "nested", "nullKey"]);

        // Delete with None
        backend
            .memento_update(MementoScope::Global, ext, "flag", None)
            .unwrap();
        assert_eq!(
            backend
                .memento_get(MementoScope::Global, ext, "flag")
                .unwrap(),
            None
        );
        let mut keys_after_del = backend.memento_keys(MementoScope::Global, ext).unwrap();
        keys_after_del.sort();
        assert_eq!(keys_after_del, vec!["count", "nested", "nullKey"]);
    }

    #[test]
    fn test_in_memory_storage_backend() {
        let backend = InMemoryStorageBackend::with_max_recent_workspaces(5);
        exercise_backend_contract(&backend, 5);
        assert!(backend.add_recent_workspace(Path::new("")).is_err());
        assert!(backend.load_workspace_state("   ").is_err());
    }

    #[cfg(feature = "desktop")]
    #[test]
    fn test_sqlite_storage_service_roundtrip_and_reopen_persistence() {
        let tmp = TempTestDir::new("reopen");
        let db_path = tmp.path.join("nested").join("state.db");

        let state = PersistedWorkspaceState {
            open_files: vec!["file:///proj/lib.rs".to_string()],
            active_tab_index: Some(0),
            tab_states: vec![PersistedTabState {
                uri: "file:///proj/lib.rs".to_string(),
                cursor_line: 15,
                cursor_col: 7,
                scroll_top: 64.0,
                scroll_left: 0.0,
            }],
            sidebar_visible: false,
            sidebar_width: 240.0,
            panel_visible: true,
            panel_height: 180.0,
            active_theme_id: Some("Light+ (default light)".to_string()),
            secondary_sidebar_visible: true,
            secondary_sidebar_width: 260.0,
            panel_position: "left".to_string(),
            panel_width: 290.0,
            title_bar_visible: true,
            zoom_level: 2.0,
            zen_mode: false,
            ..Default::default()
        };

        {
            let svc = SqliteStorageService::open_with_max_recent(&db_path, 4).unwrap();
            exercise_backend_contract(&svc, 4);
            svc.save_workspace_state("reopen-ws", &state).unwrap();
            svc.memento_update(
                MementoScope::Global,
                "ext.reopen",
                "persisted",
                Some(json!({"ok": [1, 2, null, true]})),
            )
            .unwrap();
        }

        // Reopen same database and confirm all records survive
        let reopened = SqliteStorageService::open_with_max_recent(&db_path, 4).unwrap();
        assert_eq!(
            reopened.load_workspace_state("reopen-ws").unwrap(),
            Some(state)
        );
        assert_eq!(
            reopened
                .memento_get(MementoScope::Global, "ext.reopen", "persisted")
                .unwrap(),
            Some(json!({"ok": [1, 2, null, true]}))
        );
        assert_eq!(reopened.recent_workspaces().unwrap().len(), 4);
    }

    #[cfg(feature = "desktop")]
    #[test]
    fn test_sqlite_storage_service_corrupt_and_invalid_db_errors() {
        let tmp = TempTestDir::new("corrupt");
        let corrupt_db = tmp.path.join("corrupt.db");
        std::fs::write(&corrupt_db, b"NOT A VALID SQLITE DATABASE HEADER!!!").unwrap();

        let err = SqliteStorageService::open(&corrupt_db).unwrap_err();
        assert!(matches!(err, StorageError::Database(_)));

        // Directory path instead of file returns structured error without panicking
        let dir_err = SqliteStorageService::open(&tmp.path).unwrap_err();
        assert!(matches!(dir_err, StorageError::InvalidInput(_)));

        // Empty path returns structured error
        let empty_err = SqliteStorageService::open(Path::new("")).unwrap_err();
        assert!(matches!(empty_err, StorageError::InvalidInput(_)));
    }

    #[test]
    fn test_window_state_serialization_and_sanitization() {
        let storage = InMemoryStorageBackend::new();
        let state = PersistedWindowState {
            x: Some(120),
            y: Some(80),
            width: 1440,
            height: 900,
            maximized: true,
            fullscreen: false,
        };
        save_window_state(&storage, Some("ws-alpha"), &state).unwrap();
        assert_eq!(load_window_state(&storage, Some("ws-alpha")).unwrap(), Some(state.clone()));
        assert_eq!(load_window_state(&storage, None).unwrap(), Some(state.clone()));

        // Partial JSON deserializes missing fields from defaults.
        let partial: PersistedWindowState = serde_json::from_str(r#"{"maximized":true}"#).unwrap();
        assert_eq!(partial.width, 1280);
        assert_eq!(partial.height, 800);
        assert!(partial.maximized);
        assert!(!partial.fullscreen);
        assert_eq!(partial.x, None);

        // Monitor bounds check clears off-screen positions and enforces minimum dimensions.
        let monitors = vec![(0, 0, 1920, 1080)];
        let offscreen = PersistedWindowState {
            x: Some(4000),
            y: Some(200),
            width: 100,
            height: 50,
            maximized: false,
            fullscreen: true,
        };
        let sanitized = sanitize_window_state(offscreen, &monitors);
        assert_eq!(sanitized.width, MIN_RESTORED_WINDOW_WIDTH);
        assert_eq!(sanitized.height, MIN_RESTORED_WINDOW_HEIGHT);
        assert_eq!(sanitized.x, None);
        assert_eq!(sanitized.y, None);
        assert!(sanitized.fullscreen);

        let onscreen = sanitize_window_state(state.clone(), &monitors);
        assert_eq!(onscreen.x, Some(120));
        assert_eq!(onscreen.y, Some(80));
    }

    #[test]
    fn test_window_restore_mode_rules() {
        assert_eq!(WindowRestoreMode::from_config_str("all"), WindowRestoreMode::All);
        assert_eq!(
            WindowRestoreMode::from_config_str("preserve"),
            WindowRestoreMode::Preserve
        );
        assert_eq!(
            WindowRestoreMode::from_config_str("folders"),
            WindowRestoreMode::Folders
        );
        assert_eq!(WindowRestoreMode::from_config_str("one"), WindowRestoreMode::One);
        assert_eq!(WindowRestoreMode::from_config_str("none"), WindowRestoreMode::None);

        assert!(WindowRestoreMode::All.should_restore_window_geometry());
        assert!(!WindowRestoreMode::None.should_restore_window_geometry());
        assert!(!WindowRestoreMode::Folders.should_restore_workbench_session(false));
        assert!(WindowRestoreMode::Folders.should_restore_workbench_session(true));
        assert!(!WindowRestoreMode::None.should_restore_workbench_session(true));
    }

    #[test]
    fn test_workbench_split_layout_roundtrip_sanitize_and_recovery() {
        let storage = InMemoryStorageBackend::new();
        let layout = PersistedWorkbenchLayout {
            schema_version: WORKBENCH_LAYOUT_SCHEMA_VERSION,
            editor_layout: PersistedSplitNode::Split {
                orientation: SplitOrientation::Horizontal,
                ratios: vec![2.0, 6.0],
                children: vec![
                    PersistedSplitNode::Leaf {
                        group: PersistedEditorGroup {
                            id: 1,
                            tabs: vec![PersistedEditorTab {
                                uri: "file:///ws/src/main.rs".to_string(),
                                title: Some("main.rs".to_string()),
                                view_type: Some("text".to_string()),
                                cursor_line: 12,
                                cursor_col: 4,
                                scroll_top: 40.0,
                                scroll_left: 0.0,
                                pinned: true,
                                preview: false,
                                sticky: true,
                            }],
                            active_tab_index: Some(99),
                            locked: true,
                            preview_tab_index: None,
                        },
                    },
                    PersistedSplitNode::Split {
                        orientation: SplitOrientation::Vertical,
                        ratios: vec![1.0, 1.0],
                        children: vec![
                            PersistedSplitNode::Leaf {
                                group: PersistedEditorGroup {
                                    id: 2,
                                    tabs: vec![PersistedEditorTab {
                                        uri: "file:///ws/Cargo.toml".to_string(),
                                        preview: true,
                                        ..Default::default()
                                    }],
                                    active_tab_index: Some(0),
                                    locked: false,
                                    preview_tab_index: Some(0),
                                },
                            },
                            PersistedSplitNode::Leaf {
                                group: PersistedEditorGroup {
                                    id: 3,
                                    tabs: Vec::new(),
                                    active_tab_index: None,
                                    locked: false,
                                    preview_tab_index: None,
                                },
                            },
                        ],
                    },
                ],
            },
            active_group_id: Some(2),
            primary_sidebar: PersistedSidebarLayout {
                visible: true,
                location: SidebarLocation::Left,
                width: 280.0,
                active_viewlet_id: Some("workbench.view.extensions".to_string()),
            },
            secondary_sidebar: PersistedSidebarLayout {
                visible: true,
                location: SidebarLocation::Right,
                width: 240.0,
                active_viewlet_id: Some("workbench.view.outline".to_string()),
            },
            panel: PersistedPanelLayout {
                visible: true,
                location: PanelLocation::Bottom,
                height: 250.0,
                width: 400.0,
                maximized: false,
                active_panel_id: Some("workbench.panel.terminal".to_string()),
            },
            view_placements: vec![PersistedViewPlacement {
                view_id: "outline".to_string(),
                container_id: "workbench.panel.auxiliary".to_string(),
                order: 0,
                visible: true,
                collapsed: false,
            }],
            terminal_layout: PersistedTerminalLayout {
                tabs: vec![PersistedTerminalSplitNode::Split {
                    orientation: SplitOrientation::Horizontal,
                    ratios: vec![0.5, 0.5],
                    children: vec![
                        PersistedTerminalSplitNode::Pane {
                            terminal_id: "t1".to_string(),
                            name: "pwsh".to_string(),
                            profile: Some("PowerShell".to_string()),
                            cwd: Some("/ws".to_string()),
                        },
                        PersistedTerminalSplitNode::Pane {
                            terminal_id: "t2".to_string(),
                            name: "bash".to_string(),
                            profile: None,
                            cwd: None,
                        },
                    ],
                }],
                active_tab_index: Some(0),
                active_terminal_id: Some("t2".to_string()),
                sidebar_visible: true,
                sidebar_width: 180.0,
            },
            auxiliary_windows: vec![PersistedAuxiliaryWindow {
                window_id: "aux-1".to_string(),
                geometry: PersistedWindowState {
                    x: Some(100),
                    y: Some(100),
                    width: 900,
                    height: 600,
                    maximized: false,
                    fullscreen: false,
                },
                editor_layout: PersistedSplitNode::default(),
                active_group_id: Some(1),
                always_on_top: true,
            }],
            ..Default::default()
        };

        save_workbench_layout(&storage, "ws-split", &layout).unwrap();
        let loaded = load_workbench_layout(&storage, "ws-split")
            .unwrap()
            .expect("layout must exist");
        assert_eq!(loaded.editor_layout.group_count(), 3);
        assert_eq!(loaded.editor_layout.depth(), 3);
        assert_eq!(loaded.active_group_id, Some(2));
        if let PersistedSplitNode::Split {
            ratios, children, ..
        } = &loaded.editor_layout
        {
            assert!((ratios[0] - 0.25).abs() < 1e-5);
            assert!((ratios[1] - 0.75).abs() < 1e-5);
            if let PersistedSplitNode::Leaf { group } = &children[0] {
                assert_eq!(group.active_tab_index, Some(0));
                assert!(group.locked);
                assert!(group.tabs[0].pinned);
            } else {
                panic!("expected leaf");
            }
        } else {
            panic!("expected split");
        }
        assert_eq!(loaded.auxiliary_windows.len(), 1);
        assert_eq!(loaded.view_placements.len(), 1);
        assert_eq!(loaded.terminal_layout.tabs.len(), 1);

        let (rec_bad, was_corrupt) = PersistedWorkbenchLayout::from_json_recovering("{not json");
        assert!(was_corrupt);
        assert_eq!(rec_bad.schema_version, WORKBENCH_LAYOUT_SCHEMA_VERSION);

        let (_, future_corrupt) =
            PersistedWorkbenchLayout::from_json_recovering(r#"{"schemaVersion":999}"#);
        assert!(future_corrupt);

        storage
            .memento_update(
                MementoScope::Workspace("ws-corrupt".to_string()),
                WORKBENCH_LAYOUT_MEMENTO_EXT,
                WORKBENCH_LAYOUT_MEMENTO_KEY,
                Some(json!("corrupt-string-not-object")),
            )
            .unwrap();
        assert!(load_workbench_layout(&storage, "ws-corrupt").is_err());
        let (recovered_layout, flag) =
            load_workbench_layout_recovering(&storage, "ws-corrupt").unwrap();
        assert!(flag);
        assert_eq!(recovered_layout.editor_layout.group_count(), 1);

        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("layout.json");
        save_workbench_layout_to_file(&file, &layout).unwrap();
        let (from_file, file_corrupt) = load_workbench_layout_from_file(&file);
        assert!(!file_corrupt);
        assert_eq!(from_file.editor_layout.group_count(), 3);

        std::fs::write(&file, "{{broken").unwrap();
        let (_, broken_flag) = load_workbench_layout_from_file(&file);
        assert!(broken_flag);

        storage
            .save_workspace_state(
                "ws-legacy",
                &PersistedWorkspaceState {
                    open_files: vec!["file:///legacy.rs".to_string()],
                    active_tab_index: Some(0),
                    sidebar_visible: true,
                    sidebar_width: 300.0,
                    panel_visible: true,
                    panel_height: 200.0,
                    panel_position: "right".to_string(),
                    ..Default::default()
                },
            )
            .unwrap();
        let (migrated, mig_corrupt) =
            load_workbench_layout_recovering(&storage, "ws-legacy").unwrap();
        assert!(!mig_corrupt);
        assert_eq!(migrated.panel.location, PanelLocation::Right);
        assert_eq!(migrated.editor_layout.group_count(), 1);
    }

    #[cfg(feature = "desktop")]
    #[test]
    fn test_sqlite_storage_wal_mode_and_pragmas() {
        let tmp = tempfile::tempdir().unwrap();
        let db_path = tmp.path().join("wal_state.db");
        let svc = SqliteStorageService::open(&db_path).unwrap();
        assert_eq!(svc.journal_mode().unwrap(), "wal");
        assert_eq!(
            svc.busy_timeout_ms().unwrap(),
            i64::from(SQLITE_BUSY_TIMEOUT_MS)
        );
        assert_eq!(svc.synchronous_mode().unwrap(), 1);
        assert!(svc.foreign_keys_enabled().unwrap());

        let layout = PersistedWorkbenchLayout {
            active_theme_id: Some("Dark+".to_string()),
            zen_mode: true,
            ..Default::default()
        };
        save_workbench_layout(&svc, "ws-wal", &layout).unwrap();
        drop(svc);

        let reopened = SqliteStorageService::open(&db_path).unwrap();
        assert_eq!(reopened.journal_mode().unwrap(), "wal");
        assert_eq!(reopened.busy_timeout_ms().unwrap(), 5000);
        let loaded = load_workbench_layout(&reopened, "ws-wal").unwrap().unwrap();
        assert!(loaded.zen_mode);
        assert_eq!(loaded.active_theme_id.as_deref(), Some("Dark+"));
    }
}
