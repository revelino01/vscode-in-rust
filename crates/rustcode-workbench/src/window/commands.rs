//! Editing, navigation and picker commands (Phase 13 M4).

use super::*;
use crate::navigation::NavLocation;
use rustcode_editor::{EditorView, Position};
use rustcode_platform::configuration::{strip_json_comments, ConfigurationTarget};
use serde_json::{json, Value};

const RECENT_EDITORS_PICK: &str = "builtin:recentEditors";
const OPEN_RECENT_PICK: &str = "builtin:openRecent";
const COLOR_THEME_PICK: &str = "builtin:selectColorTheme";
const ICON_THEME_PICK: &str = "builtin:selectIconTheme";
const PROFILE_PICK: &str = "builtin:switchProfile";

/// Palette titles of the commands handled here.
pub(super) fn command_title(command_id: &str) -> Option<&'static str> {
    Some(match command_id {
        "editor.action.deleteLines" => "Delete Line",
        "editor.action.selectHighlights" => "Select All Occurrences of Find Match",
        "editor.action.smartSelect.expand" => "Expand Selection",
        "editor.action.smartSelect.shrink" => "Shrink Selection",
        "cursorUndo" => "Cursor Undo",
        "editor.action.indentLines" => "Indent Line",
        "editor.action.outdentLines" => "Outdent Line",
        "editor.action.marker.next" => "Go to Next Problem",
        "editor.action.marker.prev" => "Go to Previous Problem",
        "workbench.action.navigateBack" => "Go Back",
        "workbench.action.navigateForward" => "Go Forward",
        "workbench.action.reopenClosedEditor" => "View: Reopen Closed Editor",
        "workbench.action.nextEditor" => "View: Open Next Editor",
        "workbench.action.previousEditor" => "View: Open Previous Editor",
        "workbench.action.quickOpenPreviousRecentlyUsedEditorInGroup" => {
            "View: Quick Open Previously Used Editor"
        }
        "workbench.action.openRecent" => "File: Open Recent...",
        "workbench.action.selectTheme" => "Preferences: Color Theme",
        "workbench.action.selectIconTheme" => "Preferences: File Icon Theme",
        "workbench.action.debug.start" => "Debug: Start Debugging",
        "workbench.action.debug.stop" => "Debug: Stop",
        _ => return None,
    })
}

impl WorkbenchWindow {
    /// Record editor focus for history, reopen and recently-used lists.
    pub(super) fn observe_navigation(&mut self) {
        let model = &self.view.editor_area.model;
        let open: Vec<String> = model
            .groups
            .iter()
            .flat_map(|g| g.tabs.iter().map(|t| t.uri.clone()))
            .collect();
        let active_uri = model
            .current_group_ref()
            .active_tab()
            .map(|t| t.uri.clone());
        let active = active_uri.map(|uri| {
            let position = self
                .view
                .editor_area
                .active_editor()
                .map(EditorView::primary_position)
                .unwrap_or_else(|| Position::new(0, 0));
            NavLocation {
                uri,
                line: position.line,
                column: position.column,
            }
        });
        self.navigation.observe(active, &open);
    }

    /// Focus the tab showing `uri`, opening the file again when no tab does.
    fn activate_uri(&mut self, uri: &str) -> bool {
        let found = self
            .view
            .editor_area
            .model
            .groups
            .iter()
            .enumerate()
            .find_map(|(group, g)| {
                g.tabs
                    .iter()
                    .position(|t| t.uri == uri)
                    .map(|tab| (group, tab))
            });
        if let Some((group, tab)) = found {
            self.view.editor_area.model.focus_group_index(group);
            self.view.editor_area.model.current_group().active_tab_index = Some(tab);
            self.view.focused_region = FocusedRegion::Editor;
            return true;
        }
        if rustcode_platform::is_file_uri(uri) {
            let path = rustcode_platform::file_uri_to_path(uri);
            return self.open_path(&path, false);
        }
        false
    }

    fn open_navigation_location(&mut self, location: &NavLocation) {
        if self.activate_uri(&location.uri) {
            if let Some(editor) = self.view.editor_area.active_editor_mut() {
                editor.jump_to_position_and_unfold(Position::new(location.line, location.column));
            }
        }
    }

