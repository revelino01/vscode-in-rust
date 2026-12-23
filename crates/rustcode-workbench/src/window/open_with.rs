//! Explorer "Open With..." and "Open Timeline".
//!
//! Open With lists the editors that can show a file, as VS Code's `explorer.openWith` does,
//! and reopens the file in the one picked, in place of its current editor. Open Timeline
//! (`files.openTimeline`) shows the Timeline for a file without opening it.

use super::*;
use serde_json::{json, Value};

pub(super) const OPEN_WITH_PICK: &str = "builtin:openWith";

/// The editors RustCode has for files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FileEditorKind {
    Text,
    Hex,
    ImagePreview,
    MarkdownPreview,
}

impl FileEditorKind {
    fn id(self) -> &'static str {
        match self {
            Self::Text => "default",
            Self::Hex => "rustcode.hexViewer",
            Self::ImagePreview => "imagePreview.previewEditor",
            Self::MarkdownPreview => "vscode.markdown.preview.editor",
        }
    }

    fn from_id(id: &str) -> Option<Self> {
        [
            Self::Text,
            Self::Hex,
            Self::ImagePreview,
            Self::MarkdownPreview,
        ]
        .into_iter()
        .find(|kind| kind.id() == id)
    }

    fn label(self) -> &'static str {
        match self {
            Self::Text => "Text Editor",
            Self::Hex => "Hex Viewer",
            Self::ImagePreview => "Image Preview",
            Self::MarkdownPreview => "Markdown Preview",
        }
    }

    fn description(self) -> &'static str {
        match self {
            Self::Hex => "Built-in, read-only",
            _ => "Built-in",
        }
    }
}

fn is_markdown_path(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
        ["md", "markdown", "mdown", "mkd", "mkdn"]
            .iter()
            .any(|m| e.eq_ignore_ascii_case(m))
    })
}

/// The editors that can open `path`, in the order Open With lists them.
pub(crate) fn editors_for_path(path: &Path) -> Vec<FileEditorKind> {
    let mut kinds = vec![FileEditorKind::Text];
    if crate::image_preview::is_image_path(path) {
        kinds.push(FileEditorKind::ImagePreview);
    }
    if is_markdown_path(path) {
        kinds.push(FileEditorKind::MarkdownPreview);
    }
    kinds.push(FileEditorKind::Hex);
    kinds
}

impl WorkbenchWindow {
    /// The file the Explorer context menu was opened on, or the selected one.
    fn explorer_context_file(&self) -> Option<PathBuf> {
        self.active_context_path
            .clone()
            .or_else(|| self.view.explorer.model.selected_path.clone())
            .filter(|p| p.is_file())
    }

    /// The editor that shows `uri` now, if it is open.
    fn current_editor_kind(&self, uri: &str) -> Option<FileEditorKind> {
        let area = &self.view.editor_area;
        if area.image_previews.contains_key(uri) {
            return Some(FileEditorKind::ImagePreview);
        }
        let editor = area.any_editor_for_uri(uri)?;
        let binary = editor
            .document
            .as_ref()
            .is_some_and(|doc| doc.read().is_binary);
        Some(if binary {
            FileEditorKind::Hex
        } else {
            FileEditorKind::Text
        })
    }

    /// `explorer.openWith`: "Select editor for '<name>'".
    pub(super) fn show_open_with_picker(&mut self) {
        let Some(path) = self.explorer_context_file() else {
            return;
        };
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let current = self.current_editor_kind(&rustcode_platform::path_to_file_uri(&path));
        let items: Vec<Value> = editors_for_path(&path)
            .into_iter()
            .map(|kind| {
                let description = if Some(kind) == current {
                    format!("Active · {}", kind.description())
                } else {
                    kind.description().to_string()
                };
                json!({
                    "label": kind.label(),
                    "description": description,
                    "editorId": kind.id(),
                    "path": path.to_string_lossy(),
                })
            })
            .collect();
        self.show_pick(
            OPEN_WITH_PICK,
            &format!("Select editor for '{name}'"),
            items,
        );
    }

    pub(super) fn apply_open_with_pick(&mut self, value: &Value) {
        let text = |key: &str| value.get(key).and_then(Value::as_str);
        let (Some(path), Some(kind)) = (
            text("path").map(PathBuf::from),
            text("editorId").and_then(FileEditorKind::from_id),
        ) else {
            return;
        };
        self.open_path_with(&path, kind);
    }

