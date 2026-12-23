//! Closing editors and windows, asking first when that would drop unsaved changes.
//!
//! The rules follow VS Code: closing one editor asks about that file, "Close All" and
//! closing a window ask once about every unsaved file.

use super::*;
use crate::notifications::CONFIRM_DIALOG_PREFIX;
use rustcode_ext_host::window::NotificationSeverity;

const SAVE_PROMPT: &str = "save";
const SAVE_ALL_PROMPT: &str = "saveAll";
/// VS Code lists this many file names before summing up the rest.
const MAX_CONFIRM_FILES: usize = 10;
const LOST_CHANGES: &str = "Your changes will be lost if you don't save them.";

fn prompt_id(kind: &str) -> String {
    format!("{CONFIRM_DIALOG_PREFIX}{kind}")
}

/// Tabs still to be closed. The first one is waiting for an answer while the prompt is up.
#[derive(Debug, Default)]
pub(super) struct PendingCloses {
    /// `(group id, uri)` in closing order.
    tabs: VecDeque<(usize, String)>,
    /// Tab to bring back to the front once done.
    keep_active: Option<(usize, String)>,
    /// Collapse any remaining extra empty editor groups once `tabs` drains without cancellation.
    collapse_empty_groups: bool,
}

/// What goes on once the prompt about several files is answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AfterSaveAll {
    CloseAllEditors,
    CloseAllGroups,
    CloseWindow,
    Quit,
}

#[derive(Debug)]
pub(super) struct SaveAllPrompt {
    unsaved: Vec<(usize, String)>,
    then: AfterSaveAll,
}

impl WorkbenchWindow {
    /// Close `tabs`, given as `(group id, uri)`, one after the other.
    pub(super) fn close_editors(
        &mut self,
        tabs: Vec<(usize, String)>,
        keep_active: Option<(usize, String)>,
    ) {
        self.save_all_prompt = None;
        self.view
            .notifications
            .dismiss_local(&prompt_id(SAVE_ALL_PROMPT));
        self.pending_closes = PendingCloses {
            tabs: tabs.into(),
            keep_active,
            collapse_empty_groups: false,
        };
        self.continue_closing();
    }

    /// Close the active editor (prompting if dirty), or close the active group when it is an
    /// empty split group (`Ctrl+W` / `workbench.action.closeActiveEditor`). Keeps the last group.
    pub(super) fn close_active_editor_or_empty_group(&mut self) {
        let group = self.view.editor_area.model.current_group_ref();
        if let Some(tab) = group.active_tab() {
            let target = (group.id, tab.uri.clone());
            self.close_editors(vec![target], None);
        } else if self.view.editor_area.close_active_empty_group() {
            self.view.focused_region = FocusedRegion::Editor;
            self.sync_closed_webview_panels();
            self.sync_document_lifecycle();
            self.view
                .editor_area
                .sync_breadcrumbs(Some(&self.view.workspace));
        }
    }

    /// Close `target` (or the active editor when `None`), collapsing an empty split group when
    /// `target` is `None` and no tab is open. A stale explicit `Some` target is a no-op so it
    /// never closes an unrelated active editor or group.
    pub(super) fn close_editor_at_target(&mut self, target: Option<(usize, usize)>) {
        self.view.editor_area.clear_context_menu_tab();
        if let Some((gid, idx)) = target {
            if let Some(uri) = self
                .view
                .editor_area
                .resolve_target_tab(Some((gid, idx)))
                .and_then(|(g, i)| self.view.editor_area.tab_ref(g, i))
                .map(|t| t.uri.clone())
            {
                self.close_editors(vec![(gid, uri)], None);
            }
            return;
        }
        self.close_active_editor_or_empty_group();
    }

    /// "Close Others": close every unpinned tab in the target (or active) tab's group except the
    /// target tab itself, prompting for unsaved changes via `close_editors`.
    pub(super) fn close_other_editors_in_group(&mut self, target: Option<(usize, usize)>) {
        let (others, keep) = self.view.editor_area.tabs_to_close_other(target);
        self.view.editor_area.clear_context_menu_tab();
        if !others.is_empty() {
            self.close_editors(others, keep);
        }
    }

