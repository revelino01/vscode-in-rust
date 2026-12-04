//! Editing, navigation and picker commands (Phase 13 M4).

use super::*;
use crate::keybindings_ui::{KeybindingRow, KeybindingsUiAction, KEYBINDINGS_URI};
use crate::navigation::NavLocation;
use rustcode_editor::{EditorView, Position};
use rustcode_platform::configuration::{strip_json_comments, ConfigurationTarget};
use rustcode_platform::keybindings::{KeyChord, ResolvedKeybinding};
use serde_json::{json, Value};

const COMMAND_CENTER_PICK: &str = "builtin:commandCenter";
const COMMAND_CENTER_ENTRIES: [(&str, &str); 8] = [
    ("Go to File", "workbench.action.quickOpen"),
    ("Show and Run Commands >", "workbench.action.showCommands"),
    ("Search for Text", "workbench.action.findInFiles"),
    ("Go to Symbol in Editor @", "workbench.action.gotoSymbol"),
    ("Go to Symbol in Workspace #", "workbench.action.showAllSymbols"),
    ("Go to Line :", "workbench.action.gotoLine"),
    ("Start Debugging", "workbench.action.debug.start"),
    ("Run Task", "workbench.action.tasks.runTask"),
];
const RECENT_EDITORS_PICK: &str = "builtin:recentEditors";
const OPEN_RECENT_PICK: &str = "builtin:openRecent";
pub(super) const COLOR_THEME_PICK: &str = "builtin:selectColorTheme";
const ICON_THEME_PICK: &str = "builtin:selectIconTheme";
const PROFILE_PICK: &str = "builtin:switchProfile";
/// Input box that receives the new chord for the command in `pending_keybinding_command`.
pub(super) const KEYBINDING_INPUT: &str = "local:keybindingChord";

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
        "workbench.action.showWelcomePage" => "Help: Welcome",
        "search.action.openInEditor" => "Search Editor: Open Results in Editor",
        "workbench.action.selectTheme" => "Preferences: Color Theme",
        "workbench.action.openGlobalKeybindings" => "Preferences: Open Keyboard Shortcuts",
        "workbench.action.selectIconTheme" => "Preferences: File Icon Theme",
        "workbench.action.debug.start" => "Debug: Start Debugging",
        "workbench.action.debug.stop" => "Debug: Stop",
        _ => return None,
    })
}