    /// Open `path` in the editor `kind`, replacing the editor it has in place.
    pub(crate) fn open_path_with(&mut self, path: &Path, kind: FileEditorKind) -> bool {
        let uri = rustcode_platform::path_to_file_uri(path);
        let title = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("untitled")
            .to_string();
        let current = self.current_editor_kind(&uri);
        if current == Some(kind) {
            return self.activate_uri(&uri);
        }
        let dirty = self
            .view
            .editor_area
            .any_editor_for_uri(&uri)
            .is_some_and(|ed| ed.is_dirty());
        if dirty && kind != FileEditorKind::MarkdownPreview {
            self.view.notifications.push_builtin_info(
                "builtin:openWithDirty",
                &format!("Save '{title}' before opening it in another editor."),
                &[],
            );
            return false;
        }

        if kind == FileEditorKind::MarkdownPreview {
            let markdown = match std::fs::read_to_string(path) {
                Ok(text) => text,
                Err(err) => {
                    self.view.notifications.push_builtin_info(
                        "builtin:openWith",
                        &format!("Unable to open '{title}': {err}"),
                        &[],
                    );
                    return false;
                }
            };
            let preview_uri = format!("{}{uri}", crate::markdown_preview::MARKDOWN_PREVIEW_SCHEME);
            let theme = self.theme.resolved_theme_for_config(&self.config);
            self.view.editor_area.open_markdown_preview(
                &preview_uri,
                &format!("Preview {title}"),
                &markdown,
                path.parent().map(Path::to_path_buf),
                Some(theme),
                false,
            );
            self.view.focused_region = FocusedRegion::Editor;
            return true;
        }

        // Drop the view the file has now; its tab stays where it is.
        self.view.editor_area.drop_views_for_uri(&uri);

        match kind {
            FileEditorKind::ImagePreview => {
                self.view
                    .editor_area
                    .open_image_preview(&uri, &title, path, false);
            }
            FileEditorKind::Hex => {
                let bytes = match std::fs::read(path) {
                    Ok(bytes) => bytes,
                    Err(err) => {
                        self.view.notifications.push_builtin_info(
                            "builtin:openWith",
                            &format!("Unable to open '{title}': {err}"),
                            &[],
                        );
                        return false;
                    }
                };
                let doc = TextDocument::from_binary_bytes(bytes, Some(path.to_path_buf()));
                self.open_binary_document_viewer(&uri, &title, doc, false);
            }
            FileEditorKind::Text => {
                let auto_guess = self
                    .config
                    .get_for_resource::<bool>("files.autoGuessEncoding", Some(path))
                    .unwrap_or(false);
                match TextDocument::open_or_binary_sync(&self.file_system, path, None, auto_guess) {
                    // A binary file has no text to show: the hex dump is the safe view.
                    Ok(doc) if doc.is_binary => {
                        self.open_binary_document_viewer(&uri, &title, doc, false);
                    }
                    Ok(doc) => {
                        let content = doc.text();
                        let encoding = doc.encoding();
                        self.open_file(&uri, &title, &content, false);
                        self.view
                            .editor_area
                            .for_each_editor_for_uri_mut(&uri, |ed| {
                                if let Some(d) = &ed.document {
                                    d.write().encoding = encoding;
                                }
                            });
                    }
                    Err(err) => {
                        self.view.notifications.push_builtin_info(
                            "builtin:openWith",
                            &format!("Unable to open '{title}': {err}"),
                            &[],
                        );
                        return false;
                    }
                }
            }
            FileEditorKind::MarkdownPreview => unreachable!("handled above"),
        }
        self.view.focused_region = FocusedRegion::Editor;
        self.sync_window_title();
        self.sync_live_status_bar_items();
        true
    }

    /// `files.openTimeline`: show the Timeline for the Explorer's file. It follows the active
    /// editor again once that changes, as in VS Code.
    pub(super) fn open_timeline_for_explorer_file(&mut self) {
        let Some(path) = self.explorer_context_file() else {
            return;
        };
        self.open_timeline_for(&path);
    }

    pub(crate) fn open_timeline_for(&mut self, path: &Path) {
        let active_uri = self
            .view
            .editor_area
            .model
            .current_group_ref()
            .active_tab()
            .map(|t| t.uri.clone());
        self.ensure_local_history_store();
        let commits = self
            .view
            .scm_view
            .git_backend
            .clone()
            .map(|backend| {
                let root = self.view.scm_view.repo.root.clone();
                let rel = rustcode_platform::path_strip_prefix(path, &root)
                    .unwrap_or_else(|| path.to_path_buf());
                backend.file_history(&rel, 50).unwrap_or_default()
            })
            .unwrap_or_default();
        self.git_jobs.history = None;
        self.last_timeline_file = Some(path.to_path_buf());
        let explorer = &mut self.view.explorer;
        explorer.set_timeline(Some(path.to_path_buf()), commits);
        explorer.timeline.opened_for = Some((path.to_path_buf(), active_uri));
        explorer.show_timeline = true;
        explorer.timeline.collapsed = false;
        self.handle_builtin_command_effects("workbench.view.explorer");
    }