    /// "Close to the Right": close every unpinned tab strictly to the right of `target` (or the
    /// active tab when `None`), prompting for unsaved changes via `close_editors`.
    pub(super) fn close_editors_to_the_right_in_group(&mut self, target: Option<(usize, usize)>) {
        let (right, keep) = self.view.editor_area.tabs_to_close_right(target);
        self.view.editor_area.clear_context_menu_tab();
        if !right.is_empty() {
            self.close_editors(right, keep);
        }
    }

    /// "Close Saved": close every unpinned unmodified tab in `group_id` (or the active group),
    /// running standard tab cleanup and lifecycle sync.
    pub(super) fn close_saved_editors_in_group(&mut self, group_id: Option<usize>) {
        let saved = self.view.editor_area.tabs_to_close_saved(group_id);
        self.view.editor_area.clear_context_menu_tab();
        if !saved.is_empty() {
            self.close_editors(saved, None);
        }
    }

    /// "Close All in Group" / "Close Group": close every tab in `group_id` (or the active group)
    /// via `close_editors`, or collapse the group when it is already empty.
    pub(super) fn close_all_editors_in_group(&mut self, group_id: Option<usize>) {
        let gid = group_id.unwrap_or_else(|| self.view.editor_area.model.active_group_id());
        let tabs = self.view.editor_area.tabs_to_close_in_group(Some(gid));
        self.view.editor_area.clear_context_menu_tab();
        self.view.focused_region = FocusedRegion::Editor;
        if tabs.is_empty() {
            let _ = self.view.editor_area.close_all_editors_in_group(Some(gid));
            self.sync_closed_webview_panels();
            self.sync_document_lifecycle();
            self.view
                .editor_area
                .sync_breadcrumbs(Some(&self.view.workspace));
        } else {
            self.close_editors(tabs, None);
        }
    }

    /// "File: Save All": save every file with unsaved changes, asking where to save the
    /// untitled ones, then return focus to the editor that was active.
    pub(super) fn save_all_editors(&mut self) {
        let model = &self.view.editor_area.model;
        let active = model
            .current_group_ref()
            .active_tab()
            .map(|tab| (model.active_group_id(), tab.uri.clone()));
        for (group_id, uri) in self.unsaved_tabs() {
            self.save_tab(group_id, &uri);
        }
        if let Some((group_id, uri)) = active {
            // Save As may have renamed the editor; ignore if the old URI is no longer present.
            self.focus_tab(group_id, &uri);
        }
        self.sync_document_lifecycle();
    }

    /// "Close All Editors": one prompt covers every unsaved file.
    pub(super) fn close_all_editors(&mut self) {
        let mut unsaved = Vec::new();
        if self.confirm_dirty_close {
            for (group_id, uri) in self.unsaved_tabs() {
                if !(self.auto_saves(&uri, false) && self.save_tab(group_id, &uri)) {
                    unsaved.push((group_id, uri));
                }
            }
        }
        if unsaved.is_empty() {
            self.close_every_tab();
        } else {
            self.show_save_all_prompt(unsaved, AfterSaveAll::CloseAllEditors);
        }
    }

    /// "Close All Editor Groups" (`workbench.action.closeAllGroups`): prompts once for any
    /// unsaved files across all groups, then closes all editors and collapses all extra groups
    /// down to a single empty group.
    pub(super) fn close_all_groups(&mut self) {
        let mut unsaved = Vec::new();
        if self.confirm_dirty_close {
            for (group_id, uri) in self.unsaved_tabs() {
                if !(self.auto_saves(&uri, false) && self.save_tab(group_id, &uri)) {
                    unsaved.push((group_id, uri));
                }
            }
        }
        if unsaved.is_empty() {
            self.close_every_tab_and_groups();
        } else {
            self.show_save_all_prompt(unsaved, AfterSaveAll::CloseAllGroups);
        }
    }

