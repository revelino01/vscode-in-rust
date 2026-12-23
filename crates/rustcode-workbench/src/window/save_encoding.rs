//! Saving text that the file's encoding cannot store.
//!
//! A save that would have to drop or replace characters (for example `日本` in a
//! Windows-1252 file) writes nothing. Instead a notification offers to save the file as
//! UTF-8, or to cancel and leave the file and its unsaved changes as they are.

use super::*;
use rustcode_editor::UnencodableText;
use rustcode_ext_host::window::NotificationSeverity;
use rustcode_platform::fs::{FileMetadata, FileSystemError};

/// Notification id prefix for a failed save; the file's URI follows.
pub(super) const UNENCODABLE_SAVE_PREFIX: &str = "builtin:saveUnencodable:";
/// Same, for a failed "Save As".
pub(super) const UNENCODABLE_SAVE_AS_PREFIX: &str = "builtin:saveAsUnencodable:";
pub(super) const SAVE_AS_UTF8: &str = "Save as UTF-8";
const CANCEL: &str = "Cancel";

impl WorkbenchWindow {
    /// When `err` says the text does not fit the file's encoding, ask what to do and return
    /// `true`. `uri` names the editor the save was for when the error names no file.
    pub(super) fn prompt_unencodable_save(&mut self, err: &FileSystemError, uri: Option<&str>) -> bool {
        let Some(unencodable) = UnencodableText::from_save_error(err) else {
            return false;
        };
        let uri = unencodable
            .path
            .as_deref()
            .and_then(|p| self.view.editor_area.find_open_tab_uri_for_path(p))
            .or_else(|| uri.map(str::to_string));
        let Some(uri) = uri else {
            return false;
        };
        self.unencodable_save_declined.remove(&uri);
        self.push_unencodable_prompt(UNENCODABLE_SAVE_PREFIX, &uri, unencodable);
        true
    }

    /// Before "Save As" writes `content` in `encoding`, check that it fits. Returns `false`
    /// (and asks) when it does not.
    pub(super) fn check_save_as_encoding(
        &mut self,
        uri: &str,
        content: &str,
        encoding: TextEncoding,
    ) -> bool {
        match encoding.try_encode(content) {
            Ok(_) => true,
            Err(unencodable) => {
                self.push_unencodable_prompt(UNENCODABLE_SAVE_AS_PREFIX, uri, &unencodable);
                false
            }
        }
    }

    /// Ask about auto-saves that failed because of the encoding, once per file until the
    /// user saves it by hand: auto-save retries after every pause in typing.
    pub(super) fn prompt_unencodable_auto_saves(
        &mut self,
        results: &[Result<FileMetadata, FileSystemError>],
    ) {
        for err in results.iter().filter_map(|r| r.as_ref().err()) {
            let Some(unencodable) = UnencodableText::from_save_error(err) else {
                continue;
            };
            let Some(uri) = unencodable
                .path
                .as_deref()
                .and_then(|p| self.view.editor_area.find_open_tab_uri_for_path(p))
            else {
                continue;
            };
            if self.unencodable_save_declined.contains(&uri) {
                continue;
            }
            self.push_unencodable_prompt(UNENCODABLE_SAVE_PREFIX, &uri, unencodable);
        }
    }

    fn push_unencodable_prompt(&mut self, prefix: &str, uri: &str, unencodable: &UnencodableText) {
        let name = self
            .view
            .editor_area
            .model
            .groups
            .iter()
            .flat_map(|g| g.tabs.iter())
            .find(|t| t.uri == uri)
            .map(|t| t.title.clone())
            .unwrap_or_else(|| uri.rsplit('/').next().unwrap_or(uri).to_string());
        let message = format!(
            "'{name}' was not saved: it contains characters that cannot be stored in {} \
             (such as '{}'). Save it as UTF-8 to keep them.",
            unencodable.encoding.label(),
            unencodable.first
        );
        self.view.notifications.push_builtin_toast(
            &format!("{prefix}{uri}"),
            NotificationSeverity::Warning,
            &message,
            None,
            &[SAVE_AS_UTF8, CANCEL],
        );
    }