    /// Whether the Timeline was opened for a file of its own while the active editor is still
    /// the one it was opened with, so following the active editor waits.
    pub(super) fn timeline_held_for_other_file(&mut self, active_uri: Option<&str>) -> bool {
        let Some((_, opened_with)) = &self.view.explorer.timeline.opened_for else {
            return false;
        };
        if opened_with.as_deref() == active_uri {
            return true;
        }
        self.view.explorer.timeline.opened_for = None;
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_with_lists_editors_that_fit_the_file() {
        let labels = |name: &str| -> Vec<&'static str> {
            editors_for_path(Path::new(name))
                .into_iter()
                .map(FileEditorKind::label)
                .collect()
        };
        assert_eq!(labels("a.rs"), vec!["Text Editor", "Hex Viewer"]);
        assert_eq!(
            labels("logo.PNG"),
            vec!["Text Editor", "Image Preview", "Hex Viewer"]
        );
        assert_eq!(
            labels("README.md"),
            vec!["Text Editor", "Markdown Preview", "Hex Viewer"]
        );
    }

    #[test]
    fn open_with_reopens_the_file_in_the_picked_editor_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("notes.txt");
        std::fs::write(&file, "hello\n").unwrap();
        let other = dir.path().join("other.txt");
        std::fs::write(&other, "x\n").unwrap();
        let mut window = WorkbenchWindow::default();
        window.open_workspace(dir.path());
        window.open_path(&file, false);
        window.open_path(&other, false);
        let uri = rustcode_platform::path_to_file_uri(&file);

        window.active_context_path = Some(file.clone());
        window.handle_builtin_command_effects("explorer.openWith");
        assert!(window.view.prompt_overlay.is_open());
        window.view.prompt_overlay.close_local_prompt();

        assert!(window.open_path_with(&file, FileEditorKind::Hex));
        let group = window.view.editor_area.model.current_group_ref();
        let uris: Vec<&str> = group.tabs.iter().map(|t| t.uri.as_str()).collect();
        assert_eq!(uris.iter().filter(|u| **u == uri).count(), 1);
        assert_eq!(uris[0], uri, "the tab keeps its place");
        assert_eq!(group.active_tab().unwrap().uri, uri);
        let editor = window.view.editor_area.any_editor_for_uri(&uri).unwrap();
        assert!(editor.is_read_only);
        assert!(
            editor.text().contains("68 65 6c 6c 6f") || editor.text().contains("68 65 6C 6C 6F")
        );

        assert!(window.open_path_with(&file, FileEditorKind::Text));
        let editor = window.view.editor_area.any_editor_for_uri(&uri).unwrap();
        assert_eq!(editor.text(), "hello\n");
        assert!(!editor.is_read_only);
    }

    #[test]
    fn open_timeline_shows_the_file_until_the_active_editor_changes() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.txt");
        let b = dir.path().join("b.txt");
        std::fs::write(&a, "a\n").unwrap();
        std::fs::write(&b, "b\n").unwrap();
        let mut window = WorkbenchWindow::default();
        window.set_local_history_root(dir.path().join("History"));
        window.open_workspace(dir.path());
        window.open_path(&a, false);
        window.view.explorer.show_timeline = false;

        window.active_context_path = Some(b.clone());
        window.handle_builtin_command_effects("files.openTimeline");
        assert!(window.view.explorer.show_timeline);
        assert!(!window.view.explorer.timeline.collapsed);
        assert_eq!(
            window.view.explorer.timeline.file_path.as_deref(),
            Some(b.as_path())
        );
        assert_eq!(
            window.view.layout.active_sidebar_view,
            "workbench.view.explorer"
        );
        window.sync_git_blame_and_timeline();
        assert_eq!(
            window.view.explorer.timeline.file_path.as_deref(),
            Some(b.as_path())
        );

        // Another editor takes over: the Timeline follows it again.
        let other = dir.path().join("c.txt");
        std::fs::write(&other, "c\n").unwrap();
        window.open_path(&other, false);
        window.sync_git_blame_and_timeline();
        assert_eq!(
            window.view.explorer.timeline.file_path.as_deref(),
            Some(other.as_path())
        );
    }
}