    /// Whether the window may close now. Otherwise a prompt is up, and answering it asks
    /// the app to close again through `pending_window_close_request`, or through
    /// `pending_quit_request` when `quitting`.
    pub fn confirm_window_close(&mut self, app_exiting: bool, quitting: bool) -> bool {
        if !self.confirm_dirty_close {
            return true;
        }
        self.sync_hot_exit_config();
        for (group_id, uri) in self.unsaved_tabs() {
            if self.auto_saves(&uri, true) {
                self.save_tab(group_id, &uri);
            }
        }
        // Hot exit backs up text editors and notebooks, and only in a window whose backups
        // reach the disk. Anything else still has to be asked about.
        let backs_up =
            self.backs_up_on_close(app_exiting) && self.backup_service.workspace_dir().is_some();
        let area = &self.view.editor_area;
        let backed_up =
            |uri: &str| area.editors.contains_key(uri) || area.notebooks.contains_key(uri);
        let unsaved: Vec<(usize, String)> = self
            .unsaved_tabs()
            .into_iter()
            .filter(|(_, uri)| !(backs_up && backed_up(uri)))
            .collect();
        if unsaved.is_empty() {
            return true;
        }
        let then = if quitting {
            AfterSaveAll::Quit
        } else {
            AfterSaveAll::CloseWindow
        };
        self.show_save_all_prompt(unsaved, then);
        false
    }

    /// Whether closing the window keeps unsaved files for the next start
    /// (`files.hotExit`). `app_exiting` is set when no other window stays open.
    pub fn backs_up_on_close(&self, app_exiting: bool) -> bool {
        match self.hot_exit_mode() {
            HotExitMode::Off => false,
            HotExitMode::OnExit => app_exiting,
            HotExitMode::OnExitAndWindowClose => {
                app_exiting || !self.view.workspace.folders().is_empty()
            }
        }
    }

    /// Apply the button pressed in a prompt; `None` when it was dismissed. Returns
    /// `false` when `id` is not one of the prompts here.
    pub(super) fn answer_confirm_prompt(&mut self, id: &str, answer: Option<&str>) -> bool {
        if id == prompt_id(SAVE_PROMPT) {
            self.answer_save_prompt(answer);
        } else if id == prompt_id(SAVE_ALL_PROMPT) {
            self.answer_save_all_prompt(answer);
        } else {
            return false;
        }
        true
    }

    fn answer_save_prompt(&mut self, answer: Option<&str>) {
        let Some((group_id, uri)) = self.pending_closes.tabs.front().cloned() else {
            return;
        };
        match answer {
            Some("Save") => {
                if !self.save_before_close(group_id, &uri) {
                    // Cancelled or failed: the editor stays open with its changes.
                    self.pending_closes = PendingCloses::default();
                    return;
                }
            }
            Some("Don't Save") => self.close_editor_now(group_id, &uri),
            _ => {
                self.pending_closes = PendingCloses::default();
                return;
            }
        }
        self.pending_closes.tabs.pop_front();
        self.continue_closing();
    }

    fn answer_save_all_prompt(&mut self, answer: Option<&str>) {
        let Some(prompt) = self.save_all_prompt.take() else {
            return;
        };
        match answer {
            Some("Save" | "Save All") => {
                // A window stays open at the first file that is not saved. "Close All"
                // tries them all, then asks again about each one still unsaved.
                let closing_editors = matches!(
                    prompt.then,
                    AfterSaveAll::CloseAllEditors | AfterSaveAll::CloseAllGroups
                );
                for (group_id, uri) in &prompt.unsaved {
                    if !self.save_tab(*group_id, uri) && !closing_editors {
                        return;
                    }
                }
            }
            Some("Don't Save") => {
                for (group_id, uri) in &prompt.unsaved {
                    self.discard_changes(*group_id, uri);
                }
            }
            _ => return,
        }
        match prompt.then {
            AfterSaveAll::CloseAllEditors => self.close_every_tab(),
            AfterSaveAll::CloseAllGroups => self.close_every_tab_and_groups(),
            AfterSaveAll::CloseWindow => self.pending_window_close_request = true,
            AfterSaveAll::Quit => self.pending_quit_request = true,
        }
    }

    fn close_every_tab(&mut self) {
        let tabs: Vec<(usize, String)> = self
            .view
            .editor_area
            .model
            .groups
            .iter()
            .flat_map(|g| g.tabs.iter().map(|t| (g.id, t.uri.clone())))
            .collect();
        if !tabs.is_empty() {
            self.view.focused_region = FocusedRegion::Editor;
            self.close_editors(tabs, None);
        }
    }