    fn cycle_editor(&mut self, forward: bool) {
        let tabs: Vec<(usize, usize)> = self
            .view
            .editor_area
            .model
            .groups
            .iter()
            .enumerate()
            .flat_map(|(group, g)| (0..g.tabs.len()).map(move |tab| (group, tab)))
            .collect();
        if tabs.is_empty() {
            return;
        }
        let model = &self.view.editor_area.model;
        let current = (
            model.active_group,
            model.current_group_ref().active_tab_index.unwrap_or(0),
        );
        let index = tabs.iter().position(|t| *t == current).unwrap_or(0);
        let next = if forward {
            (index + 1) % tabs.len()
        } else {
            (index + tabs.len() - 1) % tabs.len()
        };
        let (group, tab) = tabs[next];
        self.view.editor_area.model.focus_group_index(group);
        self.view.editor_area.model.current_group().active_tab_index = Some(tab);
        self.view.focused_region = FocusedRegion::Editor;
    }

    fn show_pick(&mut self, id: &str, title: &str, items: Vec<Value>) {
        self.view.prompt_overlay.open_builtin_quick_pick(
            id,
            Some(title.to_string()),
            Some(title.to_string()),
            items,
        );
        self.sync_focus_context_keys();
    }

    fn edit_active(&mut self, edit: impl FnOnce(&mut EditorView) -> bool) {
        let changed = self.view.editor_area.active_editor_mut().is_some_and(edit);
        if changed {
            self.view.editor_area.sync_dirty_states();
            self.sync_document_lifecycle();
        }
    }

    /// Set a user setting and write `settings.json`, unless writing would drop its comments.
    pub(super) fn persist_user_setting(&mut self, key: &str, value: Value) {
        if let Err(err) = self.config.update(key, value, ConfigurationTarget::User) {
            self.view
                .notifications
                .push_builtin_info("builtin:settingsWrite", &err, &[]);
            return;
        }
        self.sync_configuration();
        let Some(path) = self.user_settings_path.clone() else {
            return;
        };
        let commented = std::fs::read_to_string(&path)
            .is_ok_and(|text| strip_json_comments(&text).trim() != text.trim());
        let result = if commented {
            Err(format!(
                "{key} applies to this session only: settings.json has comments, edit it by hand."
            ))
        } else {
            self.config.save_user_settings_to_disk(&path)
        };
        if let Err(message) = result {
            self.view
                .notifications
                .push_builtin_info("builtin:settingsWrite", &message, &[]);
        }
    }

    /// Returns `true` when `command_id` is one of the commands handled here.
    pub(super) fn handle_workbench_command(&mut self, command_id: &str) -> bool {
        match command_id {
            "editor.action.deleteLines" => self.edit_active(EditorView::delete_lines),
            "editor.action.indentLines" => self.edit_active(EditorView::indent_lines),
            "editor.action.outdentLines" => self.edit_active(EditorView::outdent_selection),
            "editor.action.selectHighlights" => self.edit_active(|e| {
                e.select_highlights();
                false
            }),
            "editor.action.smartSelect.expand" => self.edit_active(|e| {
                e.expand_selection();
                false
            }),
            "editor.action.smartSelect.shrink" => self.edit_active(|e| {
                e.shrink_selection();
                false
            }),
            "cursorUndo" => self.edit_active(|e| {
                e.cursor_undo();
                false
            }),
            "editor.action.marker.next" => self.edit_active(|e| {
                e.goto_marker(true);
                false
            }),
            "editor.action.marker.prev" => self.edit_active(|e| {
                e.goto_marker(false);
                false
            }),
            "workbench.action.navigateBack" => {
                self.observe_navigation();
                if let Some(location) = self.navigation.go_back() {
                    self.open_navigation_location(&location);
                }
            }
            "workbench.action.navigateForward" => {
                self.observe_navigation();
                if let Some(location) = self.navigation.go_forward() {
                    self.open_navigation_location(&location);
                }
            }
            "workbench.action.reopenClosedEditor" => {
                self.observe_navigation();
                while let Some(uri) = self.navigation.pop_closed() {
                    if self.activate_uri(&uri) {
                        break;
                    }
                }
            }
            "workbench.action.nextEditor" => self.cycle_editor(true),
            "workbench.action.previousEditor" => self.cycle_editor(false),
            "workbench.action.quickOpenPreviousRecentlyUsedEditorInGroup" => {
                self.observe_navigation();
                let items: Vec<Value> = self
                    .navigation
                    .recently_used()
                    .iter()
                    .skip(1)
                    .map(|uri| {
                        let label = uri.rsplit('/').next().unwrap_or(uri);
                        json!({ "label": label, "description": uri, "uri": uri })
                    })
                    .collect();
                if !items.is_empty() {
                    self.show_pick(RECENT_EDITORS_PICK, "Recently Used Editors", items);
                }
            }
            "workbench.action.openRecent" => {
                let items: Vec<Value> = self
                    .storage_backend
                    .recent_workspaces()
                    .unwrap_or_default()
                    .iter()
                    .map(|path| {
                        let label = path
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_else(|| path.display().to_string());
                        json!({
                            "label": label,
                            "description": path.display().to_string(),
                            "path": path.to_string_lossy(),
                        })
                    })
                    .collect();
                if items.is_empty() {
                    self.view.notifications.push_builtin_info(
                        "builtin:noRecent",
                        "No recently opened folders.",
                        &[],
                    );
                } else {
                    self.show_pick(OPEN_RECENT_PICK, "Open Recent", items);
                }
            }
            "workbench.action.selectTheme" => {
                let items = self
                    .theme
                    .registered_theme_names()
                    .into_iter()
                    .map(|name| json!({ "label": name }))
                    .collect();
                self.show_pick(COLOR_THEME_PICK, "Select Color Theme", items);
            }
            "workbench.action.selectIconTheme" => {
                let items = vec![
                    json!({ "label": "Seti (Visual Studio Code)", "theme": "vs-seti" }),
                    json!({ "label": "None", "theme": null }),
                ];
                self.show_pick(ICON_THEME_PICK, "Select File Icon Theme", items);
            }
            "workbench.profiles.actions.switchProfile" => {
                let active = self.profile_manager.active_profile_id().to_string();
                let items = self
                    .profile_manager
                    .list_profiles()
                    .iter()
                    .map(|p| {
                        let marker = if p.id == active { "current" } else { "" };
                        json!({ "label": p.id.clone(), "description": marker })
                    })
                    .collect();
                self.show_pick(PROFILE_PICK, "Switch Profile", items);
            }
            "workbench.action.debug.start" => {
                if self.view.debug_sidebar.session.is_active {
                    self.handle_debug_toolbar_action(&DebugToolbarAction::Continue);
                } else {
                    // `start_debug_session` is async; the runtime loop drives it.
                    self.pending_debug_start = true;
                }
            }
            "workbench.action.debug.stop" => {
                self.handle_debug_toolbar_action(&DebugToolbarAction::Stop);
            }
            _ => return false,
        }
        true
    }

