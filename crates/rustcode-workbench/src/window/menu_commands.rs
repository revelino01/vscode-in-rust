//! Top-menu commands that VS Code has and that need window state: File > New Window with
//! Profile, File > Duplicate Workspace, Selection > Switch to Ctrl+Click for Multi-Cursor,
//! Selection > Column Selection Mode and Run > Install Additional Debuggers...

use super::*;
use serde_json::{json, Value};

pub(crate) const NEW_WINDOW_WITH_PROFILE: &str = "workbench.profiles.actions.newWindowWithProfile";
pub(crate) const DUPLICATE_WORKSPACE: &str = "workbench.action.duplicateWorkspaceInNewWindow";
pub(crate) const TOGGLE_MULTI_CURSOR_MODIFIER: &str = "workbench.action.toggleMultiCursorModifier";
pub(crate) const TOGGLE_COLUMN_SELECTION: &str = "editor.action.toggleColumnSelection";
pub(crate) const INSTALL_ADDITIONAL_DEBUGGERS: &str = "debug.installAdditionalDebuggers";
pub(super) const NEW_WINDOW_PROFILE_PICK: &str = "builtin:newWindowWithProfile";

/// A window to open beside this one: on `paths` (folders or a `.code-workspace` file), with
/// `profile` active when it is set.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NewWindowRequest {
    pub paths: Vec<PathBuf>,
    pub profile: Option<String>,
}

impl WorkbenchWindow {
    pub(super) fn handle_menu_command(&mut self, command_id: &str) -> bool {
        match command_id {
            NEW_WINDOW_WITH_PROFILE => {
                let items = self
                    .profile_manager
                    .list_profiles()
                    .iter()
                    .map(|p| json!({ "label": p.name.clone(), "profile": p.id.clone() }))
                    .collect();
                self.show_pick(NEW_WINDOW_PROFILE_PICK, "Select Profile", items);
            }
            other
                if other
                    .strip_prefix(NEW_WINDOW_WITH_PROFILE)
                    .is_some_and(|rest| rest.starts_with(':')) =>
            {
                let profile = &other[NEW_WINDOW_WITH_PROFILE.len() + 1..];
                self.request_new_window_with_profile(profile);
            }
            DUPLICATE_WORKSPACE => {
                let paths: Vec<PathBuf> = match self.view.workspace.workspace_file() {
                    Some(file) => vec![file.to_path_buf()],
                    None => self
                        .view
                        .workspace
                        .folders()
                        .iter()
                        .map(|f| f.path.clone())
                        .collect(),
                };
                // As in VS Code, there is nothing to duplicate without a folder.
                if !paths.is_empty() {
                    self.pending_new_window_requests.push(NewWindowRequest {
                        paths,
                        profile: None,
                    });
                }
            }
            TOGGLE_MULTI_CURSOR_MODIFIER => {
                let ctrl = self.multi_cursor_modifier_is_ctrl();
                let next = if ctrl { "alt" } else { "ctrlCmd" };
                self.persist_user_setting("editor.multiCursorModifier", json!(next));
            }
            TOGGLE_COLUMN_SELECTION => {
                let on = self.column_selection_enabled();
                self.persist_user_setting("editor.columnSelection", json!(!on));
            }
            INSTALL_ADDITIONAL_DEBUGGERS => {
                self.handle_builtin_command_effects("workbench.view.extensions");
                self.view
                    .extensions_view
                    .apply_search_query("@category:debuggers");
            }
            _ => return false,
        }
        true
    }

    pub(super) fn apply_new_window_profile_pick(&mut self, value: &Value) {
        if let Some(profile) = value.get("profile").and_then(Value::as_str) {
            self.request_new_window_with_profile(profile);
        }
    }

    fn request_new_window_with_profile(&mut self, profile: &str) {
        if self.profile_manager.get_profile(profile).is_none() {
            return;
        }
        self.pending_new_window_requests.push(NewWindowRequest {
            paths: Vec::new(),
            profile: Some(profile.to_string()),
        });
    }