    fn close_every_tab_and_groups(&mut self) {
        let tabs: Vec<(usize, String)> = self
            .view
            .editor_area
            .model
            .groups
            .iter()
            .flat_map(|g| g.tabs.iter().map(|t| (g.id, t.uri.clone())))
            .collect();
        self.view.editor_area.clear_context_menu_tab();
        self.view.focused_region = FocusedRegion::Editor;
        self.view.secondary_sidebar_focused = false;
        if tabs.is_empty() {
            self.view.editor_area.collapse_extra_empty_groups();
            self.sync_closed_webview_panels();
            self.sync_document_lifecycle();
            self.view
                .editor_area
                .sync_breadcrumbs(Some(&self.view.workspace));
        } else {
            self.save_all_prompt = None;
            self.view
                .notifications
                .dismiss_local(&prompt_id(SAVE_ALL_PROMPT));
            self.pending_closes = PendingCloses {
                tabs: tabs.into(),
                keep_active: None,
                collapse_empty_groups: true,
            };
            self.continue_closing();
        }
    }

    fn continue_closing(&mut self) {
        while let Some((group_id, uri)) = self.pending_closes.tabs.front().cloned() {
            let must_ask = self.confirm_dirty_close
                && self.view.editor_area.close_loses_changes(group_id, &uri);
            if must_ask && !(self.auto_saves(&uri, false) && self.save_tab(group_id, &uri)) {
                self.show_save_prompt(group_id, &uri);
                break;
            }
            self.close_editor_now(group_id, &uri);
            self.pending_closes.tabs.pop_front();
        }
        if self.pending_closes.tabs.is_empty() {
            if self.pending_closes.collapse_empty_groups {
                self.pending_closes.collapse_empty_groups = false;
                self.view.editor_area.collapse_extra_empty_groups();
            }
            if let Some((group_id, uri)) = self.pending_closes.keep_active.take() {
                self.focus_tab(group_id, &uri);
            }
        }
        self.sync_closed_webview_panels();
        self.sync_document_lifecycle();
        self.view
            .editor_area
            .sync_breadcrumbs(Some(&self.view.workspace));
    }

    /// One `(group id, uri)` for every file with unsaved changes.
    fn unsaved_tabs(&self) -> Vec<(usize, String)> {
        let area = &self.view.editor_area;
        let mut seen = HashSet::new();
        area.model
            .groups
            .iter()
            .flat_map(|g| g.tabs.iter().map(move |tab| (g.id, tab)))
            .filter(|(_, tab)| area.is_tab_dirty(tab) && seen.insert(tab.uri.clone()))
            .map(|(group_id, tab)| (group_id, tab.uri.clone()))
            .collect()
    }

    /// Whether `files.autoSave` saves `uri` instead of asking. A window closing saves with
    /// any mode; closing an editor only when the save would be immediate.
    fn auto_saves(&self, uri: &str, window_closing: bool) -> bool {
        if uri.starts_with("untitled:") {
            return false;
        }
        let mode = self
            .config
            .get::<String>("files.autoSave")
            .or_else(|| self.config.get::<String>("editor.autoSave"))
            .unwrap_or_default();
        match mode.as_str() {
            "onFocusChange" | "onWindowChange" => true,
            "afterDelay" => {
                window_closing
                    || self
                        .config
                        .get::<u64>("files.autoSaveDelay")
                        .unwrap_or(1000)
                        <= 1000
            }
            _ => false,
        }
    }

    fn tab_index(&self, group_id: usize, uri: &str) -> Option<usize> {
        self.view
            .editor_area
            .model
            .group_by_id(group_id)?
            .tabs
            .iter()
            .position(|tab| tab.uri == uri)
    }

    pub(super) fn focus_tab(&mut self, group_id: usize, uri: &str) -> bool {
        let Some(index) = self.tab_index(group_id, uri) else {
            return false;
        };
        self.view.editor_area.focus_group(group_id);
        if let Some(group) = self.view.editor_area.model.group_by_id_mut(group_id) {
            group.active_tab_index = Some(index);
        }
        self.view.editor_area.sync_editor_focus();
        true
    }

    /// Save the file in this tab, asking where to when it has no path yet.
    fn save_tab(&mut self, group_id: usize, uri: &str) -> bool {
        if !self.focus_tab(group_id, uri) {
            return false;
        }
        let saved = self.save_active_file();
        self.view.editor_area.sync_dirty_states();
        saved
    }

