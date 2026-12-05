//! Floating / Auxiliary editor window manager model.
//!
//! Tracks detached OS windows hosting editors moved out of the main workbench window,
//! supporting move-to-new-window, move-to-existing-auxiliary-window, re-attaching editors
//! back to the main window, geometry tracking, and clean lifecycle teardown for `desktop.rs`.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Unique identifier for a floating / auxiliary editor window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct AuxiliaryWindowId(pub u64);

/// Window rectangle in logical pixels for persisting/restoring auxiliary windows.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct AuxiliaryWindowBounds {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Default for AuxiliaryWindowBounds {
    fn default() -> Self {
        Self {
            x: 120.0,
            y: 120.0,
            width: 960.0,
            height: 680.0,
        }
    }
}

/// Editor tab hosted inside an auxiliary floating window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuxiliaryEditorEntry {
    pub uri: String,
    pub title: String,
    /// Original main-window editor group ID so re-attaching can restore it there.
    pub origin_group_id: usize,
    pub is_pinned: bool,
    pub cursor_line: usize,
    pub cursor_column: usize,
}

/// Descriptor and tab state of a single floating auxiliary editor window.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AuxiliaryWindowSpec {
    pub id: AuxiliaryWindowId,
    pub title: String,
    pub bounds: AuxiliaryWindowBounds,
    pub editors: Vec<AuxiliaryEditorEntry>,
    pub active_editor_index: Option<usize>,
    pub always_on_top: bool,
    pub focused: bool,
}

impl AuxiliaryWindowSpec {
    pub fn active_editor(&self) -> Option<&AuxiliaryEditorEntry> {
        self.active_editor_index.and_then(|i| self.editors.get(i))
    }

    fn refresh_title(&mut self) {
        if let Some(active) = self.active_editor() {
            self.title = format!("{} — RustCode", active.title);
        } else {
            self.title = "RustCode".to_string();
        }
    }
}

/// Pending platform/desktop action emitted by [`AuxiliaryWindowManager`] for `desktop.rs`.
#[derive(Debug, Clone, PartialEq)]
pub enum AuxiliaryWindowEvent {
    Created {
        id: AuxiliaryWindowId,
        bounds: AuxiliaryWindowBounds,
        initial_uri: String,
    },
    EditorMovedIn {
        id: AuxiliaryWindowId,
        uri: String,
    },
    EditorReattached {
        from_window: AuxiliaryWindowId,
        entry: AuxiliaryEditorEntry,
    },
    Closed {
        id: AuxiliaryWindowId,
        remaining_editors: Vec<AuxiliaryEditorEntry>,
    },
}

/// Manages all floating / auxiliary editor windows for a workbench instance.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AuxiliaryWindowManager {
    next_id: u64,
    windows: HashMap<AuxiliaryWindowId, AuxiliaryWindowSpec>,
    order: Vec<AuxiliaryWindowId>,
    #[serde(skip)]
    pending_events: Vec<AuxiliaryWindowEvent>,
}

impl AuxiliaryWindowManager {
    pub fn new() -> Self {
        Self {
            next_id: 1,
            windows: HashMap::new(),
            order: Vec::new(),
            pending_events: Vec::new(),
        }
    }