    pub(super) fn multi_cursor_modifier_is_ctrl(&self) -> bool {
        self.config
            .get::<String>("editor.multiCursorModifier")
            .is_some_and(|m| m == "ctrlCmd")
    }

    pub(super) fn column_selection_enabled(&self) -> bool {
        self.config
            .get::<bool>("editor.columnSelection")
            .unwrap_or(false)
    }

    /// The menu state these commands show: the profiles for New Window with Profile, the
    /// active profile for Share > Export Profile, the multi-cursor label and the Column
    /// Selection Mode check.
    pub(super) fn sync_menu_command_state(&mut self) {
        let profiles: Vec<(String, String)> = self
            .profile_manager
            .list_profiles()
            .iter()
            .map(|p| (p.id.clone(), p.name.clone()))
            .collect();
        let active = self.profile_manager.active_profile().name.clone();
        let ctrl = self.multi_cursor_modifier_is_ctrl();
        let column = self.column_selection_enabled();
        let has_workspace = !self.view.workspace.folders().is_empty();
        let title_bar = &mut self.view.title_bar;
        title_bar.set_new_window_profiles(&profiles);
        title_bar.set_export_profile_name(&active);
        title_bar.set_multi_cursor_modifier_ctrl(ctrl);
        title_bar.set_command_checked(TOGGLE_COLUMN_SELECTION, column);
        title_bar.set_command_enabled(DUPLICATE_WORKSPACE, has_workspace);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::titlebar::MenuBarEntry;

    fn find<'a>(entries: &'a [MenuBarEntry], command: &str) -> Option<&'a MenuBarEntry> {
        entries.iter().find_map(|e| {
            if e.command_id == command {
                Some(e)
            } else {
                find(&e.submenu, command)
            }
        })
    }

    fn menu_entry(window: &WorkbenchWindow, command: &str) -> MenuBarEntry {
        window
            .title_bar_menus()
            .iter()
            .find_map(|m| find(&m.items, command))
            .cloned()
            .unwrap_or_else(|| panic!("no menu entry for {command}"))
    }

    fn window_with_settings() -> (tempfile::TempDir, WorkbenchWindow) {
        let dir = tempfile::tempdir().unwrap();
        let mut window =
            WorkbenchWindow::default().with_user_settings_path(dir.path().join("settings.json"));
        window.view.title_bar.menus = crate::titlebar::TitleBarView::default_menus();
        (dir, window)
    }

    #[test]
    fn multi_cursor_modifier_toggle_flips_the_setting_the_label_and_the_editor() {
        let (dir, mut window) = window_with_settings();
        let file = dir.path().join("a.txt");
        std::fs::write(&file, "a\n").unwrap();
        window.open_path(&file, false);
        window.sync_title_bar_menus();
        let label = menu_entry(&window, TOGGLE_MULTI_CURSOR_MODIFIER).label;
        assert!(
            label.contains("Ctrl+Click") || label.contains("Cmd+Click"),
            "{label}"
        );

        window.handle_builtin_command_effects(TOGGLE_MULTI_CURSOR_MODIFIER);
        assert_eq!(
            window
                .config
                .get::<String>("editor.multiCursorModifier")
                .as_deref(),
            Some("ctrlCmd")
        );
        assert!(
            window
                .view
                .editor_area
                .active_editor()
                .unwrap()
                .multi_cursor_modifier_ctrl
        );
        window.sync_title_bar_menus();
        let label = menu_entry(&window, TOGGLE_MULTI_CURSOR_MODIFIER).label;
        assert!(
            label.contains("Alt+Click") || label.contains("Option+Click"),
            "{label}"
        );

        window.handle_builtin_command_effects(TOGGLE_MULTI_CURSOR_MODIFIER);
        assert_eq!(
            window
                .config
                .get::<String>("editor.multiCursorModifier")
                .as_deref(),
            Some("alt")
        );
        assert!(
            !window
                .view
                .editor_area
                .active_editor()
                .unwrap()
                .multi_cursor_modifier_ctrl
        );
    }

    #[test]
    fn column_selection_mode_toggles_the_setting_and_its_check() {
        let (dir, mut window) = window_with_settings();
        let file = dir.path().join("a.txt");
        std::fs::write(&file, "a\n").unwrap();
        window.open_path(&file, false);
        window.sync_title_bar_menus();
        assert_eq!(
            menu_entry(&window, TOGGLE_COLUMN_SELECTION).checked,
            Some(false)
        );

        window.handle_builtin_command_effects(TOGGLE_COLUMN_SELECTION);
        assert_eq!(
            window.config.get::<bool>("editor.columnSelection"),
            Some(true)
        );
        assert!(
            window
                .view
                .editor_area
                .active_editor()
                .unwrap()
                .column_selection
        );
        window.sync_title_bar_menus();
        assert_eq!(
            menu_entry(&window, TOGGLE_COLUMN_SELECTION).checked,
            Some(true)
        );
    }

    #[test]
    fn duplicate_workspace_and_new_window_with_profile_queue_new_windows() {
        let (dir, mut window) = window_with_settings();
        window.handle_builtin_command_effects(DUPLICATE_WORKSPACE);
        assert!(
            window.pending_new_window_requests.is_empty(),
            "no folder, nothing to duplicate"
        );

        window.open_workspace(dir.path());
        window.handle_builtin_command_effects(DUPLICATE_WORKSPACE);
        assert_eq!(
            window.pending_new_window_requests.pop(),
            Some(NewWindowRequest {
                paths: vec![dir.path().to_path_buf()],
                profile: None,
            })
        );

        window.sync_title_bar_menus();
        let default_id = window.profile_manager.active_profile_id().to_string();
        let entry = menu_entry(&window, &format!("{NEW_WINDOW_WITH_PROFILE}:{default_id}"));
        assert_eq!(entry.label, window.profile_manager.active_profile().name);
        window.handle_builtin_command_effects(&entry.command_id);
        assert_eq!(
            window.pending_new_window_requests.pop(),
            Some(NewWindowRequest {
                paths: Vec::new(),
                profile: Some(default_id),
            })
        );
        window.handle_builtin_command_effects(&format!("{NEW_WINDOW_WITH_PROFILE}:nope"));
        assert!(window.pending_new_window_requests.is_empty());
    }

    #[test]
    fn install_additional_debuggers_searches_the_debuggers_category() {
        let (_dir, mut window) = window_with_settings();
        window.handle_builtin_command_effects(INSTALL_ADDITIONAL_DEBUGGERS);
        assert_eq!(window.view.layout.active_sidebar_view, "extensions");
        assert_eq!(
            window.view.extensions_view.search_query,
            "@category:debuggers"
        );
    }

    #[test]
    fn file_selection_and_run_menus_have_the_vs_code_items() {
        let menus = crate::titlebar::TitleBarView::default_menus();
        let labels = |id: &str| -> Vec<String> {
            menus
                .iter()
                .find(|m| m.id == id)
                .unwrap()
                .items
                .iter()
                .filter(|e| !e.is_separator)
                .map(|e| e.label.clone())
                .collect()
        };
        let file = labels("File");
        let pos = |items: &[String], label: &str| {
            items
                .iter()
                .position(|l| l == label)
                .unwrap_or_else(|| panic!("{label} missing from {items:?}"))
        };
        assert_eq!(
            pos(&file, "New Window with Profile"),
            pos(&file, "New Window") + 1
        );
        assert_eq!(
            pos(&file, "Duplicate Workspace"),
            pos(&file, "Save Workspace As...") + 1
        );
        assert_eq!(pos(&file, "Share"), pos(&file, "Save All") + 1);
        let selection = labels("Selection");
        assert_eq!(
            &selection[selection.len() - 2..],
            [
                if cfg!(target_os = "macos") {
                    "Switch to Cmd+Click for Multi-Cursor"
                } else {
                    "Switch to Ctrl+Click for Multi-Cursor"
                },
                "Column Selection Mode"
            ]
        );
        assert_eq!(
            labels("Run").last().unwrap(),
            "Install Additional Debuggers..."
        );
    }
}
