//! Command Palette history ("recently used"), kept across restarts as VS Code does, with
//! `workbench.commandPalette.history` entries (default 50, `0` turns it off).

use super::*;
use rustcode_platform::storage::MementoScope;

const HISTORY_SCOPE_ID: &str = "rustcode.workbench";
const HISTORY_KEY: &str = "commandPalette.mru";
/// VS Code's default for `workbench.commandPalette.history`.
const DEFAULT_HISTORY_LIMIT: usize = 50;

impl WorkbenchWindow {
    /// `workbench.commandPalette.history`: how many recently used commands to keep.
    pub(crate) fn command_palette_history_limit(&self) -> usize {
        self.config
            .get_value("workbench.commandPalette.history")
            .and_then(|v| v.as_u64())
            .map_or(DEFAULT_HISTORY_LIMIT, |n| n as usize)
    }

    /// Read the saved history from global storage, keeping commands run since start-up first.
    pub(crate) fn load_command_palette_history(&mut self) {
        let saved: Vec<String> = self
            .storage_backend
            .memento_get(MementoScope::Global, HISTORY_SCOPE_ID, HISTORY_KEY)
            .ok()
            .flatten()
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default();
        let history = &mut self.view.command_palette_history;
        for id in saved {
            if !history.contains(&id) {
                history.push(id);
            }
        }
        self.trim_command_palette_history();
    }

    /// Apply the history limit and drop entries that are not real commands (Quick Fix rows
    /// share the palette's command mode).
    fn trim_command_palette_history(&mut self) {
        let limit = self.command_palette_history_limit();
        let history = &mut self.view.command_palette_history;
        history.retain(|id| !id.is_empty() && !id.starts_with("quickfix:"));
        history.truncate(limit);
    }

    /// Save the history after a command ran from the palette.
    pub(crate) fn persist_command_palette_history(&mut self) {
        self.trim_command_palette_history();
        let value = serde_json::to_value(&self.view.command_palette_history).ok();
        let _ = self.storage_backend.memento_update(
            MementoScope::Global,
            HISTORY_SCOPE_ID,
            HISTORY_KEY,
            value,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustcode_platform::storage::InMemoryStorageBackend;

    #[test]
    fn palette_history_survives_a_restart_and_honours_its_limit() {
        let storage: Arc<dyn StorageBackend> = Arc::new(InMemoryStorageBackend::new());
        let mut win = WorkbenchWindow::default().with_storage_backend(Arc::clone(&storage));
        for id in [
            "breadcrumbs.toggle",
            "copyFilePath",
            "quickfix:0",
            "breadcrumbs.toggle",
        ] {
            win.view.record_palette_command(id);
            win.persist_command_palette_history();
        }
        assert_eq!(
            win.view.command_palette_history,
            vec!["breadcrumbs.toggle", "copyFilePath"]
        );

        let mut restarted = WorkbenchWindow::default().with_storage_backend(Arc::clone(&storage));
        assert_eq!(
            restarted.view.command_palette_history,
            vec!["breadcrumbs.toggle", "copyFilePath"]
        );

        // The palette opened after a restart lists them under "recently used".
        restarted.open_command_palette();
        let palette = &restarted.view.command_palette.as_ref().unwrap().model;
        let results = palette.results();
        assert_eq!(results[0].label, "recently used");
        assert_eq!(results[1].command_id, "breadcrumbs.toggle");

        // `0` turns the history off.
        restarted
            .config
            .load_user_settings(r#"{ "workbench.commandPalette.history": 0 }"#)
            .unwrap();
        restarted.persist_command_palette_history();
        assert!(restarted.view.command_palette_history.is_empty());
    }
}
