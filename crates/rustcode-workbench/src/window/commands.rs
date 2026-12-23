//! Editing, navigation and picker commands (Phase 13 M4).

use super::*;
use crate::keybindings_ui::{KeybindingRow, KeybindingsUiAction, KEYBINDINGS_URI};
use crate::navigation::NavLocation;
use rustcode_editor::{EditorView, Position, Range, RangeEdit};
use rustcode_platform::configuration::{strip_json_comments, ConfigurationTarget};
use rustcode_platform::keybindings::{KeyChord, KeybindingService, ResolvedKeybinding};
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
pub(super) const RECENT_EDITORS_PICK: &str = "builtin:recentEditors";
const OPEN_RECENT_PICK: &str = "builtin:openRecent";
pub(super) const COLOR_THEME_PICK: &str = "builtin:selectColorTheme";
const ICON_THEME_PICK: &str = "builtin:selectIconTheme";
const PRODUCT_ICON_THEME_PICK: &str = "builtin:selectProductIconTheme";
const PROFILE_PICK: &str = "builtin:switchProfile";
/// Input box that receives the new chord for the command in `pending_keybinding_command`.
pub(super) const KEYBINDING_INPUT: &str = "local:keybindingChord";

/// Palette titles of the commands handled here.
pub(super) fn command_title(command_id: &str) -> Option<&'static str> {
    Some(match command_id {
        "editor.action.deleteLines" => "Delete Line",
        "editor.action.copyLinesDownAction" => "Copy Line Down",
        "editor.action.copyLinesUpAction" => "Copy Line Up",
        "editor.action.moveLinesUpAction" => "Move Line Up",
        "editor.action.moveLinesDownAction" => "Move Line Down",
        "editor.action.addCommentLine" => "Add Line Comment",
        "editor.action.removeCommentLine" => "Remove Line Comment",
        "editor.action.undo" => "Undo",
        "editor.action.redo" => "Redo",
        "editor.action.goToReferences" => "Go to References",
        "editor.action.peekDefinition" => "Peek Definition",
        "editor.action.selectHighlights" => "Select All Occurrences of Find Match",
        "editor.action.smartSelect.expand" => "Expand Selection",
        "editor.action.smartSelect.shrink" => "Shrink Selection",
        "cursorUndo" => "Cursor Undo",
        "editor.action.indentLines" => "Indent Line",
        "editor.action.outdentLines" => "Outdent Line",
        "editor.action.marker.next" => "Go to Next Problem",
        "editor.action.marker.prev" => "Go to Previous Problem",
        "editor.action.marker.nextInFiles" => "Go to Next Problem in Files (Error, Warning, Info)",
        "editor.action.marker.prevInFiles" => "Go to Previous Problem in Files (Error, Warning, Info)",
        "workbench.action.toggleSidebarVisibility" => "View: Toggle Primary Side Bar Visibility",
        "workbench.action.focusSideBar" => "View: Focus Primary Side Bar",
        "renameFile" => "File: Rename",
        "deleteFile" => "File: Delete",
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
        "workbench.action.selectProductIconTheme" => "Preferences: Product Icon Theme",
        "markdown.showPreview" => "Markdown: Open Preview",
        "markdown.showPreviewToSide" => "Markdown: Open Preview to the Side",
        "workbench.action.debug.start" => "Debug: Start Debugging",
        "workbench.action.debug.continue" | "debug.continue" => "Debug: Continue",
        "workbench.action.debug.stepOver" | "debug.stepOver" => "Debug: Step Over",
        "workbench.action.debug.stepInto" | "debug.stepInto" => "Debug: Step Into",
        "workbench.action.debug.stepOut" | "debug.stepOut" => "Debug: Step Out",
        "workbench.action.debug.pause" | "debug.pause" => "Debug: Pause",
        "workbench.action.debug.restart" | "debug.restart" => "Debug: Restart",
        "workbench.action.debug.stop" => "Debug: Stop",
        _ => {
            return super::phase4_editor::phase4_command_title(command_id)
                .or_else(|| super::phase5_workbench::phase5_command_title(command_id))
                .or_else(|| super::phase6_dev_git::phase6_command_title(command_id))
                .or_else(|| super::parity_commands::parity_command_title(command_id));
        }
    })
}

impl WorkbenchWindow {
    /// Put the current search results into a live `.code-search` Search Editor tab.
    pub(super) fn open_search_results_editor(&mut self) {
        self.open_live_search_editor(false);
    }