    /// Drop the unsaved changes of `uri` without touching the file.
    fn discard_changes(&mut self, group_id: usize, uri: &str) {
        if uri.starts_with("untitled:") {
            // There is no file to go back to, so the editor goes away.
            let groups: Vec<usize> = self
                .view
                .editor_area
                .model
                .groups
                .iter()
                .map(|g| g.id)
                .collect();
            for group_id in groups {
                self.close_editor_now(group_id, uri);
            }
            return;
        }
        // Reload from disk, so that an app that stays open never shows dropped changes.
        if self.focus_tab(group_id, uri) && self.revert_active_file() {
            return;
        }
        // Notebooks and files that cannot be read again are only marked clean.
        let area = &mut self.view.editor_area;
        area.for_each_editor_for_uri_mut(uri, |editor| {
            if let Some(document) = &editor.document {
                let mut document = document.write();
                document.saved_version_id = document.version_id;
                document.is_dirty = false;
            }
        });
        if let Some(notebook) = area.notebooks.get_mut(uri) {
            notebook.document.is_dirty = false;
        }
        for group in &mut area.model.groups {
            for tab in group.tabs.iter_mut().filter(|tab| tab.uri == uri) {
                tab.is_dirty = false;
            }
        }
        self.backup_service.remove_backup(uri);
    }

    fn close_editor_now(&mut self, group_id: usize, uri: &str) {
        let Some(index) = self.tab_index(group_id, uri) else {
            return;
        };
        self.view.editor_area.close_tab_in_group(group_id, index);
        let still_open_in_any_group = self
            .view
            .editor_area
            .model
            .groups
            .iter()
            .any(|g| g.tabs.iter().any(|t| t.uri == uri));
        if !still_open_in_any_group {
            self.view.search_editors.remove(uri);
            self.view.disassembly_views.remove(uri);
            self.view.memory_views.remove(uri);
            self.diff_backing_paths.remove(uri);
        }
        if self.view.editor_area.any_editor_for_uri(uri).is_none() {
            self.backup_service.remove_backup(uri);
            self.unregister_closed_document_for_autosave(uri);
        }
    }

    fn tab_title(&self, group_id: usize, uri: &str) -> String {
        self.view
            .editor_area
            .model
            .group_by_id(group_id)
            .and_then(|g| g.tabs.iter().find(|tab| tab.uri == uri))
            .map_or_else(|| uri.to_string(), |tab| tab.title.clone())
    }

    fn show_save_prompt(&mut self, group_id: usize, uri: &str) {
        self.focus_tab(group_id, uri);
        self.view.focused_region = FocusedRegion::Editor;
        let name = self.tab_title(group_id, uri);
        self.view.notifications.push_builtin_modal(
            &prompt_id(SAVE_PROMPT),
            NotificationSeverity::Warning,
            &format!("Do you want to save the changes you made to {name}?"),
            Some(LOST_CHANGES),
            &["Save", "Don't Save", "Cancel"],
        );
    }

    fn show_save_all_prompt(&mut self, unsaved: Vec<(usize, String)>, then: AfterSaveAll) {
        let Some((first_group, first_uri)) = unsaved.first().cloned() else {
            return;
        };
        self.pending_closes = PendingCloses::default();
        self.view
            .notifications
            .dismiss_local(&prompt_id(SAVE_PROMPT));
        self.focus_tab(first_group, &first_uri);
        let names: Vec<String> = unsaved
            .iter()
            .map(|(group_id, uri)| self.tab_title(*group_id, uri))
            .collect();
        let (message, detail, save) = if let [name] = names.as_slice() {
            (
                format!("Do you want to save the changes you made to {name}?"),
                LOST_CHANGES.to_string(),
                "Save",
            )
        } else {
            let mut listed: Vec<String> = names.iter().take(MAX_CONFIRM_FILES).cloned().collect();
            match names.len().saturating_sub(MAX_CONFIRM_FILES) {
                0 => {}
                1 => listed.push("...1 additional file not shown".to_string()),
                more => listed.push(format!("...{more} additional files not shown")),
            }
            (
                format!(
                    "Do you want to save the changes to the following {} files?",
                    names.len()
                ),
                format!("{}\n\n{LOST_CHANGES}", listed.join("\n")),
                "Save All",
            )
        };
        self.save_all_prompt = Some(SaveAllPrompt { unsaved, then });
        self.view.notifications.push_builtin_modal(
            &prompt_id(SAVE_ALL_PROMPT),
            NotificationSeverity::Warning,
            &message,
            Some(&detail),
            &[save, "Don't Save", "Cancel"],
        );
    }