    /// Move an editor out of the main window into a brand-new floating auxiliary window.
    pub fn move_editor_to_new_window(
        &mut self,
        entry: AuxiliaryEditorEntry,
        bounds: Option<AuxiliaryWindowBounds>,
    ) -> AuxiliaryWindowId {
        // Ensure URI isn't duplicated across auxiliary windows.
        self.remove_uri_from_all(&entry.uri);

        let id = AuxiliaryWindowId(self.next_id.max(1));
        self.next_id = id.0.saturating_add(1);

        let default_bounds = AuxiliaryWindowBounds {
            x: 120.0 + ((self.order.len() % 8) as f32) * 32.0,
            y: 120.0 + ((self.order.len() % 8) as f32) * 28.0,
            ..AuxiliaryWindowBounds::default()
        };
        let resolved_bounds = bounds
            .filter(|b| {
                b.x.is_finite()
                    && b.y.is_finite()
                    && b.width.is_finite()
                    && b.height.is_finite()
                    && b.width > 0.0
                    && b.height > 0.0
            })
            .unwrap_or(default_bounds);
        let initial_uri = entry.uri.clone();
        let title = format!("{} — RustCode", entry.title);
        let spec = AuxiliaryWindowSpec {
            id,
            title,
            bounds: resolved_bounds,
            editors: vec![entry],
            active_editor_index: Some(0),
            always_on_top: false,
            focused: true,
        };
        for w in self.windows.values_mut() {
            w.focused = false;
        }
        self.windows.insert(id, spec);
        self.order.push(id);
        self.pending_events.push(AuxiliaryWindowEvent::Created {
            id,
            bounds: resolved_bounds,
            initial_uri,
        });
        id
    }

    /// Move an editor into an existing auxiliary window. Returns `false` if `window_id` does not exist.
    pub fn move_editor_to_window(
        &mut self,
        window_id: AuxiliaryWindowId,
        entry: AuxiliaryEditorEntry,
    ) -> bool {
        if !self.windows.contains_key(&window_id) {
            return false;
        }
        // Remove `entry.uri` only from OTHER auxiliary windows so moving an editor
        // already in `window_id` (including its sole editor) never destroys `window_id`.
        self.remove_uri_from_other_windows(Some(window_id), &entry.uri);
        let uri = entry.uri.clone();
        if let Some(win) = self.windows.get_mut(&window_id) {
            if let Some(existing_idx) = win.editors.iter().position(|e| e.uri == uri) {
                win.editors[existing_idx] = entry;
                win.active_editor_index = Some(existing_idx);
            } else {
                win.editors.push(entry);
                win.active_editor_index = Some(win.editors.len() - 1);
            }
            win.refresh_title();
            self.pending_events
                .push(AuxiliaryWindowEvent::EditorMovedIn { id: window_id, uri });
            true
        } else {
            false
        }
    }

    /// Detach an editor from an auxiliary window so it can be re-attached to the main workbench window.
    /// Automatically closes the auxiliary window if it becomes empty.
    pub fn attach_editor_back(
        &mut self,
        window_id: AuxiliaryWindowId,
        uri: &str,
    ) -> Option<AuxiliaryEditorEntry> {
        let mut emptied = false;
        let entry = {
            let win = self.windows.get_mut(&window_id)?;
            let idx = win.editors.iter().position(|e| e.uri == uri)?;
            let removed = win.editors.remove(idx);
            if win.editors.is_empty() {
                win.active_editor_index = None;
                emptied = true;
            } else if let Some(active) = win.active_editor_index {
                if active >= win.editors.len() {
                    win.active_editor_index = Some(win.editors.len() - 1);
                } else if active > idx {
                    win.active_editor_index = Some(active - 1);
                }
            }
            win.refresh_title();
            removed
        };

        self.pending_events
            .push(AuxiliaryWindowEvent::EditorReattached {
                from_window: window_id,
                entry: entry.clone(),
            });

        if emptied {
            self.windows.remove(&window_id);
            self.order.retain(|id| *id != window_id);
            self.pending_events.push(AuxiliaryWindowEvent::Closed {
                id: window_id,
                remaining_editors: Vec::new(),
            });
        }

        Some(entry)
    }

    /// Re-attach all editors in `window_id` back to the main window and close the auxiliary window.
    pub fn attach_all_editors_back(
        &mut self,
        window_id: AuxiliaryWindowId,
    ) -> Vec<AuxiliaryEditorEntry> {
        let Some(win) = self.windows.remove(&window_id) else {
            return Vec::new();
        };
        self.order.retain(|id| *id != window_id);
        for entry in &win.editors {
            self.pending_events
                .push(AuxiliaryWindowEvent::EditorReattached {
                    from_window: window_id,
                    entry: entry.clone(),
                });
        }
        self.pending_events.push(AuxiliaryWindowEvent::Closed {
            id: window_id,
            remaining_editors: Vec::new(),
        });
        win.editors
    }

