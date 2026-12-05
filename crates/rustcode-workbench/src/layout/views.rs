//! Flexible view-container placement across Primary Sidebar, Secondary Sidebar, and Panel.
//!
//! Eliminates any hardcoded view-to-region restrictions so any built-in view (Explorer, Search,
//! SCM, Debug, Extensions, Testing, Remote, Outline, Timeline, Call/Type Hierarchy, Terminal,
//! Problems, Output, Debug Console, Ports) or extension-contributed view can be freely moved
//! between Primary Sidebar, Secondary Sidebar, and Panel.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Target workbench shell container where a view or view container can be hosted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum ViewLocation {
    #[default]
    PrimarySidebar,
    SecondarySidebar,
    Panel,
}

impl ViewLocation {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::PrimarySidebar => "sidebar",
            Self::SecondarySidebar => "auxiliaryBar",
            Self::Panel => "panel",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "secondary" | "secondarysidebar" | "auxiliarybar" | "auxiliary" => {
                Self::SecondarySidebar
            }
            "panel" => Self::Panel,
            _ => Self::PrimarySidebar,
        }
    }
}

/// Canonical descriptor for a placeable workbench view or view container.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewPlacementEntry {
    pub view_id: String,
    pub title: String,
    pub default_location: ViewLocation,
    pub location: ViewLocation,
    pub order: usize,
}

/// Tracks where every built-in and extension-contributed view is currently docked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewPlacementRegistry {
    entries: Vec<ViewPlacementEntry>,
    #[serde(default)]
    overrides: HashMap<String, ViewLocation>,
}

impl Default for ViewPlacementRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl ViewPlacementRegistry {
    /// Creates a registry populated with all standard VS Code built-in view containers and views.
    pub fn new() -> Self {
        let defaults: &[(&str, &str, ViewLocation)] = &[
            ("explorer", "Explorer", ViewLocation::PrimarySidebar),
            ("search", "Search", ViewLocation::PrimarySidebar),
            ("scm", "Source Control", ViewLocation::PrimarySidebar),
            ("debug", "Run and Debug", ViewLocation::PrimarySidebar),
            ("extensions", "Extensions", ViewLocation::PrimarySidebar),
            ("testing", "Testing", ViewLocation::PrimarySidebar),
            ("remote", "Remote Explorer", ViewLocation::PrimarySidebar),
            ("outline", "Outline", ViewLocation::SecondarySidebar),
            ("timeline", "Timeline", ViewLocation::PrimarySidebar),
            ("hierarchy", "Hierarchy", ViewLocation::SecondarySidebar),
            ("terminal", "Terminal", ViewLocation::Panel),
            ("problems", "Problems", ViewLocation::Panel),
            ("output", "Output", ViewLocation::Panel),
            ("debug_console", "Debug Console", ViewLocation::Panel),
            ("ports", "Ports", ViewLocation::Panel),
        ];

        let entries = defaults
            .iter()
            .enumerate()
            .map(|(idx, (id, title, loc))| ViewPlacementEntry {
                view_id: (*id).to_string(),
                title: (*title).to_string(),
                default_location: *loc,
                location: *loc,
                order: idx,
            })
            .collect();

        Self {
            entries,
            overrides: HashMap::new(),
        }
    }

    /// Normalize canonical view IDs (e.g. `"workbench.view.explorer"` -> `"explorer"`).
    pub fn normalize_view_id(view_id: &str) -> &str {
        match view_id.trim() {
            "workbench.view.explorer" => "explorer",
            "workbench.view.search" => "search",
            "workbench.view.scm" => "scm",
            "workbench.view.debug" => "debug",
            "workbench.view.extensions" => "extensions",
            "workbench.view.testing" => "testing",
            "workbench.view.remote" => "remote",
            "workbench.view.hierarchy" => "hierarchy",
            "workbench.panel.markers" => "problems",
            "workbench.panel.output" => "output",
            "workbench.panel.repl" => "debug_console",
            "workbench.panel.terminal" => "terminal",
            other => other,
        }
    }

    /// Register a contributed (or custom) view container so it can be placed and moved freely.
    pub fn register_view(
        &mut self,
        view_id: impl Into<String>,
        title: impl Into<String>,
        default_location: ViewLocation,
    ) {
        let raw_id = view_id.into();
        let norm = Self::normalize_view_id(&raw_id).to_string();
        let title_str = title.into();
        let overridden = self.overrides.get(&norm).copied();
        if let Some(existing) = self.entries.iter_mut().find(|e| e.view_id == norm) {
            existing.title = title_str;
            existing.default_location = default_location;
            if overridden.is_none() {
                existing.location = default_location;
            }
            return;
        }
        let order = self.entries.len();
        self.entries.push(ViewPlacementEntry {
            view_id: norm,
            title: title_str,
            default_location,
            location: overridden.unwrap_or(default_location),
            order,
        });
    }

    /// Move any registered or extension-contributed view to `target`.
    /// Returns `true` if the view's location changed (or was newly registered at `target`).
    pub fn move_view(&mut self, view_id: &str, target: ViewLocation) -> bool {
        let norm = Self::normalize_view_id(view_id).to_string();
        self.overrides.insert(norm.clone(), target);
        if let Some(entry) = self.entries.iter_mut().find(|e| e.view_id == norm) {
            let changed = entry.location != target;
            entry.location = target;
            return changed;
        }
        let order = self.entries.len();
        self.entries.push(ViewPlacementEntry {
            view_id: norm.clone(),
            title: norm,
            default_location: ViewLocation::PrimarySidebar,
            location: target,
            order,
        });
        true
    }

    /// Reset a single view back to its default location.
    pub fn reset_view_location(&mut self, view_id: &str) -> bool {
        let norm = Self::normalize_view_id(view_id);
        self.overrides.remove(norm);
        if let Some(entry) = self.entries.iter_mut().find(|e| e.view_id == norm) {
            let changed = entry.location != entry.default_location;
            entry.location = entry.default_location;
            return changed;
        }
        false
    }

    /// Reset every view back to its default location.
    pub fn reset_all(&mut self) {
        self.overrides.clear();
        for entry in &mut self.entries {
            entry.location = entry.default_location;
        }
    }

    /// Query the current location of a view (falls back to `PrimarySidebar` for unknown views).
    pub fn location_of(&self, view_id: &str) -> ViewLocation {
        let norm = Self::normalize_view_id(view_id);
        if let Some(&loc) = self.overrides.get(norm) {
            return loc;
        }
        self.entries
            .iter()
            .find(|e| e.view_id == norm)
            .map(|e| e.location)
            .unwrap_or(ViewLocation::PrimarySidebar)
    }

    /// List all views currently placed in `location`, sorted by order.
    pub fn views_in(&self, location: ViewLocation) -> Vec<&ViewPlacementEntry> {
        let mut out: Vec<&ViewPlacementEntry> = self
            .entries
            .iter()
            .filter(|e| e.location == location)
            .collect();
        out.sort_by_key(|e| e.order);
        out
    }

    /// All registered placement entries.
    pub fn entries(&self) -> &[ViewPlacementEntry] {
        &self.entries
    }

    /// True if a view has been moved away from its default location.
    pub fn is_moved(&self, view_id: &str) -> bool {
        let norm = Self::normalize_view_id(view_id);
        self.entries
            .iter()
            .find(|e| e.view_id == norm)
            .is_some_and(|e| e.location != e.default_location)
    }
}