    /// Save the tab and close it. Returns `false` when nothing was saved.
    fn save_before_close(&mut self, group_id: usize, uri: &str) -> bool {
        if !self.focus_tab(group_id, uri) {
            return true;
        }
        let save_as = self.active_needs_save_as();
        if !self.save_active_file() {
            return false;
        }
        if !save_as {
            self.close_editor_now(group_id, uri);
            return true;
        }
        // Save As leaves the file open under its new name.
        let group_id = self.view.editor_area.model.active_group_id();
        let saved_uri = self
            .view
            .editor_area
            .model
            .current_group_ref()
            .active_tab()
            .map(|tab| tab.uri.clone());
        if let Some(saved_uri) = saved_uri {
            if !self
                .view
                .editor_area
                .close_loses_changes(group_id, &saved_uri)
            {
                self.close_editor_now(group_id, &saved_uri);
            }
        }
        true
    }

    /// An untitled editor has to be given a path before it can be saved.
    pub(super) fn active_needs_save_as(&self) -> bool {
        let area = &self.view.editor_area;
        let Some(tab) = area.model.current_group_ref().active_tab() else {
            return false;
        };
        if !tab.uri.starts_with("untitled:") {
            return false;
        }
        match area.active_editor() {
            Some(editor) => editor
                .document
                .as_ref()
                .is_some_and(|d| d.read().path.is_none()),
            None => area
                .active_notebook()
                .is_some_and(|notebook| notebook.document.path.is_none()),
        }
    }

    /// "Save As" for the active notebook.
    pub(super) fn save_active_notebook_as(&mut self) -> bool {
        let Some(tab) = self
            .view
            .editor_area
            .model
            .current_group_ref()
            .active_tab()
            .cloned()
        else {
            return false;
        };
        let Some(notebook) = self.view.editor_area.active_notebook() else {
            return false;
        };
        let Ok(json) = notebook.document.to_ipynb_json() else {
            return false;
        };
        let existing = notebook.document.path.clone();
        let options = FileDialogOptions {
            title: Some("Save As".to_string()),
            default_directory: existing
                .as_ref()
                .and_then(|p| p.parent().map(Path::to_path_buf))
                .or_else(|| {
                    self.view
                        .workspace
                        .folders()
                        .first()
                        .map(|f| f.path.clone())
                }),
            default_file_name: Some(
                existing
                    .as_ref()
                    .and_then(|p| p.file_name())
                    .map_or_else(|| tab.title.clone(), |n| n.to_string_lossy().into_owned()),
            ),
            ..Default::default()
        };
        let Some(picked) = self.file_dialog_backend.pick_save_file(&options) else {
            return false;
        };
        let mut target = rustcode_platform::strip_windows_verbatim_prefix(picked);
        if target.extension().is_none() {
            target.set_extension("ipynb");
        }
        if self.file_system.write_atomic_sync(&target, &json).is_err() {
            return false;
        }
        let replaced = existing
            .as_ref()
            .is_some_and(|old| rustcode_platform::paths_equivalent(old, &target));
        if !replaced {
            // An editor already showing the target holds what was just overwritten.
            self.view.editor_area.close_tabs_for_path(&target);
            self.view.editor_area.retarget_tab(&tab.uri, &target);
        }
        let new_uri = self
            .view
            .editor_area
            .find_open_tab_uri_for_path(&target)
            .unwrap_or_else(|| tab.uri.clone());
        if let Some(notebook) = self.view.editor_area.notebooks.get_mut(&new_uri) {
            notebook.document.is_dirty = false;
        }
        self.backup_service.remove_backup(&tab.uri);
        self.view.editor_area.sync_dirty_states();
        self.sync_document_lifecycle();
        true
    }
}