    /// The answer to the prompt with notification id `id`; `None` when it was dismissed.
    pub(super) fn answer_unencodable_save_prompt(&mut self, id: &str, choice: Option<&str>) {
        self.view.notifications.dismiss_local(id);
        let (save_as, uri) = if let Some(uri) = id.strip_prefix(UNENCODABLE_SAVE_AS_PREFIX) {
            (true, uri.to_string())
        } else if let Some(uri) = id.strip_prefix(UNENCODABLE_SAVE_PREFIX) {
            (false, uri.to_string())
        } else {
            return;
        };
        if choice != Some(SAVE_AS_UTF8) {
            self.unencodable_save_declined.insert(uri);
            return;
        }
        self.unencodable_save_declined.remove(&uri);
        let group_id = self
            .view
            .editor_area
            .model
            .groups
            .iter()
            .find(|g| g.tabs.iter().any(|t| t.uri == uri))
            .map(|g| g.id);
        let Some(group_id) = group_id else {
            return;
        };
        if !self.focus_tab(group_id, &uri) {
            return;
        }
        if save_as {
            self.view.editor_area.for_each_editor_for_uri_mut(&uri, |ed| {
                if let Some(doc) = &ed.document {
                    doc.write().encoding = TextEncoding::Utf8;
                }
            });
            self.save_active_file_as();
        } else {
            self.set_active_editor_encoding(TextEncoding::Utf8, false);
        }
        self.view.editor_area.sync_dirty_states();
        self.sync_live_status_bar_items();
        self.sync_window_title();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn has_notification(win: &WorkbenchWindow, id: &str) -> bool {
        win.view.notifications.notifications().iter().any(|n| n.id == id)
    }

    fn window_with_latin1_file(dir: &Path) -> (WorkbenchWindow, PathBuf, String) {
        let path = dir.join("latin1-crlf.txt");
        std::fs::write(&path, b"caf\xE9\r\n").unwrap();
        let mut win = WorkbenchWindow::default();
        assert!(win.open_path(&path, false));
        let uri = win
            .view
            .editor_area
            .find_open_tab_uri_for_path(&path)
            .expect("tab is open");
        let editor = win.view.editor_area.active_editor_mut().unwrap();
        assert_eq!(
            editor.document.as_ref().unwrap().read().encoding(),
            TextEncoding::Windows1252
        );
        editor.insert_text("日本");
        (win, path, uri)
    }

    #[test]
    fn save_with_characters_the_encoding_cannot_store_asks_and_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let (mut win, path, uri) = window_with_latin1_file(dir.path());

        assert!(!win.save_active_file());
        assert_eq!(std::fs::read(&path).unwrap(), b"caf\xE9\r\n");
        let id = format!("{UNENCODABLE_SAVE_PREFIX}{uri}");
        assert!(has_notification(&win, &id));
        let editor = win.view.editor_area.active_editor().unwrap();
        assert!(editor.text().starts_with("日本"));
        assert!(editor.document.as_ref().unwrap().read().is_dirty);

        // Save All asks the same way.
        win.view.notifications.dismiss_local(&id);
        win.save_all_editors();
        assert!(has_notification(&win, &id));
        assert_eq!(std::fs::read(&path).unwrap(), b"caf\xE9\r\n");

        // "Save as UTF-8" switches the encoding and saves every character.
        win.answer_unencodable_save_prompt(&id, Some(SAVE_AS_UTF8));
        assert!(!has_notification(&win, &id));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "日本café\r\n");
        let editor = win.view.editor_area.active_editor().unwrap();
        let doc = editor.document.as_ref().unwrap().read();
        assert_eq!(doc.encoding(), TextEncoding::Utf8);
        assert!(!doc.is_dirty);
    }

    #[test]
    fn cancelled_prompt_keeps_changes_and_quiets_auto_save() {
        let dir = tempfile::tempdir().unwrap();
        let (mut win, path, uri) = window_with_latin1_file(dir.path());
        assert!(!win.save_active_file());
        let id = format!("{UNENCODABLE_SAVE_PREFIX}{uri}");
        win.answer_unencodable_save_prompt(&id, Some(CANCEL));
        assert!(!has_notification(&win, &id));
        assert_eq!(std::fs::read(&path).unwrap(), b"caf\xE9\r\n");
        assert!(win
            .view
            .editor_area
            .active_editor()
            .unwrap()
            .document
            .as_ref()
            .unwrap()
            .read()
            .is_dirty);

        // A failed auto-save does not ask again after Cancel.
        let err = TextEncoding::Windows1252
            .try_encode("日")
            .unwrap_err()
            .into_save_error(&path);
        win.prompt_unencodable_auto_saves(&[Err(err)]);
        assert!(!has_notification(&win, &id));
    }
}
