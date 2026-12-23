//! Breakpoints kept per workspace across restarts, as VS Code does (hand-test notes N4):
//! line breakpoints with their enabled flag, condition, hit count and log message, function
//! breakpoints, exception filters and the global "activate breakpoints" switch.

use super::*;
use serde_json::Value;

const BREAKPOINTS_MEMENTO_EXT: &str = "rustcode.debug";
const BREAKPOINTS_MEMENTO_KEY: &str = "breakpoints";

fn same_document(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    let as_path = |s: &str| {
        if rustcode_platform::is_file_uri(s) {
            rustcode_platform::file_uri_to_path(s)
        } else {
            PathBuf::from(s)
        }
    };
    rustcode_platform::paths_equivalent(&as_path(a), &as_path(b))
}

impl WorkbenchWindow {
    /// Load this workspace's saved breakpoints when the workspace changed, save the current
    /// ones when they changed, and show them in the gutter of editors opened since.
    pub(super) fn sync_persisted_breakpoints(&mut self) {
        let key = self.workspace_banner_storage_key();
        let loaded_for_this_workspace = self
            .persisted_breakpoints
            .as_ref()
            .is_some_and(|(k, _)| *k == key);
        if !loaded_for_this_workspace {
            self.restore_persisted_breakpoints(key);
        } else {
            let sidebar = &self.view.debug_sidebar;
            let snapshot = sidebar
                .breakpoints_state
                .persisted_snapshot(&sidebar.session.breakpoints);
            if self.persisted_breakpoints.as_ref().map(|(_, v)| v) != Some(&snapshot) {
                let _ = self.storage_backend.memento_update(
                    MementoScope::Workspace(key.clone()),
                    BREAKPOINTS_MEMENTO_EXT,
                    BREAKPOINTS_MEMENTO_KEY,
                    Some(snapshot.clone()),
                );
                self.persisted_breakpoints = Some((key, snapshot));
            }
        }
        self.show_breakpoints_in_new_editors();
    }

    fn restore_persisted_breakpoints(&mut self, key: String) {
        let saved = self
            .storage_backend
            .memento_get(
                MementoScope::Workspace(key.clone()),
                BREAKPOINTS_MEMENTO_EXT,
                BREAKPOINTS_MEMENTO_KEY,
            )
            .ok()
            .flatten();
        if let Some(saved) = saved.as_ref() {
            let legacy = self
                .view
                .debug_sidebar
                .breakpoints_state
                .restore_persisted(saved);
            self.view.debug_sidebar.session.breakpoints = legacy;
            self.view
                .editor_area
                .for_each_editor_mut(|_, editor| editor.breakpoints.clear());
        }
        // Nothing saved yet: keep what is in memory; the next sync saves it for this workspace.
        self.persisted_breakpoints = Some((key, saved.unwrap_or(Value::Null)));
    }

    /// The gutter of an editor opened after the breakpoints were restored shows them.
    fn show_breakpoints_in_new_editors(&mut self) {
        let legacy = &self.view.debug_sidebar.session.breakpoints;
        if legacy.values().all(Vec::is_empty) {
            return;
        }
        self.view.editor_area.for_each_editor_mut(|uri, editor| {
            if !editor.breakpoints.is_empty() {
                return;
            }
            for (path, bps) in legacy {
                if !bps.is_empty() && same_document(uri, path) {
                    editor
                        .breakpoints
                        .extend(bps.iter().map(|b| b.line as usize));
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustcode_platform::storage::InMemoryStorageBackend;

    fn window(storage: &Arc<dyn StorageBackend>, root: &Path) -> WorkbenchWindow {
        let mut win = WorkbenchWindow::default().with_storage_backend(Arc::clone(storage));
        win.open_workspace(root);
        win
    }

    /// Hand-test notes N4: F9 on a line, close, open again: the breakpoint (with its
    /// enabled flag, condition and log message) is still there.
    #[test]
    fn breakpoints_survive_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("app.py");
        std::fs::write(
            &file,
            (1..=30)
                .map(|i| format!("x{i} = {i}\n"))
                .collect::<String>(),
        )
        .unwrap();
        let storage: Arc<dyn StorageBackend> = Arc::new(InMemoryStorageBackend::new());
        {
            let mut win = window(&storage, dir.path());
            win.open_path(&file, false);
            let ed = win.view.editor_area.active_editor_mut().unwrap();
            ed.jump_to_position_and_unfold(Position::new(20, 0));
            win.handle_builtin_command_effects("editor.debug.action.toggleBreakpoint");
            let ed = win.view.editor_area.active_editor_mut().unwrap();
            ed.jump_to_position_and_unfold(Position::new(4, 0));
            win.handle_builtin_command_effects("editor.debug.action.toggleBreakpoint");
            let state = &mut win.view.debug_sidebar.breakpoints_state;
            let line5 = state
                .source_breakpoints
                .iter()
                .find(|b| b.line == 5)
                .unwrap()
                .id;
            state.toggle_source_enabled(line5);
            let line21 = state
                .source_breakpoints
                .iter_mut()
                .find(|b| b.line == 21)
                .unwrap();
            line21.condition = Some("x > 1".to_string());
            line21.log_message = Some("x = {x}".to_string());
            state.add_function_breakpoint("main");
            win.sync_persisted_breakpoints();
        }

        let mut win = window(&storage, dir.path());
        let state = &win.view.debug_sidebar.breakpoints_state;
        let mut lines: Vec<(u32, bool)> = state
            .source_breakpoints
            .iter()
            .map(|b| (b.line, b.enabled))
            .collect();
        lines.sort();
        assert_eq!(lines, vec![(5, false), (21, true)]);
        let line21 = state
            .source_breakpoints
            .iter()
            .find(|b| b.line == 21)
            .unwrap();
        assert_eq!(line21.condition.as_deref(), Some("x > 1"));
        assert_eq!(line21.log_message.as_deref(), Some("x = {x}"));
        assert_eq!(state.function_breakpoints[0].name, "main");
        assert_eq!(
            win.view
                .debug_sidebar
                .session
                .breakpoints
                .values()
                .flatten()
                .count(),
            2
        );

        // The red dots come back when the file is opened again.
        win.open_path(&file, false);
        win.sync_persisted_breakpoints();
        let ed = win.view.editor_area.active_editor().unwrap();
        let mut dots: Vec<usize> = ed.breakpoints.iter().copied().collect();
        dots.sort();
        assert_eq!(dots, vec![5, 21]);
    }

    #[test]
    fn removed_breakpoints_stay_removed_and_other_folders_are_separate() {
        let dir = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.js");
        std::fs::write(&file, "a\nb\nc\n").unwrap();
        let storage: Arc<dyn StorageBackend> = Arc::new(InMemoryStorageBackend::new());
        {
            let mut win = window(&storage, dir.path());
            win.open_path(&file, false);
            win.handle_builtin_command_effects("editor.debug.action.toggleBreakpoint");
            win.sync_persisted_breakpoints();
            win.handle_builtin_command_effects("editor.debug.action.toggleBreakpoint");
            win.sync_persisted_breakpoints();
        }
        let win = window(&storage, dir.path());
        assert!(win
            .view
            .debug_sidebar
            .breakpoints_state
            .source_breakpoints
            .is_empty());

        {
            let mut win = window(&storage, dir.path());
            win.open_path(&file, false);
            win.handle_builtin_command_effects("editor.debug.action.toggleBreakpoint");
            win.sync_persisted_breakpoints();
        }
        let win = window(&storage, other.path());
        assert!(win
            .view
            .debug_sidebar
            .session
            .breakpoints
            .values()
            .all(Vec::is_empty));
    }
}
