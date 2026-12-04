//! Closing editors, asking first when that would drop unsaved changes.

use super::*;
use rustcode_ext_host::window::NotificationSeverity;

pub(super) const SAVE_PROMPT_ID: &str = "builtin:saveBeforeClose";

/// Tabs still to be closed. The first one is waiting for an answer while the prompt is up.
#[derive(Debug, Default)]
pub(super) struct PendingCloses {
    /// `(group id, uri)` in closing order.
    tabs: VecDeque<(usize, String)>,
    /// Tab to bring back to the front once done.
    keep_active: Option<(usize, String)>,
}

impl WorkbenchWindow {
    /// Close `tabs`, given as `(group id, uri)`, one after the other.
    pub(super) fn close_editors(
        &mut self,
        tabs: Vec<(usize, String)>,
        keep_active: Option<(usize, String)>,
    ) {
        self.pending_closes = PendingCloses {
            tabs: tabs.into(),
            keep_active,
        };
        self.continue_closing();
    }

    /// Apply the button pressed in the prompt; `None` when it was dismissed.
    pub(super) fn answer_save_prompt(&mut self, answer: Option<&str>) {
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

    fn continue_closing(&mut self) {
        while let Some((group_id, uri)) = self.pending_closes.tabs.front().cloned() {
            if self.confirm_dirty_close && self.view.editor_area.close_loses_changes(group_id, &uri)
            {
                self.show_save_prompt(group_id, &uri);
                break;
            }
            self.close_editor_now(group_id, &uri);
            self.pending_closes.tabs.pop_front();
        }
        if self.pending_closes.tabs.is_empty() {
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

    fn tab_index(&self, group_id: usize, uri: &str) -> Option<usize> {
        self.view
            .editor_area
            .model
            .group_by_id(group_id)?
            .tabs
            .iter()
            .position(|tab| tab.uri == uri)
    }

    fn focus_tab(&mut self, group_id: usize, uri: &str) -> bool {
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

    fn close_editor_now(&mut self, group_id: usize, uri: &str) {
        let Some(index) = self.tab_index(group_id, uri) else {
            return;
        };
        self.view.editor_area.close_tab_in_group(group_id, index);
        if self.view.editor_area.any_editor_for_uri(uri).is_none() {
            self.backup_service.remove_backup(uri);
        }
    }

    fn show_save_prompt(&mut self, group_id: usize, uri: &str) {
        self.focus_tab(group_id, uri);
        self.view.focused_region = FocusedRegion::Editor;
        let name = self
            .view
            .editor_area
            .model
            .current_group_ref()
            .active_tab()
            .map(|tab| tab.title.clone())
            .unwrap_or_else(|| uri.to_string());
        self.view.notifications.push_builtin_modal(
            SAVE_PROMPT_ID,
            NotificationSeverity::Warning,
            &format!("Save changes to {name}?"),
            Some("Your changes will be lost if you don't save them."),
            &["Save", "Don't Save", "Cancel"],
        );
    }

    /// Save the tab and close it. Returns `false` when nothing was saved.
    fn save_before_close(&mut self, group_id: usize, uri: &str) -> bool {
        if !self.focus_tab(group_id, uri) {
            return true;
        }
        if !uri.starts_with("untitled:") {
            if !self.save_active_file() {
                return false;
            }
            self.close_editor_now(group_id, uri);
            return true;
        }
        if !self.save_active_file_as() {
            return false;
        }
        // Save As leaves the file open under its new name.
        let saved_tab = self
            .view
            .editor_area
            .model
            .current_group_ref()
            .active_tab()
            .map(|tab| {
                (
                    self.view.editor_area.model.active_group_id(),
                    tab.uri.clone(),
                )
            });
        if let Some((group_id, saved_uri)) = saved_tab {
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
}