impl WorkbenchWindow {
    /// Put the current search results into a new editor, laid out like a search editor.
    pub(super) fn open_search_results_editor(&mut self) {
        let search = &self.view.search_view;
        let results = &search.results;
        let res_word = if results.total_matches == 1 {
            "result"
        } else {
            "results"
        };
        let file_word = if results.file_results.len() == 1 {
            "file"
        } else {
            "files"
        };
        let mut text = format!(
            "# Query: {}\n# {} {} - {} {}\n",
            search.query.query,
            results.total_matches,
            res_word,
            results.file_results.len(),
            file_word
        );
        for file in &results.file_results {
            text.push_str(&format!("
{}:
", file.relative_path.display()));
            for found in &file.matches {
                text.push_str(&format!(
                    "  {}: {}
",
                    found.line_number,
                    found.line_content.trim_end()
                ));
            }
        }
        self.new_untitled_file();
        if let Some(editor) = self.view.editor_area.active_editor_mut() {
            editor.insert_text(&text);
            editor.set_primary_position(Position::new(0, 0));
        }
        self.view.editor_area.sync_dirty_states();
        self.sync_document_lifecycle();
    }

    /// Show the Welcome page at startup when nothing was opened and
    /// `workbench.startupEditor` asks for it.
    pub fn show_startup_editor(&mut self) {
        let wanted = self
            .config
            .get::<String>("workbench.startupEditor")
            .is_some_and(|mode| mode.starts_with("welcomePage"));
        let nothing_open = self.view.workspace.folders().is_empty()
            && self.view.editor_area.model.groups.iter().all(|g| g.tabs.is_empty());
        if wanted && nothing_open {
            self.handle_builtin_command_effects("workbench.action.showWelcomePage");
        }
    }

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
    pub(super) fn activate_uri(&mut self, uri: &str) -> bool {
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

    pub(super) fn show_pick(&mut self, id: &str, title: &str, items: Vec<Value>) {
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
            "search.action.openInEditor" => self.open_search_results_editor(),
            "workbench.action.quickOpenWithModes" => self.open_command_center(),
            "workbench.action.closeUnmodifiedEditors" => {
                self.view.editor_area.close_saved_editors();
                self.sync_document_lifecycle();
            }
            "workbench.action.toggleEnablePreview" => {
                let enabled = !self.view.editor_area.preview_enabled;
                self.view.editor_area.preview_enabled = enabled;
                self.persist_user_setting("workbench.editor.enablePreview", json!(enabled));
            }
            "workbench.action.configureEditors" => {
                self.open_settings();
                if let Some(settings) = self
                    .view
                    .editor_area
                    .settings_views
                    .get_mut("rustcode://settings")
                {
                    settings.state.search_query = "workbench.editor".to_string();
                }
            }
            "workbench.action.showWelcomePage" => {
                let recent = self.storage_backend.recent_workspaces().unwrap_or_default();
                self.view.editor_area.open_welcome(recent);
                self.view.focused_region = FocusedRegion::Editor;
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
                self.view.prompt_overlay.watch_selection();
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
            "workbench.action.openGlobalKeybindings" => {
                let rows = self.keybinding_rows();
                self.view.editor_area.open_keybindings(rows);
                self.view.focused_region = FocusedRegion::Editor;
                self.sync_focus_context_keys();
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

    /// Bind `chord` to the command chosen in the shortcuts list, or drop the user's bindings
    /// for it when `chord` is empty, and write `keybindings.json`.
    pub(super) fn apply_keybinding(&mut self, chord: &str) {
        let Some(command) = self.pending_keybinding_command.take() else {
            return;
        };
        let chord = chord.trim();
        let parsed = KeyChord::parse(chord);
        if !chord.is_empty() && parsed.is_none() {
            self.notify_keybindings(format!("'{chord}' is not a key chord."));
            return;
        }
        if let Err(message) = self.write_user_keybinding(&command, chord) {
            self.notify_keybindings(message);
            return;
        }
        let table_open = self
            .view
            .editor_area
            .keybindings_views
            .contains_key(KEYBINDINGS_URI);
        match parsed {
            Some(parsed) => self.keybindings.register(ResolvedKeybinding {
                chord: parsed,
                command,
                args: None,
                when: None,
            }),
            None => self.notify_keybindings(format!(
                "Removed your shortcuts for {command}; restart to restore the default."
            )),
        }
        if table_open {
            let rows = self.keybinding_rows();
            if let Some(view) = self
                .view
                .editor_area
                .keybindings_views
                .get_mut(KEYBINDINGS_URI)
            {
                view.set_rows(rows);
            }
        }
    }

    fn keybinding_rows(&self) -> Vec<KeybindingRow> {
        let mut commands = self.commands.list_commands();
        commands.sort();
        let user = self.user_bound_commands();
        commands
            .into_iter()
            .map(|command| KeybindingRow {
                title: Self::format_command_palette_label(&command),
                keys: self
                    .keybindings
                    .effective_keybinding(&command)
                    .unwrap_or_default(),
                when: self
                    .keybindings
                    .when_clause(&command)
                    .unwrap_or_default(),
                source: if user.contains(&command) {
                    "User"
                } else {
                    "Default"
                },
                command,
            })
            .collect()
    }

    /// Rebind or reset the command chosen in the Keyboard Shortcuts table.
    pub(super) fn handle_keybindings_action(&mut self, action: KeybindingsUiAction) {
        match action {
            KeybindingsUiAction::Rebind(command) => {
                self.view.prompt_overlay.open_local_input_box(
                    KEYBINDING_INPUT,
                    Some(format!("Keyboard shortcut for {command}")),
                    Some("Type a chord such as ctrl+k ctrl+x; leave empty to reset".to_string()),
                    None,
                    None,
                );
                self.pending_keybinding_command = Some(command);
                self.sync_focus_context_keys();
            }
            KeybindingsUiAction::Reset(command) => {
                self.pending_keybinding_command = Some(command);
                self.apply_keybinding("");
            }
        }
    }

    /// Commands that `keybindings.json` binds.
    fn user_bound_commands(&self) -> std::collections::HashSet<String> {
        let text = self
            .user_keybindings_path
            .as_ref()
            .and_then(|path| std::fs::read_to_string(path).ok())
            .unwrap_or_default();
        serde_json::from_str::<Vec<Value>>(&strip_json_comments(&text))
            .unwrap_or_default()
            .iter()
            .filter_map(|e| e.get("command").and_then(Value::as_str).map(str::to_string))
            .collect()
    }

    fn notify_keybindings(&mut self, message: String) {
        self.view
            .notifications
            .push_builtin_info("builtin:keybindingsWrite", &message, &[]);
    }

    fn write_user_keybinding(&self, command: &str, chord: &str) -> Result<(), String> {
        let Some(path) = self.user_keybindings_path.as_ref() else {
            return Ok(());
        };
        let text = std::fs::read_to_string(path).unwrap_or_default();
        let stripped = strip_json_comments(&text);
        if stripped.trim() != text.trim() {
            return Err("keybindings.json has comments; edit it by hand.".to_string());
        }
        let mut entries: Vec<Value> = if stripped.trim().is_empty() {
            Vec::new()
        } else {
            serde_json::from_str(&stripped).map_err(|e| format!("keybindings.json: {e}"))?
        };
        entries.retain(|e| e.get("command").and_then(Value::as_str) != Some(command));
        if !chord.is_empty() {
            entries.push(json!({ "key": chord, "command": command }));
        }
        let mut output = serde_json::to_string_pretty(&entries).map_err(|e| e.to_string())?;
        output.push('\n');
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        std::fs::write(path, output).map_err(|e| format!("Cannot write keybindings.json: {e}"))
    }

    /// Show a theme while it is highlighted in the picker, without saving it.
    pub(super) fn preview_color_theme(&mut self, item: &Value) {
        let Some(name) = item.get("label").and_then(Value::as_str) else {
            return;
        };
        if self.theme.set_theme_by_name(name).is_ok() {
            self.apply_theme_to_editors();
        }
    }

    /// Escape in the theme picker returns to the configured theme.
    pub(super) fn cancel_color_theme_preview(&mut self) {
        self.last_synced_theme_key = None;
        self.sync_configuration();
    }

    fn apply_theme_to_editors(&mut self) {
        let theme = self.theme.current().clone();
        self.view.editor_area.for_each_editor_mut(|_, editor| {
            editor.set_theme(theme.clone());
        });
    }

    /// What the command center in the title bar offers.
    fn open_command_center(&mut self) {
        let items = COMMAND_CENTER_ENTRIES
            .iter()
            .map(|(label, command)| {
                let keys = self
                    .keybindings
                    .effective_keybinding(command)
                    .unwrap_or_default();
                json!({ "label": label, "description": keys, "command": command })
            })
            .collect();
        self.show_pick(COMMAND_CENTER_PICK, "Search files and commands", items);
    }

    /// Apply the choice made in one of the pickers opened above.
    pub(super) fn handle_workbench_pick(&mut self, id: &str, value: &Value) {
        let text = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_string);
        match id {
            super::notebooks::KERNEL_PICK => self.choose_notebook_kernel(value),
            COMMAND_CENTER_PICK => {
                if let Some(command) = text("command") {
                    self.handle_builtin_command_effects(&command);
                }
            }
            RECENT_EDITORS_PICK => {
                if let Some(uri) = text("uri") {
                    self.activate_uri(&uri);
                }
            }
            OPEN_RECENT_PICK => {
                if let Some(path) = text("path") {
                    self.request_open_folder(std::path::Path::new(&path));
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
    fn test_theme_preview_is_reverted_on_cancel() {
        let mut window = WorkbenchWindow::default();
        window.sync_configuration();
        let configured = window.theme.current().name.clone();
        window.preview_color_theme(&json!({ "label": "Default Light Modern" }));
        assert_eq!(window.theme.current().name, "Default Light Modern");
        window.cancel_color_theme_preview();
        assert_eq!(window.theme.current().name, configured);
    }

    #[test]
    fn test_rebinding_a_command_writes_keybindings_json() {
        let dir = std::env::temp_dir().join(format!(
            "rustcode_keys_{}",
            uuid::Uuid::new_v4().simple()
        ));
        let path = dir.join("keybindings.json");
        let mut window = WorkbenchWindow::default().with_user_keybindings_path(path.clone());
        window.pending_keybinding_command = Some("editor.action.deleteLines".to_string());
        window.apply_keybinding("ctrl+k ctrl+x");
        let written = std::fs::read_to_string(&path).unwrap();
        assert!(written.contains("ctrl+k ctrl+x"));
        assert_eq!(
            window
                .keybindings
                .lookup_keybinding("editor.action.deleteLines")
                .as_deref(),
            Some("Ctrl+K Ctrl+X")
        );

        window.pending_keybinding_command = Some("editor.action.deleteLines".to_string());
        window.apply_keybinding("");
        assert!(!std::fs::read_to_string(&path).unwrap().contains("ctrl+k"));
        let _ = std::fs::remove_dir_all(&dir);
    }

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