    /// Apply the choice made in one of the pickers opened above.
    pub(super) fn handle_workbench_pick(&mut self, id: &str, value: &Value) {
        let text = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_string);
        match id {
            RECENT_EDITORS_PICK => {
                if let Some(uri) = text("uri") {
                    self.activate_uri(&uri);
                }
            }
            OPEN_RECENT_PICK => {
                if let Some(path) = text("path") {
                    self.open_workspace(std::path::Path::new(&path));
                }
            }
            COLOR_THEME_PICK => {
                if let Some(name) = text("label") {
                    self.persist_user_setting("workbench.colorTheme", json!(name));
                }
            }
            ICON_THEME_PICK => {
                let theme = value.get("theme").cloned().unwrap_or(Value::Null);
                self.persist_user_setting("workbench.iconTheme", theme);
            }
            PROFILE_PICK => {
                if let Some(profile) = text("label") {
                    let result = self.profile_manager.switch_profile(
                        &profile,
                        &self.config,
                        Some(&self.keybindings),
                    );
                    if result.is_ok() {
                        self.sync_configuration();
                    }
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_reopen_closed_editor_cycle_and_delete_line_commands() {
        let mut window = WorkbenchWindow::default();
        window.open_file("file:///nav/a.rs", "a.rs", "a1\na2", false);
        window.observe_navigation();
        window.open_file("file:///nav/b.rs", "b.rs", "b1\nb2", false);
        window.observe_navigation();
        let active = |window: &WorkbenchWindow| {
            window
                .view
                .editor_area
                .model
                .current_group_ref()
                .active_tab()
                .map(|t| t.title.clone())
        };

        window.handle_builtin_command_effects("workbench.action.previousEditor");
        assert_eq!(active(&window).as_deref(), Some("a.rs"));
        window.handle_builtin_command_effects("workbench.action.nextEditor");
        assert_eq!(active(&window).as_deref(), Some("b.rs"));

        window.handle_builtin_command_effects("editor.action.deleteLines");
        let text = window.view.editor_area.active_editor().map(EditorView::text);
        assert_eq!(text.as_deref(), Some("b2"));

        window.handle_builtin_command_effects("workbench.action.navigateBack");
        assert_eq!(active(&window).as_deref(), Some("a.rs"));
    }
}