    /// Show the Welcome page at startup when nothing was opened and
    /// `workbench.startupEditor` asks for it.
    pub fn show_startup_editor(&mut self) {
        let wanted = crate::welcome::startup_editor_shows_welcome(
            self.config.get_value("workbench.startupEditor").as_ref(),
        );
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

    pub(super) fn open_navigation_location(&mut self, location: &NavLocation) {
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

    pub(super) fn edit_active(&mut self, edit: impl FnOnce(&mut EditorView) -> bool) {
        let changed = self.view.editor_area.active_editor_mut().is_some_and(edit);
        if changed {
            self.record_active_edit_location();
            self.view.editor_area.sync_dirty_states();
            self.sync_document_lifecycle();
        }
    }

    /// Set a user setting and persist it to `settings.json` while preserving JSONC comments.
    pub(super) fn persist_user_setting(&mut self, key: &str, value: Value) {
        if let Err(err) = self.config.update(key, value.clone(), ConfigurationTarget::User) {
            self.view
                .notifications
                .push_builtin_info("builtin:settingsWrite", &err, &[]);
            return;
        }
        self.sync_configuration();
        let Some(path) = self.user_settings_path.clone() else {
            return;
        };
        if let Err(message) = self.config.save_setting_to_disk(&path, key, Some(&value)) {
            self.view
                .notifications
                .push_builtin_info("builtin:settingsWrite", &message, &[]);
        }
    }

    /// Jump to the next/previous problem across ALL files in `problems_panel` (and active editor),
    /// matching VS Code's `F8` (`editor.action.marker.nextInFiles`) / `Shift+F8` (`prevInFiles`).
    pub(super) fn goto_marker_in_files(&mut self, forward: bool) -> bool {
        let mut entries: Vec<(String, usize, usize)> = Vec::new();
        for (uri, diags) in &self.view.problems_panel.files {
            for d in diags {
                entries.push((uri.clone(), d.range.start.line, d.range.start.column));
            }
        }
        let active_uri = self
            .view
            .editor_area
            .model
            .current_group_ref()
            .active_tab()
            .map(|t| t.uri.clone());
        if let (Some(uri), Some(ed)) = (&active_uri, self.view.editor_area.active_editor()) {
            if !self.view.problems_panel.files.contains_key(uri) {
                for d in &ed.diagnostics {
                    entries.push((uri.clone(), d.range.start.line, d.range.start.column));
                }
            }
        }
        if entries.is_empty() {
            return false;
        }
        entries.sort();
        entries.dedup();

        let current_pos = self
            .view
            .editor_area
            .active_editor()
            .map(EditorView::primary_position)
            .unwrap_or_else(|| Position::new(0, 0));

        let target = if let Some(cur_uri) = active_uri {
            let cursor_key = (cur_uri, current_pos.line, current_pos.column);
            if forward {
                entries
                    .iter()
                    .find(|item| *item > &cursor_key)
                    .or_else(|| entries.first())
            } else {
                entries
                    .iter()
                    .rev()
                    .find(|item| *item < &cursor_key)
                    .or_else(|| entries.last())
            }
        } else if forward {
            entries.first()
        } else {
            entries.last()
        };

        let Some((uri, line, col)) = target.cloned() else {
            return false;
        };

        let opened = if self.activate_uri(&uri) {
            true
        } else {
            let path = rustcode_platform::file_uri_to_path(&uri);
            let title = path
                .file_name()
                .and_then(|n| n.to_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("untitled");
            self.open_decoded_file(&uri, title, &path, false);
            true
        };
        if !opened {
            return false;
        }
        if let Some(ed) = self.view.editor_area.active_editor_mut() {
            if let Some(diags) = self.view.problems_panel.files.get(&uri) {
                ed.set_diagnostics(diags.clone());
            }
            ed.jump_to_position_and_unfold(Position::new(line, col));
        }
        self.view
            .editor_area
            .sync_breadcrumbs(Some(&self.view.workspace));
        self.view.focused_region = FocusedRegion::Editor;
        self.sync_focus_context_keys();
        true
    }

    /// Returns `true` when `command_id` is one of the commands handled here.
    pub(super) fn handle_workbench_command(&mut self, command_id: &str) -> bool {
        match command_id {
            "editor.action.deleteLines" => self.edit_active(EditorView::delete_lines),
            "editor.action.copyLinesDownAction" => self.edit_active(EditorView::duplicate_lines_down),
            "editor.action.copyLinesUpAction" => self.edit_active(EditorView::duplicate_lines_up),
            "editor.action.moveLinesUpAction" => self.edit_active(EditorView::move_lines_up),
            "editor.action.moveLinesDownAction" => self.edit_active(EditorView::move_lines_down),
            "editor.action.addCommentLine" => self.edit_active(add_line_comment_to_editor),
            "editor.action.removeCommentLine" => self.edit_active(remove_line_comment_from_editor),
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
            "editor.action.marker.nextInFiles" => {
                self.goto_marker_in_files(true);
            }
            "editor.action.marker.prevInFiles" => {
                self.goto_marker_in_files(false);
            }
            "workbench.action.focusSideBar" => {
                self.view.layout.mutate(|l| l.sidebar_visible = true);
                self.view.focused_region = FocusedRegion::Sidebar;
                self.sync_focus_context_keys();
            }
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
                if let Some(reopened) = self.view.editor_area.reopen_closed_editor() {
                    if self.view.editor_area.any_editor_for_uri(&reopened.uri).is_none()
                        && rustcode_platform::is_file_uri(&reopened.uri)
                    {
                        let p = rustcode_platform::file_uri_to_path(&reopened.uri);
                        let _ = self.open_path(&p, false);
                    }
                    self.view.focused_region = FocusedRegion::Editor;
                    self.sync_document_lifecycle();
                    self.sync_live_status_bar_items();
                } else {
                    while let Some(uri) = self.navigation.pop_closed() {
                        if self.activate_uri(&uri) {
                            break;
                        }
                    }
                }
            }
            "workbench.action.nextEditor" => self.cycle_editor(true),
            "workbench.action.previousEditor" => self.cycle_editor(false),
            "workbench.action.quickOpenPreviousRecentlyUsedEditorInGroup" => {
                self.open_mru_editor_picker_in_group(false);
            }
            "search.action.openInEditor" => self.open_search_results_editor(),
            "workbench.action.quickOpenWithModes" => self.open_command_center(),
            "workbench.action.closeUnmodifiedEditors" => {
                let group_id = self.active_tab_context_target.as_ref().map(|t| t.group_id);
                self.close_saved_editors_in_group(group_id);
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
                let recent = self.visible_recent_workspaces();
                self.view.editor_area.open_welcome(recent);
                let resolved_theme = self.theme.resolved_theme_for_config(&self.config);
                if let Some(welcome) = self
                    .view
                    .editor_area
                    .welcome_views
                    .get_mut(crate::welcome::WELCOME_URI)
                {
                    welcome.set_theme(resolved_theme);
                    welcome.bind_configuration(self.config.clone(), self.user_settings_path.clone());
                    welcome.bind_storage(Arc::clone(&self.storage_backend));
                    if !self.contributed_walkthroughs.is_empty() {
                        welcome.set_contributed_walkthroughs(self.contributed_walkthroughs.clone());
                    }
                }
                self.view.focused_region = FocusedRegion::Editor;
            }
            "workbench.action.openRecent" => {
                let items: Vec<Value> = self
                    .visible_recent_workspaces()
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
                let names = self.theme.registered_theme_names();
                let current = self.theme.current().name.clone();
                let current_index = names.iter().position(|name| *name == current);
                let items = names.into_iter().map(|name| json!({ "label": name })).collect();
                self.show_pick(COLOR_THEME_PICK, "Select Color Theme", items);
                if let Some(index) = current_index {
                    self.view.prompt_overlay.set_quick_pick_active_item(index);
                }
                self.view.prompt_overlay.watch_selection();
            }
            "workbench.action.selectIconTheme" => {
                let mut items: Vec<Value> = self
                    .theme
                    .registered_icon_themes()
                    .into_iter()
                    .map(|t| {
                        let label = if t.label.trim().is_empty() {
                            t.id.clone()
                        } else {
                            t.label.clone()
                        };
                        json!({ "label": label, "description": t.id, "theme": t.id })
                    })
                    .collect();
                items.push(json!({ "label": "None", "description": "Disable file icons", "theme": null }));
                self.show_pick(ICON_THEME_PICK, "Select File Icon Theme", items);
            }
            "workbench.action.selectProductIconTheme" => {
                let mut items = vec![json!({
                    "label": "Default",
                    "description": "Built-in Codicons",
                    "theme": "Default"
                })];
                for t in self.theme.registered_product_icon_themes() {
                    if t.id.eq_ignore_ascii_case("Default") {
                        continue;
                    }
                    let label = if t.label.trim().is_empty() {
                        t.id.clone()
                    } else {
                        t.label.clone()
                    };
                    items.push(json!({ "label": label, "description": t.id, "theme": t.id }));
                }
                self.show_pick(PRODUCT_ICON_THEME_PICK, "Select Product Icon Theme", items);
            }
            "markdown.showPreview" | "markdown.showPreviewToSide" => {
                self.open_active_markdown_preview(command_id == "markdown.showPreviewToSide");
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
                if let Some(kb_view) = self
                    .view
                    .editor_area
                    .keybindings_views
                    .get_mut(KEYBINDINGS_URI)
                {
                    kb_view.set_keybindings_path(self.user_keybindings_path.clone());
                }
                self.view.focused_region = FocusedRegion::Editor;
                self.sync_focus_context_keys();
            }
            "workbench.action.debug.start" => {
                if self.view.debug_sidebar.session.is_active {
                    self.handle_debug_toolbar_action(&DebugToolbarAction::Continue);
                } else if self.prompt_if_debugging_not_configured(false) {
                } else {
                    // `start_debug_session` is async; the runtime loop drives it.
                    self.pending_debug_no_debug = false;
                    self.pending_debug_start = true;
                }
            }
            "workbench.action.debug.continue" | "debug.continue" => {
                if self.view.debug_sidebar.session.is_active {
                    self.handle_debug_toolbar_action(&DebugToolbarAction::Continue);
                } else if self.prompt_if_debugging_not_configured(false) {
                } else {
                    self.pending_debug_no_debug = false;
                    self.pending_debug_start = true;
                }
            }
            "workbench.action.debug.stepOver" | "debug.stepOver" => {
                self.handle_debug_toolbar_action(&DebugToolbarAction::StepOver);
            }
            "workbench.action.debug.stepInto" | "debug.stepInto" => {
                self.handle_debug_toolbar_action(&DebugToolbarAction::StepInto);
            }
            "workbench.action.debug.stepOut" | "debug.stepOut" => {
                self.handle_debug_toolbar_action(&DebugToolbarAction::StepOut);
            }
            "workbench.action.debug.pause" | "debug.pause" => {
                self.handle_debug_toolbar_action(&DebugToolbarAction::Pause);
            }
            "workbench.action.debug.restart" | "debug.restart" => {
                self.handle_debug_toolbar_action(&DebugToolbarAction::Restart);
            }
            "workbench.action.debug.stop" => {
                self.handle_debug_toolbar_action(&DebugToolbarAction::Stop);
            }
            _ => {
                return self.handle_phase4_editor_command(command_id)
                    || self.handle_phase5_command(command_id)
                    || self.handle_phase6_command(command_id)
                    || self.handle_parity_command(command_id);
            }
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

    pub(super) fn keybinding_rows(&self) -> Vec<KeybindingRow> {
        let mut commands = self.commands.list_commands();
        commands.sort();
        let user = self.user_bound_commands();
        commands
            .into_iter()
            .map(|command| {
                let bound = self.keybindings.effective_keybinding(&command);
                // Keys the editor handles itself (Ctrl+End, Ctrl+Left, ...) still show here.
                let builtin = bound
                    .is_none()
                    .then(|| builtin_editor_key(&command))
                    .flatten()
                    .and_then(KeyChord::parse)
                    .map(|chord| chord.to_display_string());
                (command, bound, builtin)
            })
            .map(|(command, bound, builtin)| KeybindingRow {
                title: Self::format_command_palette_label(&command),
                when: if builtin.is_some() {
                    "editorTextFocus".to_string()
                } else {
                    self.keybindings
                        .when_clause(&command)
                        .unwrap_or_default()
                },
                keys: bound.or(builtin).unwrap_or_default(),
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
        KeybindingService::save_user_keybinding_to_disk(path, command, chord)
            .map_err(|e| format!("Cannot write keybindings.json: {e}"))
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

    fn open_active_markdown_preview(&mut self, to_side: bool) {
        let Some((src_uri, src_title, markdown, base_dir)) = self
            .view
            .editor_area
            .model
            .current_group_ref()
            .active_tab()
            .and_then(|tab| {
                let editor = self.view.editor_area.active_editor()?;
                let text = editor.buffer.read().to_string();
                let base_dir = editor
                    .document
                    .as_ref()
                    .and_then(|d| d.read().path.clone())
                    .and_then(|p| p.parent().map(std::path::PathBuf::from));
                Some((tab.uri.clone(), tab.title.clone(), text, base_dir))
            })
        else {
            return;
        };
        if to_side {
            self.view
                .editor_area
                .split_active_group(crate::editor_area::SplitDirection::Horizontal);
        }
        let preview_uri = format!(
            "{}{}",
            crate::markdown_preview::MARKDOWN_PREVIEW_SCHEME,
            src_uri
        );
        let preview_title = format!("Preview {}", src_title);
        let theme = self.theme.resolved_theme_for_config(&self.config);
        self.view.editor_area.open_markdown_preview(
            &preview_uri,
            &preview_title,
            &markdown,
            base_dir,
            Some(theme),
            false,
        );
    }

    fn apply_theme_to_editors(&mut self) {
        let theme = self.theme.resolved_theme_for_config(&self.config);
        self.view.editor_area.set_theme_on_all_views(&theme);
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
            super::open_with::OPEN_WITH_PICK => self.apply_open_with_pick(value),
            super::menu_commands::NEW_WINDOW_PROFILE_PICK => {
                self.apply_new_window_profile_pick(value)
            }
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
            PRODUCT_ICON_THEME_PICK => {
                let theme = value
                    .get("theme")
                    .cloned()
                    .unwrap_or_else(|| json!("Default"));
                self.persist_user_setting("workbench.productIconTheme", theme);
            }
            PROFILE_PICK => {
                if let Some(profile) = text("label") {
                    if let Err(err) = self.switch_profile_by_id(&profile) {
                        self.view.notifications.push_builtin_info(
                            "builtin:switchProfileError",
                            &format!("Failed to switch profile '{profile}': {err}"),
                            &[],
                        );
                    }
                }
            }
            _ => {}
        }
    }

    /// Perform a full M8.1 profile switch: snapshot outgoing state, reload disk edits,
    /// apply user-layer settings & keybindings (preserving built-in/extension defaults),
    /// apply `ProfileExtensionDelta`, sync `globalState`, `snippets/`, `tasks.json`, and
    /// persist per-window & workspace-URI profile bindings.
    pub fn switch_profile_by_id(
        &mut self,
        profile_id: &str,
    ) -> Result<rustcode_platform::profiles::ProfileSwitchOutcome, String> {
        let installer_opt = self.view.extensions_view.installer.clone();
        let installed_state: Option<Vec<(String, bool)>> = installer_opt.as_ref().map(|inst| {
            inst.list_installed()
                .into_iter()
                .map(|ext| {
                    let id = ext.id();
                    let enabled = inst.is_enabled(&id);
                    (id, enabled)
                })
                .collect()
        });
        let outcome = self.profile_manager.switch_profile_full(
            profile_id,
            &self.config,
            Some(&self.keybindings),
            installed_state.as_deref(),
            Some(&mut self.profile_global_state),
            Some(self.storage_backend.as_ref()),
        )?;

        if let Some(installer) = installer_opt {
            for id in &outcome.extension_delta.to_enable {
                if installer.set_enabled(id, true).is_ok() {
                    self.register_extension_contributions_by_id(id);
                    self.sync_open_extension_detail_state(id);
                }
            }
            for id in &outcome.extension_delta.to_disable {
                if installer.set_enabled(id, false).is_ok() {
                    self.extension_disposables.remove(&id.to_ascii_lowercase());
                    self.queue_extension_deactivation(id.clone());
                    self.sync_open_extension_detail_state(id);
                }
            }
            if self.background_marketplace {
                for entry in &outcome.extension_delta.pending_installs {
                    if let Some((ns, name)) = entry.id.split_once('.') {
                        self.request_extension_install(ns, name, entry.version.as_deref(), false);
                    }
                }
            }
            self.view.extensions_view.refresh_installed();
            self.hydrate_installed_extension_icons();
        }

        // Sync profile snippets into the live snippet registry and user snippets dir (if configured).
        let mut next_snippets = rustcode_editor::SnippetRegistry::with_builtins();
        let user_dir = self
            .user_settings_path
            .as_deref()
            .and_then(std::path::Path::parent)
            .map(std::path::Path::to_path_buf);
        let snippets_dir = user_dir.as_ref().map(|d| d.join("snippets"));
        if let Some(ref sdir) = snippets_dir {
            let _ = std::fs::create_dir_all(sdir);
        }
        for (raw_name, contents) in &outcome.snapshot.snippets {
            let Ok(safe_name) = rustcode_platform::profiles::validate_snippet_filename(raw_name)
            else {
                continue;
            };
            if let Some(ref sdir) = snippets_dir {
                let _ = std::fs::write(sdir.join(&safe_name), contents.as_bytes());
            }
            let p = std::path::Path::new(&safe_name);
            if p.extension().and_then(|e| e.to_str()) == Some("json") {
                if let Some(lang) = p.file_stem().and_then(|s| s.to_str()) {
                    let _ = next_snippets.load_vscode_json(lang, contents);
                }
            }
        }
        self.view.editor_area.snippet_registry = next_snippets;

        // Sync profile tasks.json into live user_tasks cache and user dir (if configured).
        if let Some(tasks_doc) = &outcome.snapshot.tasks {
            self.user_tasks = tasks_doc
                .get("tasks")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            if let Some(ref udir) = user_dir {
                if let Ok(raw) = serde_json::to_string_pretty(tasks_doc) {
                    let _ = std::fs::write(udir.join("tasks.json"), raw.as_bytes());
                }
            }
        } else {
            self.user_tasks.clear();
        }

        // Persist per-window and workspace-URI profile bindings.
        let win_key = self.window_profile_key.clone();
        let _ = self.profile_manager.set_window_profile(&win_key, profile_id);
        if let Some(root) = self.view.workspace.folders().first() {
            let ws_uri = rustcode_platform::path_to_file_uri(&root.path);
            let _ = self
                .profile_manager
                .bind_workspace_uri_to_profile(profile_id, &ws_uri);
        }
        let _ = self.profile_manager.save_to_disk();
        self.sync_configuration();
        Ok(outcome)
    }
}

fn editor_comment_config(editor: &EditorView) -> rustcode_editor::CommentConfig {
    if let Some(cfg) = editor
        .language_config
        .as_ref()
        .and_then(|lc| lc.to_comment_config())
    {
        return cfg;
    }
    let lang = editor
        .document
        .as_ref()
        .map(|d| d.read().language_id.clone())
        .unwrap_or_default();
    rustcode_editor::view::comment_config_for_language(&lang)
}

fn selected_line_bounds(editor: &EditorView) -> (usize, usize) {
    let sel = editor.cursor_state.primary();
    let start = sel.start();
    let end = sel.end();
    let end_line = if end.line > start.line && end.column == 0 {
        end.line - 1
    } else {
        end.line
    };
    (start.line, end_line)
}

/// `editor.action.addCommentLine` (`Ctrl+K Ctrl+C` / `Cmd+K Cmd+C`): always adds comments
/// to selected lines without uncommenting already-commented lines.
fn add_line_comment_to_editor(editor: &mut EditorView) -> bool {
    let (start_line, end_line) = selected_line_bounds(editor);
    let cfg = editor_comment_config(editor);
    let edits: Vec<RangeEdit> = {
        let buf = editor.buffer.read();
        let line_count = buf.line_count();
        if line_count == 0 || start_line >= line_count {
            return false;
        }
        let clamped_end = end_line.min(line_count - 1).max(start_line);
        let lines: Vec<(usize, String)> = (start_line..=clamped_end)
            .map(|l| (l, buf.get_line_content(l).unwrap_or_default()))
            .collect();
        let non_empty: Vec<&(usize, String)> = lines
            .iter()
            .filter(|(_, s)| !s.trim().is_empty())
            .collect();

        if let Some(prefix) = &cfg.line_comment {
            if non_empty.is_empty() {
                let (line_idx, content) = &lines[0];
                let col: usize = content.chars().map(char::len_utf16).sum();
                let pos = Position::new(*line_idx, col);
                vec![RangeEdit::new(Range::new(pos, pos), format!("{prefix} "))]
            } else {
                let common_indent_bytes = non_empty
                    .iter()
                    .map(|(_, s)| s.bytes().take_while(|&b| b == b' ' || b == b'\t').count())
                    .min()
                    .unwrap_or(0);
                non_empty
                    .iter()
                    .map(|(line_idx, content)| {
                        let col: usize = content[..common_indent_bytes]
                            .chars()
                            .map(char::len_utf16)
                            .sum();
                        let pos = Position::new(*line_idx, col);
                        RangeEdit::new(Range::new(pos, pos), format!("{prefix} "))
                    })
                    .collect()
            }
        } else if let Some((open, close)) = &cfg.block_comment {
            if non_empty.is_empty() {
                let (line_idx, content) = &lines[0];
                let col: usize = content.chars().map(char::len_utf16).sum();
                let pos = Position::new(*line_idx, col);
                vec![RangeEdit::new(
                    Range::new(pos, pos),
                    format!("{open}  {close}"),
                )]
            } else {
                let common_indent_bytes = non_empty
                    .iter()
                    .map(|(_, s)| s.bytes().take_while(|&b| b == b' ' || b == b'\t').count())
                    .min()
                    .unwrap_or(0);
                let mut out = Vec::with_capacity(non_empty.len() * 2);
                for (line_idx, content) in &non_empty {
                    let line_idx = *line_idx;
                    let start_col: usize = content[..common_indent_bytes]
                        .chars()
                        .map(char::len_utf16)
                        .sum();
                    let end_col: usize = content.trim_end().chars().map(char::len_utf16).sum();
                    out.push(RangeEdit::new(
                        Range::new(
                            Position::new(line_idx, start_col),
                            Position::new(line_idx, start_col),
                        ),
                        format!("{open} "),
                    ));
                    out.push(RangeEdit::new(
                        Range::new(
                            Position::new(line_idx, end_col),
                            Position::new(line_idx, end_col),
                        ),
                        format!(" {close}"),
                    ));
                }
                out
            }
        } else {
            Vec::new()
        }
    };
    if edits.is_empty() {
        return false;
    }
    editor.apply_text_edits(&edits)
}

/// `editor.action.removeCommentLine` (`Ctrl+K Ctrl+U` / `Cmd+K Cmd+U`): removes leading
/// line comments (or enclosing block comments for block-only languages) from selected lines.
fn remove_line_comment_from_editor(editor: &mut EditorView) -> bool {
    let (start_line, end_line) = selected_line_bounds(editor);
    let cfg = editor_comment_config(editor);
    let edits: Vec<RangeEdit> = {
        let buf = editor.buffer.read();
        let line_count = buf.line_count();
        if line_count == 0 || start_line >= line_count {
            return false;
        }
        let clamped_end = end_line.min(line_count - 1).max(start_line);
        let mut out = Vec::new();
        for line_idx in start_line..=clamped_end {
            let content = buf.get_line_content(line_idx).unwrap_or_default();
            if content.trim().is_empty() {
                continue;
            }
            let indent = content.len() - content.trim_start().len();
            if let Some(prefix) = &cfg.line_comment {
                if content[indent..].starts_with(prefix.as_str()) {
                    let after_prefix = indent + prefix.len();
                    let del_end = if content[after_prefix..].starts_with(' ') {
                        after_prefix + 1
                    } else {
                        after_prefix
                    };
                    let start_col: usize = content[..indent].chars().map(char::len_utf16).sum();
                    let end_col: usize = content[..del_end].chars().map(char::len_utf16).sum();
                    out.push(RangeEdit::new(
                        Range::new(
                            Position::new(line_idx, start_col),
                            Position::new(line_idx, end_col),
                        ),
                        String::new(),
                    ));
                }
            } else if let Some((open, close)) = &cfg.block_comment {
                let trimmed = content.trim();
                if trimmed.starts_with(open.as_str())
                    && trimmed.ends_with(close.as_str())
                    && trimmed.len() >= open.len() + close.len()
                {
                    let open_end = indent + open.len();
                    let open_del_end = if content[open_end..].starts_with(' ') {
                        open_end + 1
                    } else {
                        open_end
                    };
                    let trimmed_end = content.trim_end().len();
                    let close_start = trimmed_end - close.len();
                    let close_del_start = if close_start > open_del_end
                        && content[..close_start].ends_with(' ')
                    {
                        close_start - 1
                    } else {
                        close_start
                    };
                    let s1: usize = content[..indent].chars().map(char::len_utf16).sum();
                    let e1: usize = content[..open_del_end].chars().map(char::len_utf16).sum();
                    out.push(RangeEdit::new(
                        Range::new(Position::new(line_idx, s1), Position::new(line_idx, e1)),
                        String::new(),
                    ));
                    if close_del_start >= open_del_end {
                        let s2: usize = content[..close_del_start].chars().map(char::len_utf16).sum();
                        let e2: usize = content[..trimmed_end].chars().map(char::len_utf16).sum();
                        out.push(RangeEdit::new(
                            Range::new(Position::new(line_idx, s2), Position::new(line_idx, e2)),
                            String::new(),
                        ));
                    }
                }
            }
        }
        out
    };
    if edits.is_empty() {
        return false;
    }
    editor.apply_text_edits(&edits)
}

/// VS Code's default keys for cursor and scroll commands that the editor handles directly
/// rather than through the keybinding table, so the Keyboard Shortcuts page can list them.
fn builtin_editor_key(command: &str) -> Option<&'static str> {
    let mac = cfg!(target_os = "macos");
    Some(match command {
        "cursorTop" => if mac { "cmd+up" } else { "ctrl+home" },
        "cursorTopSelect" => if mac { "cmd+shift+up" } else { "ctrl+shift+home" },
        "cursorBottom" => if mac { "cmd+down" } else { "ctrl+end" },
        "cursorBottomSelect" => if mac { "cmd+shift+down" } else { "ctrl+shift+end" },
        "cursorHome" => "home",
        "cursorHomeSelect" => "shift+home",
        "cursorEnd" => "end",
        "cursorEndSelect" => "shift+end",
        "cursorWordLeft" => if mac { "alt+left" } else { "ctrl+left" },
        "cursorWordLeftSelect" => if mac { "alt+shift+left" } else { "ctrl+shift+left" },
        "cursorWordRight" => if mac { "alt+right" } else { "ctrl+right" },
        "cursorWordRightSelect" => if mac { "alt+shift+right" } else { "ctrl+shift+right" },
        "deleteWordLeft" => if mac { "alt+backspace" } else { "ctrl+backspace" },
        "deleteWordRight" => if mac { "alt+delete" } else { "ctrl+delete" },
        "cursorPageUp" => "pageup",
        "cursorPageUpSelect" => "shift+pageup",
        "cursorPageDown" => "pagedown",
        "cursorPageDownSelect" => "shift+pagedown",
        "scrollLineUp" => if mac { "ctrl+pageup" } else { "ctrl+up" },
        "scrollLineDown" => if mac { "ctrl+pagedown" } else { "ctrl+down" },
        "cursorColumnSelectUp" => if mac { "alt+shift+cmd+up" } else { "ctrl+shift+alt+up" },
        "cursorColumnSelectDown" => if mac { "alt+shift+cmd+down" } else { "ctrl+shift+alt+down" },
        "cursorColumnSelectLeft" => if mac { "alt+shift+cmd+left" } else { "ctrl+shift+alt+left" },
        "cursorColumnSelectRight" => {
            if mac { "alt+shift+cmd+right" } else { "ctrl+shift+alt+right" }
        }
        "cursorColumnSelectPageUp" => {
            if mac { "alt+shift+cmd+pageup" } else { "ctrl+shift+alt+pageup" }
        }
        "cursorColumnSelectPageDown" => {
            if mac { "alt+shift+cmd+pagedown" } else { "ctrl+shift+alt+pagedown" }
        }
        _ => return None,
    })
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
    fn theme_picker_opens_on_the_current_theme() {
        let mut window = WorkbenchWindow::default();
        window.sync_configuration();
        window.preview_color_theme(&json!({ "label": "Default Light Modern" }));
        assert!(window.handle_workbench_command("workbench.action.selectTheme"));
        let prompt = window.view.prompt_overlay.active_prompt().expect("theme picker open");
        let crate::notifications::ActivePromptKind::QuickPick {
            items,
            filtered_indices,
            selected_index,
            ..
        } = prompt.kind
        else {
            panic!("expected a quick pick");
        };
        let active = &items[filtered_indices[selected_index]];
        assert_eq!(active["label"], "Default Light Modern");
        assert_eq!(window.view.prompt_overlay.scroll_offset(), selected_index);
    }

    #[test]
    fn keyboard_shortcuts_list_keys_the_editor_handles_itself() {
        let window = WorkbenchWindow::default();
        let rows = window.keybinding_rows();
        let row = |id: &str| rows.iter().find(|r| r.command == id).cloned();
        let bottom = row("cursorBottom").expect("Go to End of File row");
        assert_eq!(bottom.title, "Go to End of File");
        let expected = KeyChord::parse(if cfg!(target_os = "macos") { "cmd+down" } else { "ctrl+end" })
            .unwrap()
            .to_display_string();
        assert_eq!(bottom.keys, expected);
        assert_eq!(bottom.when, "editorTextFocus");
        assert!(!row("cursorWordLeft").unwrap().keys.is_empty());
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

    #[test]
    fn test_formerly_dead_menu_and_keymap_commands_execute() {
        let mut window = WorkbenchWindow::default();
        window.open_file("file:///edit/demo.rs", "demo.rs", "alpha\nbeta\ngamma", false);

        // 1. Copy Line Down (`editor.action.copyLinesDownAction`)
        window.handle_builtin_command_effects("editor.action.copyLinesDownAction");
        assert_eq!(
            window.view.editor_area.active_editor().unwrap().text(),
            "alpha\nalpha\nbeta\ngamma"
        );

        // 2. Undo / Redo via Title Bar command IDs (`editor.action.undo` / `editor.action.redo`)
        window.handle_builtin_command_effects("editor.action.undo");
        assert_eq!(
            window.view.editor_area.active_editor().unwrap().text(),
            "alpha\nbeta\ngamma"
        );
        window.handle_builtin_command_effects("editor.action.redo");
        assert_eq!(
            window.view.editor_area.active_editor().unwrap().text(),
            "alpha\nalpha\nbeta\ngamma"
        );
        window.handle_builtin_command_effects("editor.action.undo");

        // 3. Move Line Down / Up (`editor.action.moveLinesDownAction` / `moveLinesUpAction`)
        if let Some(ed) = window.view.editor_area.active_editor_mut() {
            ed.set_primary_position(Position::new(0, 0));
        }
        window.handle_builtin_command_effects("editor.action.moveLinesDownAction");
        assert_eq!(
            window.view.editor_area.active_editor().unwrap().text(),
            "beta\nalpha\ngamma"
        );
        window.handle_builtin_command_effects("editor.action.moveLinesUpAction");
        assert_eq!(
            window.view.editor_area.active_editor().unwrap().text(),
            "alpha\nbeta\ngamma"
        );

        // 4. Add Line Comment (`editor.action.addCommentLine`) always adds (never toggles off)
        if let Some(ed) = window.view.editor_area.active_editor_mut() {
            ed.set_primary_position(Position::new(0, 0));
        }
        window.handle_builtin_command_effects("editor.action.addCommentLine");
        assert_eq!(
            window.view.editor_area.active_editor().unwrap().text(),
            "// alpha\nbeta\ngamma"
        );
        window.handle_builtin_command_effects("editor.action.addCommentLine");
        assert_eq!(
            window.view.editor_area.active_editor().unwrap().text(),
            "// // alpha\nbeta\ngamma"
        );
        window.handle_builtin_command_effects("editor.action.removeCommentLine");
        assert_eq!(
            window.view.editor_area.active_editor().unwrap().text(),
            "// alpha\nbeta\ngamma"
        );

        // 5. Debug Continue (when inactive starts session; when active resumes paused state).
        // With nothing to launch it explains instead (hand-test note T1).
        window.handle_builtin_command_effects("workbench.action.debug.continue");
        assert!(!window.pending_debug_start);
        window
            .view
            .debug_sidebar
            .launch_configurations
            .push(rustcode_protocols::dap::LaunchConfiguration {
                name: "Launch".to_string(),
                adapter_type: "lldb".to_string(),
                request: "launch".to_string(),
                program: None,
                args: Vec::new(),
                cwd: None,
                env: std::collections::HashMap::new(),
                stop_on_entry: None,
                pre_launch_task: None,
                extra: serde_json::Map::new(),
            });
        window.handle_builtin_command_effects("workbench.action.debug.continue");
        assert!(window.pending_debug_start);
        window.pending_debug_start = false;
        window.handle_builtin_command_effects("debug.continue");
        assert!(window.pending_debug_start);

        // 6. Canonical sidebar visibility toggle + focusSideBar + renameFile/deleteFile
        let before_sb = window.view.layout.sidebar_visible;
        window.handle_builtin_command_effects("workbench.action.toggleSidebarVisibility");
        assert_ne!(window.view.layout.sidebar_visible, before_sb);
        window.handle_builtin_command_effects("workbench.action.focusSideBar");
        assert!(window.view.layout.sidebar_visible);
        assert_eq!(window.view.focused_region, FocusedRegion::Sidebar);
    }

    #[test]
    fn test_cross_file_marker_navigation_f8_and_shift_f8() {
        use rustcode_editor::{DiagnosticSeverity, EditorDiagnostic};

        let mut window = WorkbenchWindow::default();
        window.open_file("file:///ws/a.rs", "a.rs", "fn a() {}\nlet x = 1;", false);
        window.open_file("file:///ws/b.rs", "b.rs", "fn b() {}\nlet y = 2;", false);
        window.activate_uri("file:///ws/a.rs");

        window.view.update_problems(
            "file:///ws/a.rs",
            vec![EditorDiagnostic {
                range: Range::new(Position::new(1, 4), Position::new(1, 5)),
                severity: DiagnosticSeverity::Error,
                message: "err a".to_string(),
                source: None,
                code: None,
            }],
        );
        window.view.update_problems(
            "file:///ws/b.rs",
            vec![EditorDiagnostic {
                range: Range::new(Position::new(1, 4), Position::new(1, 5)),
                severity: DiagnosticSeverity::Warning,
                message: "warn b".to_string(),
                source: None,
                code: None,
            }],
        );

        // First F8 lands on a.rs:1:4, second F8 crosses into b.rs:1:4!
        window.handle_builtin_command_effects("editor.action.marker.nextInFiles");
        assert_eq!(
            window
                .view
                .editor_area
                .model
                .current_group_ref()
                .active_tab()
                .map(|t| t.uri.as_str()),
            Some("file:///ws/a.rs")
        );
        assert_eq!(
            window.view.editor_area.active_editor().unwrap().primary_position(),
            Position::new(1, 4)
        );

        window.handle_builtin_command_effects("editor.action.marker.nextInFiles");
        assert_eq!(
            window
                .view
                .editor_area
                .model
                .current_group_ref()
                .active_tab()
                .map(|t| t.uri.as_str()),
            Some("file:///ws/b.rs")
        );
        assert_eq!(
            window.view.editor_area.active_editor().unwrap().primary_position(),
            Position::new(1, 4)
        );

        // Shift+F8 crosses back to a.rs:1:4!
        window.handle_builtin_command_effects("editor.action.marker.prevInFiles");
        assert_eq!(
            window
                .view
                .editor_area
                .model
                .current_group_ref()
                .active_tab()
                .map(|t| t.uri.as_str()),
            Some("file:///ws/a.rs")
        );
    }

    #[test]
    fn test_persist_user_setting_and_keybinding_preserve_jsonc_comments() {
        let dir = std::env::temp_dir().join(format!(
            "rustcode_jsonc_wb_{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let settings_path = dir.join("settings.json");
        let kb_path = dir.join("keybindings.json");
        std::fs::write(
            &settings_path,
            "{\n  // Keep settings comment\n  \"editor.fontSize\": 14\n}\n",
        )
        .unwrap();
        std::fs::write(
            &kb_path,
            "[\n  // Keep keybindings comment\n  { \"key\": \"ctrl+alt+1\", \"command\": \"actions.find\" }\n]\n",
        )
        .unwrap();

        let mut window = WorkbenchWindow::default()
            .with_user_settings_path(settings_path.clone())
            .with_user_keybindings_path(kb_path.clone());
        window.persist_user_setting("workbench.colorTheme", json!("Default Light Modern"));
        let settings_text = std::fs::read_to_string(&settings_path).unwrap();
        assert!(settings_text.contains("// Keep settings comment"));
        assert!(settings_text.contains("\"Default Light Modern\""));

        window.pending_keybinding_command = Some("editor.action.deleteLines".to_string());
        window.apply_keybinding("ctrl+k ctrl+x");
        let kb_text = std::fs::read_to_string(&kb_path).unwrap();
        assert!(kb_text.contains("// Keep keybindings comment"));
        assert!(kb_text.contains("ctrl+k ctrl+x"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_add_comment_line_unicode_whitespace_does_not_panic() {
        let mut window = WorkbenchWindow::default();

        // Line-comment language (Rust): ASCII spaces on line 0 + U+3000 (3-byte ideographic space) on line 1
        window.open_file("file:///ws/unicode.rs", "unicode.rs", "  a\n\u{3000}b", false);
        if let Some(ed) = window.view.editor_area.active_editor_mut() {
            *ed.cursor_state.primary_mut() =
                rustcode_editor::Selection::new(Position::new(0, 0), Position::new(1, 2));
        }
        window.handle_builtin_command_effects("editor.action.addCommentLine");
        assert_eq!(
            window.view.editor_area.active_editor().unwrap().text(),
            "//   a\n// \u{3000}b"
        );

        // Block-comment-only language (HTML): same multi-byte Unicode whitespace selection
        window.open_file(
            "file:///ws/unicode.html",
            "unicode.html",
            "  a\n\u{3000}b",
            false,
        );
        if let Some(ed) = window.view.editor_area.active_editor_mut() {
            *ed.cursor_state.primary_mut() =
                rustcode_editor::Selection::new(Position::new(0, 0), Position::new(1, 2));
        }
        window.handle_builtin_command_effects("editor.action.addCommentLine");
        assert_eq!(
            window.view.editor_area.active_editor().unwrap().text(),
            "<!--   a -->\n<!-- \u{3000}b -->"
        );
    }

    #[test]
    fn test_welcome_page_receives_theme_and_product_icon_picker_dedups_default() {
        let mut window = WorkbenchWindow::default();

        // Opening Welcome Page immediately wires the active resolved ColorTheme.
        window.handle_builtin_command_effects("workbench.action.showWelcomePage");
        let welcome = window
            .view
            .editor_area
            .welcome_views
            .get(crate::welcome::WELCOME_URI)
            .expect("WelcomeView should be opened");
        assert!(welcome.color_theme.is_some());

        // Selecting Product Icon Theme does not duplicate "Default".
        window.handle_builtin_command_effects("workbench.action.selectProductIconTheme");
        let active = window
            .view
            .prompt_overlay
            .active_prompt()
            .expect("selectProductIconTheme should open quick pick");
        let items = match active.kind {
            crate::notifications::ActivePromptKind::QuickPick { items, .. } => items,
            _ => panic!("expected QuickPick prompt"),
        };
        let default_count = items
            .iter()
            .filter(|item| {
                item.get("theme")
                    .and_then(|v| v.as_str())
                    .is_some_and(|s| s.eq_ignore_ascii_case("Default"))
            })
            .count();
        assert_eq!(default_count, 1, "Default product icon theme must appear exactly once");
    }
}