    /// Close an auxiliary window, returning its editors (e.g. for dirty-save checks or cleanup).
    pub fn close_window(&mut self, window_id: AuxiliaryWindowId) -> Option<AuxiliaryWindowSpec> {
        let spec = self.windows.remove(&window_id)?;
        self.order.retain(|id| *id != window_id);
        self.pending_events.push(AuxiliaryWindowEvent::Closed {
            id: window_id,
            remaining_editors: spec.editors.clone(),
        });
        Some(spec)
    }

    /// Update stored OS bounds when the auxiliary window is moved or resized.
    pub fn update_bounds(
        &mut self,
        window_id: AuxiliaryWindowId,
        bounds: AuxiliaryWindowBounds,
    ) -> bool {
        if let Some(win) = self.windows.get_mut(&window_id) {
            if bounds.x.is_finite()
                && bounds.y.is_finite()
                && bounds.width.is_finite()
                && bounds.height.is_finite()
                && bounds.width > 0.0
                && bounds.height > 0.0
            {
                win.bounds = bounds;
                return true;
            }
        }
        false
    }

    /// Focus an auxiliary window (and unfocus siblings).
    pub fn focus_window(&mut self, window_id: AuxiliaryWindowId) -> bool {
        if !self.windows.contains_key(&window_id) {
            return false;
        }
        for (id, win) in &mut self.windows {
            win.focused = *id == window_id;
        }
        true
    }

    /// Find which auxiliary window currently hosts `uri`, if any.
    pub fn find_window_for_uri(&self, uri: &str) -> Option<AuxiliaryWindowId> {
        self.order.iter().copied().find(|id| {
            self.windows
                .get(id)
                .is_some_and(|w| w.editors.iter().any(|e| e.uri == uri))
        })
    }

    pub fn window(&self, id: AuxiliaryWindowId) -> Option<&AuxiliaryWindowSpec> {
        self.windows.get(&id)
    }

    pub fn windows(&self) -> Vec<&AuxiliaryWindowSpec> {
        self.order
            .iter()
            .filter_map(|id| self.windows.get(id))
            .collect()
    }

    pub fn window_count(&self) -> usize {
        self.windows.len()
    }

    pub fn drain_events(&mut self) -> Vec<AuxiliaryWindowEvent> {
        std::mem::take(&mut self.pending_events)
    }

    fn remove_uri_from_all(&mut self, uri: &str) {
        self.remove_uri_from_other_windows(None, uri);
    }

    fn remove_uri_from_other_windows(
        &mut self,
        preserve_window: Option<AuxiliaryWindowId>,
        uri: &str,
    ) {
        let mut empty_ids = Vec::new();
        for (&id, win) in &mut self.windows {
            if preserve_window == Some(id) {
                continue;
            }
            if let Some(idx) = win.editors.iter().position(|e| e.uri == uri) {
                win.editors.remove(idx);
                if win.editors.is_empty() {
                    win.active_editor_index = None;
                    empty_ids.push(id);
                } else if let Some(active) = win.active_editor_index {
                    if active >= win.editors.len() {
                        win.active_editor_index = Some(win.editors.len() - 1);
                    } else if active > idx {
                        win.active_editor_index = Some(active - 1);
                    }
                }
                win.refresh_title();
            }
        }
        for id in empty_ids {
            self.windows.remove(&id);
            self.order.retain(|wid| *wid != id);
            self.pending_events.push(AuxiliaryWindowEvent::Closed {
                id,
                remaining_editors: Vec::new(),
            });
        }
    }
}
