//! Phase 4 live workbench wiring:
//! - `AutoSaveService` registration, edit notifications, default `"off"`, and unregister/close on tab close
//! - Full Phase 4 editor settings sync (`ConfigurationService` with `[language]` overrides -> `EditorView`)
//! - Extension `LanguageConfiguration`, TextMate grammars, and user/extension `SnippetRegistry` sync
//! - Editable `DiffEditorView` live editing, save, inline hunk stage/revert, `Alt+F5`/`Shift+Alt+F5`, Compare Saved/Clipboard
//! - Binary/hex read-only viewer fallback on binary file open
//! - Cross-file `WorkspaceUndoStack` integration (Rename / Apply WorkspaceEdit / Replace All)
//! - Complete M4.2/M4.4 editor navigation, multi-cursor, editing, folding & peek command dispatch

use super::*;
use rustcode_editor::view::{CursorStyle, LineNumbersMode, RenderWhitespace, TransformCaseKind};
use rustcode_editor::{
    AutoSaveConfig, AutoSaveMode, DiffHunkAction, EditorView, MinimapAutohide, MinimapRenderMode,
    MinimapSide, TextEdit, WorkspaceFileEdit, WrappingIndent,
};
use std::time::Duration;

fn parse_wrapping_indent(s: &str) -> WrappingIndent {
    match s.trim().to_ascii_lowercase().as_str() {
        "none" => WrappingIndent::None,
        "indent" => WrappingIndent::Indent,
        "deepindent" => WrappingIndent::DeepIndent,
        _ => WrappingIndent::Same,
    }
}

fn parse_minimap_side(s: &str) -> MinimapSide {
    match s.trim().to_ascii_lowercase().as_str() {
        "left" => MinimapSide::Left,
        _ => MinimapSide::Right,
    }
}

fn parse_minimap_autohide(val: &serde_json::Value) -> MinimapAutohide {
    match val {
        serde_json::Value::Bool(true) => MinimapAutohide::Mouseover,
        serde_json::Value::Bool(false) => MinimapAutohide::Always,
        serde_json::Value::String(s) => match s.trim().to_ascii_lowercase().as_str() {
            "mouseover" | "true" => MinimapAutohide::Mouseover,
            _ => MinimapAutohide::Always,
        },
        _ => MinimapAutohide::Always,
    }
}

fn parse_rulers_value(val: &serde_json::Value) -> Vec<usize> {
    let Some(arr) = val.as_array() else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|item| {
            item.as_u64()
                .map(|n| n as usize)
                .or_else(|| item.get("column").and_then(|c| c.as_u64()).map(|n| n as usize))
        })
        .filter(|&c| c > 0)
        .collect()
}

/// Palette display titles for M4.2 / M4.4 commands handled in this module.
pub(super) fn phase4_command_title(command_id: &str) -> Option<&'static str> {
    Some(match command_id {
        "cursorWordLeft" => "Cursor Word Left",
        "cursorWordLeftSelect" => "Cursor Word Left Select",
        "cursorWordRight" => "Cursor Word Right",
        "cursorWordRightSelect" => "Cursor Word Right Select",
        "deleteWordLeft" => "Delete Word Left",
        "deleteWordRight" => "Delete Word Right",
        "cursorWordPartLeft" => "Cursor Subword Left",
        "cursorWordPartLeftSelect" => "Cursor Subword Left Select",
        "cursorWordPartRight" => "Cursor Subword Right",
        "cursorWordPartRightSelect" => "Cursor Subword Right Select",
        "deleteWordPartLeft" => "Delete Subword Left",
        "deleteWordPartRight" => "Delete Subword Right",
        "cursorPageUp" => "Cursor Page Up",
        "cursorPageUpSelect" => "Cursor Page Up Select",
        "cursorPageDown" => "Cursor Page Down",
        "cursorPageDownSelect" => "Cursor Page Down Select",
        "cursorTop" => "Go to Beginning of File",
        "cursorTopSelect" => "Select to Beginning of File",
        "cursorBottom" => "Go to End of File",
        "cursorBottomSelect" => "Select to End of File",
        "scrollLineUp" => "Scroll Line Up",
        "scrollLineDown" => "Scroll Line Down",
        "expandLineSelection" => "Expand Line Selection",
        "editor.action.insertLineAfter" => "Insert Line Below",
        "editor.action.insertLineBefore" => "Insert Line Above",
        "editor.action.jumpToBracket" => "Go to Bracket",
        "editor.action.joinLines" => "Join Lines",
        "editor.action.sortLinesAscending" => "Sort Lines Ascending",
        "editor.action.sortLinesDescending" => "Sort Lines Descending",
        "editor.action.removeDuplicateLines" => "Delete Duplicate Lines",
        "editor.action.transformToUppercase" => "Transform to Uppercase",
        "editor.action.transformToLowercase" => "Transform to Lowercase",
        "editor.action.transformToTitlecase" => "Transform to Title Case",
        "editor.action.transformToSnakecase" => "Transform to Snake Case",
        "editor.action.transformToCamelcase" => "Transform to Camel Case",
        "editor.action.transformToKebabcase" => "Transform to Kebab Case",
        "editor.action.transpose" => "Transpose Characters around the Cursor",
        "editor.action.toggleOvertypeInsertMode" => "Toggle Overtype/Insert Mode",
        "cursorRedo" => "Cursor Redo",
        "editor.action.blockComment" => "Toggle Block Comment",
        "editor.action.moveSelectionToNextFindMatch" => "Move Last Selection To Next Find Match",
        "editor.action.insertCursorAtEndOfEachLineSelected" => "Add Cursors to Line Ends",
        "cursorColumnSelectUp" => "Column Selection Up",
        "cursorColumnSelectDown" => "Column Selection Down",
        "cursorColumnSelectLeft" => "Column Selection Left",
        "cursorColumnSelectRight" => "Column Selection Right",
        "cursorColumnSelectPageUp" => "Column Selection Page Up",
        "cursorColumnSelectPageDown" => "Column Selection Page Down",
        "editor.action.formatSelection" => "Format Selection",
        "editor.action.trimTrailingWhitespace" => "Trim Trailing Whitespace",
        "editor.action.insertFinalNewline" => "Insert Final Newline",
        "editor.action.trimFinalNewlines" => "Trim Final Newlines",
        "editor.foldLevel1" => "Fold Level 1",
        "editor.foldLevel2" => "Fold Level 2",
        "editor.foldLevel3" => "Fold Level 3",
        "editor.foldLevel4" => "Fold Level 4",
        "editor.foldLevel5" => "Fold Level 5",
        "editor.foldLevel6" => "Fold Level 6",
        "editor.foldLevel7" => "Fold Level 7",
        "editor.foldAllBlockComments" => "Fold All Block Comments",
        "editor.foldAllMarkerRegions" => "Fold All Regions",
        "editor.unfoldAllMarkerRegions" => "Unfold All Regions",
        "editor.foldImports" => "Fold All Imports",
        "editor.foldRecursively" => "Fold Recursively",
        "editor.unfoldRecursively" => "Unfold Recursively",
        "editor.createFoldingRangeFromSelection" => "Create Folding Range from Selection",
        "editor.removeManualFoldingRanges" => "Remove Manual Folding Ranges",
        "editor.action.peekImplementation" => "Peek Implementations",
        "editor.action.peekTypeDefinition" => "Peek Type Definition",
        "editor.action.peekCallHierarchy" => "Peek Call Hierarchy",
        "editor.action.peekTypeHierarchy" => "Peek Type Hierarchy",
        "workbench.action.compareEditor.nextChange" => "Go to Next Difference",
        "workbench.action.compareEditor.previousChange" => "Go to Previous Difference",
        "workbench.action.compareEditor.stageHunk" => "Diff: Stage Selected Hunk",
        "workbench.action.compareEditor.revertHunk" => "Diff: Revert Selected Hunk",
        "workbench.action.compareEditor.toggleInlineView" => "Diff: Toggle Inline View",
        "workbench.action.compareEditor.toggleHideUnchangedRegions" => {
            "Diff: Toggle Collapse Unchanged Regions"
        }
        "workbench.action.files.compareWithSaved" => "File: Compare Active File With Saved",
        "workbench.action.files.compareWithClipboard" => {
            "File: Compare Active File With Clipboard"
        }
        "workbench.action.redoWorkspaceEdit" => "Redo Workspace Edit",
        _ => return None,
    })
}

/// Canonical Phase 4 command IDs registered into the workbench command palette / shortcut table.
pub(super) const PHASE4_COMMAND_IDS: &[&str] = &[
    "cursorWordLeft",
    "cursorWordLeftSelect",
    "cursorWordRight",
    "cursorWordRightSelect",
    "deleteWordLeft",
    "deleteWordRight",
    "cursorWordPartLeft",
    "cursorWordPartLeftSelect",
    "cursorWordPartRight",
    "cursorWordPartRightSelect",
    "deleteWordPartLeft",
    "deleteWordPartRight",
    "cursorPageUp",
    "cursorPageUpSelect",
    "cursorPageDown",
    "cursorPageDownSelect",
    "cursorTop",
    "cursorTopSelect",
    "cursorBottom",
    "cursorBottomSelect",
    "scrollLineUp",
    "scrollLineDown",
    "expandLineSelection",
    "editor.action.insertLineAfter",
    "editor.action.insertLineBefore",
    "editor.action.jumpToBracket",
    "editor.action.joinLines",
    "editor.action.sortLinesAscending",
    "editor.action.sortLinesDescending",
    "editor.action.removeDuplicateLines",
    "editor.action.transformToUppercase",
    "editor.action.transformToLowercase",
    "editor.action.transformToTitlecase",
    "editor.action.transformToSnakecase",
    "editor.action.transformToCamelcase",
    "editor.action.transformToKebabcase",
    "editor.action.transpose",
    "editor.action.toggleOvertypeInsertMode",
    "cursorRedo",
    "editor.action.blockComment",
    "editor.action.moveSelectionToNextFindMatch",
    "editor.action.insertCursorAtEndOfEachLineSelected",
    "cursorColumnSelectUp",
    "cursorColumnSelectDown",
    "cursorColumnSelectLeft",
    "cursorColumnSelectRight",
    "cursorColumnSelectPageUp",
    "cursorColumnSelectPageDown",
    "editor.action.formatSelection",
    "editor.action.trimTrailingWhitespace",
    "editor.action.insertFinalNewline",
    "editor.action.trimFinalNewlines",
    "editor.foldLevel1",
    "editor.foldLevel2",
    "editor.foldLevel3",
    "editor.foldLevel4",
    "editor.foldLevel5",
    "editor.foldLevel6",
    "editor.foldLevel7",
    "editor.foldAllBlockComments",
    "editor.foldAllMarkerRegions",
    "editor.unfoldAllMarkerRegions",
    "editor.foldImports",
    "editor.foldRecursively",
    "editor.unfoldRecursively",
    "editor.createFoldingRangeFromSelection",
    "editor.removeManualFoldingRanges",
    "editor.action.peekDefinition",
    "editor.action.referenceSearch.trigger",
    "editor.action.peekImplementation",
    "editor.action.peekTypeDefinition",
    "editor.action.peekCallHierarchy",
    "editor.action.peekTypeHierarchy",
    "workbench.action.compareEditor.nextChange",
    "workbench.action.compareEditor.previousChange",
    "workbench.action.compareEditor.stageHunk",
    "workbench.action.compareEditor.revertHunk",
    "workbench.action.compareEditor.toggleInlineView",
    "workbench.action.compareEditor.toggleHideUnchangedRegions",
    "workbench.action.files.compareWithSaved",
    "workbench.action.files.compareWithClipboard",
    "workbench.action.undoWorkspaceEdit",
    "workbench.action.redoWorkspaceEdit",
];

impl WorkbenchWindow {
    /// Register default M4.2/M4.4 keybindings (only when no binding already exists for a command)
    /// so keyboard chords work cleanly in standalone `WorkbenchWindow` instances too.
    pub(super) fn register_phase4_default_keybindings(&self) {
        const BINDINGS: &[(&str, &str, Option<&str>)] = &[
            ("ctrl+l", "expandLineSelection", Some("editorTextFocus")),
            ("ctrl+enter", "editor.action.insertLineAfter", Some("editorTextFocus")),
            ("ctrl+shift+enter", "editor.action.insertLineBefore", Some("editorTextFocus")),
            ("ctrl+shift+\\", "editor.action.jumpToBracket", Some("editorTextFocus")),
            ("shift+alt+a", "editor.action.blockComment", Some("editorTextFocus")),
            ("ctrl+k ctrl+d", "editor.action.moveSelectionToNextFindMatch", Some("editorTextFocus")),
            ("shift+alt+i", "editor.action.insertCursorAtEndOfEachLineSelected", Some("editorTextFocus")),
            ("ctrl+k ctrl+1", "editor.foldLevel1", Some("editorTextFocus")),
            ("ctrl+k ctrl+2", "editor.foldLevel2", Some("editorTextFocus")),
            ("ctrl+k ctrl+3", "editor.foldLevel3", Some("editorTextFocus")),
            ("ctrl+k ctrl+4", "editor.foldLevel4", Some("editorTextFocus")),
            ("ctrl+k ctrl+5", "editor.foldLevel5", Some("editorTextFocus")),
            ("ctrl+k ctrl+6", "editor.foldLevel6", Some("editorTextFocus")),
            ("ctrl+k ctrl+7", "editor.foldLevel7", Some("editorTextFocus")),
            ("ctrl+k ctrl+/", "editor.foldAllBlockComments", Some("editorTextFocus")),
            ("ctrl+k ctrl+8", "editor.foldAllMarkerRegions", Some("editorTextFocus")),
            ("ctrl+k ctrl+9", "editor.unfoldAllMarkerRegions", Some("editorTextFocus")),
            ("ctrl+k ctrl+,", "editor.createFoldingRangeFromSelection", Some("editorTextFocus")),
            ("ctrl+k ctrl+.", "editor.removeManualFoldingRanges", Some("editorTextFocus")),
            ("alt+f5", "workbench.action.compareEditor.nextChange", Some("textCompareEditorVisible")),
            ("shift+alt+f5", "workbench.action.compareEditor.previousChange", Some("textCompareEditorVisible")),
            (
                "alt+f5",
                "workbench.action.editor.nextChange",
                Some("editorTextFocus && !textCompareEditorActive && quickDiffDecorationCount != '0'"),
            ),
            (
                "shift+alt+f5",
                "workbench.action.editor.previousChange",
                Some("editorTextFocus && !textCompareEditorActive && quickDiffDecorationCount != '0'"),
            ),
            ("f7", "editor.action.accessibleDiffViewer.next", Some("isInDiffEditor")),
            ("shift+f7", "editor.action.accessibleDiffViewer.prev", Some("isInDiffEditor")),
            ("alt+f12", "editor.action.peekDefinition", Some("editorTextFocus")),
            ("shift+f12", "editor.action.goToReferences", Some("editorTextFocus")),
            ("ctrl+k ctrl+x", "editor.action.trimTrailingWhitespace", Some("editorTextFocus")),
            ("ctrl+k ctrl+f", "editor.action.formatSelection", Some("editorTextFocus && editorHasSelection")),
        ];
        let mut entries: Vec<serde_json::Value> = Vec::new();
        for (chord_str, cmd, when) in BINDINGS {
            if self.keybindings.lookup_keybinding(cmd).is_none() {
                let mut obj = serde_json::Map::new();
                obj.insert(
                    "key".to_string(),
                    serde_json::Value::String((*chord_str).to_string()),
                );
                obj.insert(
                    "command".to_string(),
                    serde_json::Value::String((*cmd).to_string()),
                );
                if let Some(w) = when {
                    obj.insert(
                        "when".to_string(),
                        serde_json::Value::String((*w).to_string()),
                    );
                }
                entries.push(serde_json::Value::Object(obj));
            }
        }
        if !entries.is_empty() {
            if let Ok(json_str) = serde_json::to_string(&entries) {
                let _ = self.keybindings.load_keybindings_json(&json_str);
            }
        }
    }

    // ── AutoSaveService Live Wiring ─────────────────────────────────────────

    /// Synchronize `files.autoSave` (default `"off"`) and `files.autoSaveDelay` (default `1000` ms)
    /// from `ConfigurationService` into this window's live `AutoSaveService`.
    pub(super) fn sync_auto_save_config(&mut self) {
        let mode_str = self
            .config
            .get::<String>("files.autoSave")
            .or_else(|| self.config.get::<String>("editor.autoSave"))
            .unwrap_or_else(|| "off".to_string());
        let delay_ms = self
            .config
            .get::<u64>("files.autoSaveDelay")
            .unwrap_or(1000);
        let mode = AutoSaveMode::from_config_str(&mode_str);
        self.auto_save.set_config(AutoSaveConfig {
            mode,
            delay: Duration::from_millis(delay_ms),
        });
    }

    /// Register an open document URI with `AutoSaveService` (no-op for untitled/binary/read-only docs).
    pub(super) fn register_open_document_for_autosave(&mut self, uri: &str) {
        let Some(doc) = self
            .view
            .editor_area
            .any_editor_for_uri(uri)
            .and_then(|ed| ed.document.clone())
        else {
            return;
        };
        let should_register = {
            let d = doc.read();
            d.path.is_some() && !d.is_binary && !d.is_read_only
        };
        if should_register {
            self.auto_save.register(doc);
        }
    }

    /// Unregister a closing document from `AutoSaveService` and queue its path for external runtimes.
    pub(super) fn unregister_closed_document_for_autosave(&mut self, uri: &str) {
        if uri.starts_with("untitled:") || uri.starts_with("rustcode://") {
            return;
        }
        let path = if rustcode_platform::is_file_uri(uri) || !uri.contains("://") {
            rustcode_platform::strip_windows_verbatim_prefix(rustcode_platform::file_uri_to_path(uri))
        } else {
            return;
        };
        self.auto_save.close_document(&path);
        self.auto_save.unregister(&path);
        if !self.closed_document_paths.contains(&path) {
            self.closed_document_paths.push(path);
        }
    }

    /// Notify `AutoSaveService` that the document at `uri` was edited.
    pub(super) fn notify_document_edited_for_autosave(&mut self, uri: &str) {
        let Some(doc) = self
            .view
            .editor_area
            .any_editor_for_uri(uri)
            .and_then(|ed| ed.document.clone())
        else {
            return;
        };
        let path_opt = {
            let d = doc.read();
            if d.is_binary || d.is_read_only {
                None
            } else {
                d.path.clone()
            }
        };
        if let Some(path) = path_opt {
            if !self.auto_save.is_registered(&path) {
                self.auto_save.register(doc);
            }
            self.auto_save.on_document_content_changed(&path);
        }
    }

    /// Tick `AutoSaveService` for `afterDelay` saves. Returns the number of files saved.
    pub fn tick_auto_save(&mut self) -> usize {
        let results = self.auto_save.tick(&self.file_system);
        self.prompt_unencodable_auto_saves(&results);
        let saved = results.iter().filter(|r| r.is_ok()).count();
        if saved > 0 {
            self.view.editor_area.sync_dirty_states();
            self.sync_live_status_bar_items();
            self.sync_window_title();
        }
        saved
    }

    /// Drain document paths closed since the last check (for `rustcode-app` `RuntimeLoop` Wave 3B).
    pub fn take_closed_document_paths(&mut self) -> Vec<PathBuf> {
        std::mem::take(&mut self.closed_document_paths)
    }

    /// Trigger `onFocusChange` auto-save when focus leaves an editor for `path`.
    pub fn on_editor_focus_lost(&mut self, path: &Path) -> bool {
        let result = self.auto_save.on_focus_lost(path, &self.file_system);
        if let Some(result) = result.as_ref().filter(|r| r.is_err()) {
            self.prompt_unencodable_auto_saves(std::slice::from_ref(result));
        }
        let saved = result.is_some_and(|r| r.is_ok());
        if saved {
            self.view.editor_area.sync_dirty_states();
            self.sync_live_status_bar_items();
            self.sync_window_title();
        }
        saved
    }

    /// Trigger `onWindowChange` auto-save when the OS window loses focus (Wave 3B hook).
    pub fn on_window_blur_auto_save(&mut self) -> usize {
        let results = self.auto_save.on_window_blur(&self.file_system);
        self.prompt_unencodable_auto_saves(&results);
        let saved = results.iter().filter(|r| r.is_ok()).count();
        if saved > 0 {
            self.view.editor_area.sync_dirty_states();
            self.sync_live_status_bar_items();
            self.sync_window_title();
        }
        saved
    }

    // ── Extended Phase 4 Editor Settings Sync ───────────────────────────────

    /// Sync all Phase 4 editor settings from `ConfigurationService` (including `[language]`
    /// overrides!) into every open `EditorView`.
    pub(super) fn sync_phase4_editor_settings(&mut self) {
        self.sync_auto_save_config();
        let config = &self.config;
        let ws_folder = self.view.workspace.folders().first().map(|f| f.path.clone());
        let ws_name = self.view.workspace.folders().first().map(|f| f.name.clone());

        self.view.editor_area.for_each_editor_mut(|_, editor| {
            let (doc_path, lang_id) = editor
                .document
                .as_ref()
                .map(|d| {
                    let guard = d.read();
                    (guard.path.clone(), Some(guard.language_id.clone()))
                })
                .unwrap_or((None, None));
            let res = doc_path.as_deref();
            let lang = lang_id.as_deref();

            // Re-apply core language-overridable settings (tabSize, insertSpaces, wordWrap, etc.)
            // ...with `editor.detectIndentation` laid over them, as on open.
            let tab_size = config
                .get_for_language::<usize>("editor.tabSize", res, lang)
                .unwrap_or(4)
                .clamp(1, 16);
            let insert_spaces = config
                .get_for_language::<bool>("editor.insertSpaces", res, lang)
                .unwrap_or(true);
            let detect = config
                .get_for_language::<bool>("editor.detectIndentation", res, lang)
                .unwrap_or(true);
            editor.apply_indentation_settings(tab_size, insert_spaces, detect);
            if let Some(wrap_str) = config.get_for_language::<String>("editor.wordWrap", res, lang)
            {
                editor.set_word_wrap(WordWrapMode::from_config_str(&wrap_str));
            }
            if let Some(wrap_col) =
                config.get_for_language::<usize>("editor.wordWrapColumn", res, lang)
            {
                editor.set_word_wrap_column(wrap_col.max(1));
            }

            // Phase 4 settings:
            let max_tok_len = config
                .get_for_language::<usize>("editor.maxTokenizationLineLength", res, lang)
                .unwrap_or(20_000)
                .max(100);
            editor.set_max_tokenization_line_length(max_tok_len);

            if let Some(seps) =
                config.get_for_language::<String>("editor.wordSeparators", res, lang)
            {
                if !seps.is_empty() {
                    editor.set_word_separators(seps);
                }
            }

            let rw_mode = config
                .get_for_language::<String>("editor.renderWhitespace", res, lang)
                .map(|s| RenderWhitespace::from_config_str(&s))
                .unwrap_or(RenderWhitespace::Selection);
            editor.set_render_whitespace(rw_mode);

            let render_ctrl = config
                .get_for_language::<bool>("editor.renderControlCharacters", res, lang)
                .unwrap_or(true);
            editor.set_render_control_characters(render_ctrl);

            let rulers = config
                .get_value_for_language("editor.rulers", res, lang)
                .map(|v| parse_rulers_value(&v))
                .unwrap_or_default();
            editor.set_rulers(rulers);

            let line_numbers = config
                .get_for_language::<String>("editor.lineNumbers", res, lang)
                .map(|s| LineNumbersMode::from_config_str(&s))
                .unwrap_or(LineNumbersMode::On);
            editor.set_line_numbers(line_numbers);

            let cursor_style = config
                .get_for_language::<String>("editor.cursorStyle", res, lang)
                .map(|s| CursorStyle::from_config_str(&s))
                .unwrap_or(CursorStyle::Line);
            editor.set_cursor_style(cursor_style);

            let wrap_indent = config
                .get_for_language::<String>("editor.wrappingIndent", res, lang)
                .map(|s| parse_wrapping_indent(&s))
                .unwrap_or(WrappingIndent::Same);
            editor.set_wrapping_indent(wrap_indent);

            // Minimap extended settings
            let minimap_enabled = config
                .get_for_language::<bool>("editor.minimap.enabled", res, lang)
                .unwrap_or(true);
            editor.set_minimap_enabled(minimap_enabled);
            let render_chars = config
                .get_for_language::<bool>("editor.minimap.renderCharacters", res, lang)
                .unwrap_or(false);
            editor.set_minimap_render_mode(if render_chars {
                MinimapRenderMode::Characters
            } else {
                MinimapRenderMode::Blocks
            });
            let minimap_side = config
                .get_for_language::<String>("editor.minimap.side", res, lang)
                .map(|s| parse_minimap_side(&s))
                .unwrap_or(MinimapSide::Right);
            editor.set_minimap_side(minimap_side);
            let minimap_autohide = config
                .get_value_for_language("editor.minimap.autohide", res, lang)
                .map(|v| parse_minimap_autohide(&v))
                .unwrap_or(MinimapAutohide::Always);
            editor.set_minimap_autohide(minimap_autohide);
            let show_headers = config
                .get_for_language::<bool>("editor.minimap.showRegionSectionHeaders", res, lang)
                .unwrap_or(true);
            editor.set_minimap_show_section_headers(show_headers);

            // Sticky scroll maxLineCount (and enabled)
            let sticky_enabled = config
                .get_for_language::<bool>("editor.stickyScroll.enabled", res, lang)
                .unwrap_or(true);
            editor.set_sticky_scroll_enabled(sticky_enabled);
            let sticky_max = config
                .get_for_language::<usize>("editor.stickyScroll.maxLineCount", res, lang)
                .unwrap_or(5)
                .clamp(1, 20);
            editor.set_sticky_scroll_max_lines(sticky_max);
            let multi_cursor_ctrl = config
                .get_for_language::<String>("editor.multiCursorModifier", res, lang)
                .is_some_and(|m| m == "ctrlCmd");
            editor.set_multi_cursor_modifier_ctrl(multi_cursor_ctrl);
            let column_selection = config
                .get_for_language::<bool>("editor.columnSelection", res, lang)
                .unwrap_or(false);
            editor.set_column_selection(column_selection);

            // Guides, occurrences highlight, quick suggestions
            let indent_guides = config
                .get_for_language::<bool>("editor.guides.indentation", res, lang)
                .unwrap_or(true);
            editor.set_render_indent_guides(indent_guides);

            let occ_hl = config
                .get_value_for_language("editor.occurrencesHighlight", res, lang)
                .map(|v| match v {
                    serde_json::Value::Bool(b) => b,
                    serde_json::Value::String(s) => !s.eq_ignore_ascii_case("off"),
                    _ => true,
                })
                .unwrap_or(true);
            editor.set_occurrences_highlight(occ_hl);

            let quick_sug = config
                .get_value_for_language("editor.quickSuggestions", res, lang)
                .map(|v| match v {
                    serde_json::Value::Bool(b) => b,
                    serde_json::Value::Object(map) => map
                        .get("other")
                        .map(|o| match o {
                            serde_json::Value::Bool(b) => *b,
                            serde_json::Value::String(s) => !s.eq_ignore_ascii_case("off"),
                            _ => true,
                        })
                        .unwrap_or(true),
                    _ => true,
                })
                .unwrap_or(true);
            editor.set_quick_suggestions_enabled(quick_sug);

            // Keep workspace context synced for $WORKSPACE_FOLDER / $WORKSPACE_NAME snippets
            editor.set_workspace_context(ws_folder.clone(), ws_name.clone());
        });
    }

    // ── Language Configuration, Grammars & SnippetRegistry Live Wiring ──────

    /// Synchronize extension + built-in `LanguageConfiguration`, TextMate/Tree-Sitter grammar,
    /// and `SnippetRegistry` (user + extension snippets) onto all open editors for `uri`.
    pub(super) fn sync_editor_language_and_snippets(&mut self, uri: &str) {
        self.sync_editor_language_and_snippets_inner(uri, false);
    }

    pub(super) fn sync_editor_language_and_snippets_inner(
        &mut self,
        uri: &str,
        force_reload_grammar: bool,
    ) {
        let theme = self.theme.resolved_theme_for_config(&self.config);
        let registry = Arc::clone(&self.view.editor_area.grammar_registry);
        let snippets = self.view.editor_area.snippet_registry.clone();
        let ws_folder = self.view.workspace.folders().first().map(|f| f.path.clone());
        let ws_name = self.view.workspace.folders().first().map(|f| f.name.clone());
        let lang_id = self
            .view
            .editor_area
            .any_editor_for_uri(uri)
            .and_then(|ed| ed.document.as_ref())
            .map(|d| d.read().language_id.clone())
            .unwrap_or_else(|| "plaintext".to_string());
        let lang_cfg = self
            .view
            .editor_area
            .language_configs
            .get(&lang_id)
            .cloned()
            .or_else(|| self.builtin_language_configs.get(&lang_id).cloned());
        let has_custom_lang_cfg = self.view.editor_area.language_configs.get(&lang_id).is_some();

        self.view.editor_area.for_each_editor_for_uri_mut(uri, |ed| {
            if force_reload_grammar {
                ed.set_language(&lang_id, theme.clone(), &registry);
            }
            if ed.language_config.is_none() || has_custom_lang_cfg || force_reload_grammar {
                ed.set_language_config(lang_cfg.clone());
            }
            ed.snippet_registry = snippets.clone();
            ed.set_workspace_context(ws_folder.clone(), ws_name.clone());
        });
    }

    /// Propagate the workbench `SnippetRegistry` and `LanguageConfigurationRegistry` into every open editor.
    pub(super) fn propagate_snippets_and_lang_configs_to_open_editors(&mut self) {
        let uris: Vec<String> = self.view.editor_area.editors.keys().cloned().collect();
        for uri in uris {
            self.sync_editor_language_and_snippets_inner(&uri, false);
        }
    }

    /// Load user snippet files (`<lang>.json` and `*.code-snippets`) from `snippets_dir` into
    /// the workbench `SnippetRegistry` and propagate immediately to all open editors.
    pub fn load_user_snippets_from_dir(&mut self, snippets_dir: &Path) -> usize {
        let Ok(entries) = std::fs::read_dir(snippets_dir) else {
            return 0;
        };
        let mut total = 0usize;
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Ok(raw) = std::fs::read_to_string(&path) else {
                continue;
            };
            let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
            if ext.eq_ignore_ascii_case("code-snippets") {
                if let Ok(n) = self
                    .view
                    .editor_area
                    .snippet_registry
                    .load_global_snippets_json(&raw)
                {
                    total += n;
                }
            } else if ext.eq_ignore_ascii_case("json") {
                if let Some(lang_id) = path.file_stem().and_then(|s| s.to_str()) {
                    if let Ok(n) = self
                        .view
                        .editor_area
                        .snippet_registry
                        .load_vscode_json(lang_id, &raw)
                    {
                        total += n;
                    }
                }
            }
        }
        if total > 0 {
            self.propagate_snippets_and_lang_configs_to_open_editors();
        }
        total
    }

    /// Change the active editor's language mode, updating grammar, `LanguageConfiguration`,
    /// snippets, LSP lifecycle, and status bar live.
    pub fn set_active_editor_language(&mut self, lang_id: &str) -> bool {
        let Some(uri) = self
            .view
            .editor_area
            .model
            .current_group_ref()
            .active_tab()
            .map(|t| t.uri.clone())
        else {
            return false;
        };
        if self.view.editor_area.any_editor_for_uri(&uri).is_none() {
            return false;
        }
        let target_lang = lang_id.trim().to_string();
        if target_lang.is_empty() {
            return false;
        }
        let prev_indent = self
            .view
            .editor_area
            .any_editor_for_uri(&uri)
            .map(|ed| (ed.tab_size, ed.insert_spaces));
        self.view.editor_area.for_each_editor_for_uri_mut(&uri, |ed| {
            if let Some(doc) = &ed.document {
                doc.write().language_id = target_lang.clone();
            }
        });
        self.sync_editor_language_and_snippets_inner(&uri, true);
        self.sync_phase4_editor_settings();
        if let Some((tab_size, insert_spaces)) = prev_indent {
            let lang_key = format!("[{target_lang}]");
            let lang_section = self.config.get_value(&lang_key);
            let overrides_tab = lang_section
                .as_ref()
                .and_then(|v| v.get("editor.tabSize"))
                .is_some();
            let overrides_spaces = lang_section
                .as_ref()
                .and_then(|v| v.get("editor.insertSpaces"))
                .is_some();
            self.view.editor_area.for_each_editor_for_uri_mut(&uri, |ed| {
                if !overrides_tab {
                    ed.set_tab_size(tab_size);
                }
                if !overrides_spaces {
                    ed.set_insert_spaces(insert_spaces);
                }
            });
        }
        self.ensure_lsp_for_language_and_open(&uri, &target_lang);
        self.refresh_builtin_language_intel_for_uri(&uri);
        self.sync_active_editor_outline();
        self.sync_live_status_bar_items();
        self.sync_focus_context_keys();
        true
    }

    /// Change or reopen the active editor with `encoding`.
    pub fn set_active_editor_encoding(&mut self, encoding: TextEncoding, reopen: bool) -> bool {
        let Some(uri) = self
            .view
            .editor_area
            .model
            .current_group_ref()
            .active_tab()
            .map(|t| t.uri.clone())
        else {
            return false;
        };
        let path_opt = self
            .view
            .editor_area
            .any_editor_for_uri(&uri)
            .and_then(|ed| ed.document.as_ref())
            .and_then(|d| d.read().path.clone());

        if reopen {
            if let Some(path) = path_opt {
                if let Ok(bytes) = std::fs::read(&path) {
                    if let Ok((decoded, enc)) =
                        TextEncoding::decode_with_options(&bytes, Some(encoding), false)
                    {
                        self.view.editor_area.for_each_editor_for_uri_mut(&uri, |ed| {
                            *ed.buffer.write() = rustcode_editor::PieceTable::from_str(&decoded);
                            if let Some(doc) = &ed.document {
                                let mut d = doc.write();
                                d.encoding = enc;
                                d.is_dirty = false;
                                d.saved_version_id = d.version_id;
                            }
                            ed.sync_external_document_change();
                        });
                        self.view.editor_area.sync_dirty_states();
                        self.sync_live_status_bar_items();
                        return true;
                    }
                }
            }
            return false;
        }

        // Save with encoding: update document encoding and save immediately if backed by a path
        let mut updated = false;
        self.view.editor_area.for_each_editor_for_uri_mut(&uri, |ed| {
            if let Some(doc) = &ed.document {
                let mut d = doc.write();
                d.encoding = encoding;
                d.mark_edited();
                updated = true;
            }
        });
        if updated && path_opt.is_some() {
            let _ = self.save_active_file();
        }
        self.sync_live_status_bar_items();
        updated
    }

    /// Convert the active editor's line endings (`LF` / `CRLF`) across the whole buffer.
    pub fn set_active_editor_eol(&mut self, eol: EndOfLine) -> bool {
        let changed = self
            .view
            .editor_area
            .active_editor_mut()
            .is_some_and(|ed| ed.set_end_of_line(eol));
        if changed {
            self.view.editor_area.sync_dirty_states();
            self.sync_document_lifecycle();
        }
        self.sync_live_status_bar_items();
        changed
    }

    /// Update the active editor's indentation (`insert_spaces` and/or `tab_size`).
    pub fn set_active_editor_indentation(
        &mut self,
        insert_spaces: Option<bool>,
        tab_size: Option<usize>,
    ) -> bool {
        let Some(ed) = self.view.editor_area.active_editor_mut() else {
            return false;
        };
        ed.set_indentation_by_hand(insert_spaces, tab_size.map(|size| size.clamp(1, 16)));
        self.sync_live_status_bar_items();
        true
    }

    // ── Binary / Hex Read-Only Viewer Fallback ──────────────────────────────

    /// Open a binary file in the read-only hex viewer fallback so NUL-containing files display a
    /// safe hex+ASCII dump and reject edits/saves without corrupting disk bytes.
    pub(super) fn open_binary_document_viewer(
        &mut self,
        uri: &str,
        title: &str,
        binary_doc: TextDocument,
        is_preview: bool,
    ) {
        let dump = binary_doc.text();
        let doc_arc = Arc::new(parking_lot::RwLock::new(binary_doc));
        self.open_file(uri, title, &dump, is_preview);
        self.view.editor_area.for_each_editor_for_uri_mut(uri, |ed| {
            ed.set_document(Arc::clone(&doc_arc));
            ed.set_read_only(true);
        });
        if let Some(path) = doc_arc.read().path.as_deref() {
            self.auto_save.unregister(path);
        }
        self.sync_live_status_bar_items();
        self.sync_focus_context_keys();
    }

    // ── Editable DiffEditorView Live Wiring ─────────────────────────────────

    /// Configure a newly opened diff tab as editable on the modified side, with syntax language
    /// and optional backing file path for `Ctrl+S` save and inline hunk staging.
    pub(super) fn configure_diff_editor_for_uri(
        &mut self,
        diff_uri: &str,
        backing_path: Option<PathBuf>,
    ) {
        if let Some(path) = backing_path.clone() {
            self.diff_backing_paths.insert(diff_uri.to_string(), path);
        }
        let lang_opt = backing_path
            .as_deref()
            .map(|p| self.view.editor_area.grammar_registry.get_for_path(p).language_id().to_string())
            .filter(|l| !l.is_empty());
        if let Some(diff_view) = self.view.editor_area.diff_editors.get_mut(diff_uri) {
            diff_view.set_modified_editable(true);
            if let Some(lang) = lang_opt {
                diff_view.set_language(lang);
            }
        }
    }

    /// Resolve the backing disk path for a diff tab URI (if any).
    pub(super) fn diff_backing_path(&self, diff_uri: &str) -> Option<PathBuf> {
        if let Some(p) = self.diff_backing_paths.get(diff_uri) {
            return Some(p.clone());
        }
        if let Some(rest) = diff_uri
            .strip_prefix("diff://staged/")
            .or_else(|| diff_uri.strip_prefix("diff://saved/"))
            .or_else(|| diff_uri.strip_prefix("diff://clipboard/"))
            .or_else(|| diff_uri.strip_prefix("diff://"))
            .or_else(|| diff_uri.strip_prefix("compare-saved://"))
            .or_else(|| diff_uri.strip_prefix("compare-clipboard://"))
        {
            let candidate = if rustcode_platform::is_file_uri(rest) {
                rustcode_platform::file_uri_to_path(rest)
            } else {
                let p = PathBuf::from(rest);
                if p.is_absolute() {
                    p
                } else {
                    self.resolve_scm_path(&p)
                }
            };
            return Some(candidate);
        }
        None
    }

    /// Drain hunk actions, Accessible Diff Viewer announcements, and visibility state
    /// emitted by the active `DiffEditorView`.
    pub(super) fn sync_active_diff_editor_actions(&mut self) {
        let Some(active_uri) = self
            .view
            .editor_area
            .model
            .current_group_ref()
            .active_tab()
            .map(|t| t.uri.clone())
        else {
            return;
        };
        let Some((action_and_text, pending_announcement, accessible_visible)) = self
            .view
            .editor_area
            .diff_editors
            .get_mut(&active_uri)
            .map(|dv| {
                let action_and_text = dv
                    .last_action
                    .take()
                    .map(|act| (act, dv.modified_text.clone()));
                let announcement = dv.take_pending_accessible_announcement();
                let visible = dv.is_accessible_diff_viewer_visible();
                (action_and_text, announcement, visible)
            })
        else {
            return;
        };
        if let Some(msg) = pending_announcement {
            self.view.announce_live(msg);
        }
        if self.context_keys.get("accessibleDiffViewerVisible")
            != Some(serde_json::Value::Bool(accessible_visible))
        {
            self.context_keys
                .set_bool("accessibleDiffViewerVisible", accessible_visible);
            self.view.cached_context_keys = Some(self.context_keys.clone());
            self.view.explorer.context_keys = self.context_keys.clone();
        }
        let Some((act, modified_text)) = action_and_text else {
            return;
        };
        let backing_path = self.diff_backing_path(&active_uri);
        match act {
            DiffHunkAction::Staged(patch) => {
                if let (Some(backend), Some(full_path)) =
                    (self.view.scm_view.git_backend.clone(), backing_path)
                {
                    let rel = rustcode_platform::path_strip_prefix(&full_path, backend.root())
                        .unwrap_or(full_path);
                    match backend.stage_hunk(&rel, patch.hunk_index) {
                        Ok(()) => {
                            self.request_scm_refresh();
                            self.invalidate_git_caches();
                        }
                        Err(err) => {
                            self.view.scm_view.status_message = Some(err.to_string());
                        }
                    }
                }
            }
            DiffHunkAction::Reverted { .. } => {
                if let Some(full_path) = backing_path {
                    self.sync_modified_diff_text_to_open_editor(&full_path, &modified_text);
                }
            }
            DiffHunkAction::AcceptedToOriginal { .. } => {}
        }
    }

    pub(super) fn sync_modified_diff_text_to_open_editor(&mut self, path: &Path, text: &str) {
        if let Some(open_uri) = self.view.editor_area.find_open_tab_uri_for_path(path) {
            self.view
                .editor_area
                .for_each_editor_for_uri_mut(&open_uri, |ed| {
                    replace_editor_buffer_text(ed, text);
                });
            self.view.editor_area.sync_dirty_states();
            self.sync_document_lifecycle();
        }
    }

    /// Save the modified side of an active editable `DiffEditorView` tab to disk.
    pub fn save_active_diff_editor(&mut self) -> bool {
        let Some(active_uri) = self
            .view
            .editor_area
            .model
            .current_group_ref()
            .active_tab()
            .map(|t| t.uri.clone())
        else {
            return false;
        };
        let Some(modified_text) = self
            .view
            .editor_area
            .diff_editors
            .get(&active_uri)
            .map(|dv| dv.modified_text.clone())
        else {
            return false;
        };
        let Some(target_path) = self.diff_backing_path(&active_uri) else {
            return false;
        };
        if self
            .file_system
            .write_atomic_sync(&target_path, &modified_text)
            .is_err()
        {
            return false;
        }
        self.record_local_history_snapshot(&target_path, &modified_text, Some("File Saved (Diff)"));
        if let Some(open_uri) = self.view.editor_area.find_open_tab_uri_for_path(&target_path) {
            self.view
                .editor_area
                .for_each_editor_for_uri_mut(&open_uri, |ed| {
                    *ed.buffer.write() = rustcode_editor::PieceTable::from_str(&modified_text);
                    if let Some(doc) = &ed.document {
                        let mut d = doc.write();
                        d.is_dirty = false;
                        d.saved_version_id = d.version_id;
                    }
                    ed.sync_external_document_change();
                });
        }
        self.view.editor_area.sync_dirty_states();
        self.request_scm_refresh();
        self.invalidate_git_caches();
        self.sync_document_lifecycle();
        true
    }

    fn active_or_visible_diff_uri(&self) -> Option<String> {
        self.view
            .editor_area
            .model
            .current_group_ref()
            .active_tab()
            .map(|t| t.uri.clone())
            .filter(|u| self.view.editor_area.diff_editors.contains_key(u))
            .or_else(|| {
                self.view
                    .editor_area
                    .model
                    .groups
                    .iter()
                    .find_map(|g| {
                        g.active_tab()
                            .map(|t| t.uri.clone())
                            .filter(|u| self.view.editor_area.diff_editors.contains_key(u))
                    })
            })
    }

    /// Handle diff editor commands (`Alt+F5`/`Shift+Alt+F5`, stage/revert hunk, compare with saved/clipboard).
    pub(super) fn handle_diff_editor_command(&mut self, command_id: &str) -> bool {
        match command_id {
            "workbench.action.files.compareWithSaved"
            | "workbench.files.action.compareWithSaved" => {
                let backing = self
                    .view
                    .editor_area
                    .active_editor()
                    .and_then(|ed| ed.document.as_ref())
                    .and_then(|d| d.read().path.clone());
                match self.view.editor_area.compare_active_with_saved() {
                    Ok(diff_uri) => {
                        self.configure_diff_editor_for_uri(&diff_uri, backing);
                        self.view.focused_region = FocusedRegion::Editor;
                        self.sync_focus_context_keys();
                    }
                    Err(msg) => {
                        self.view.notifications.push_builtin_info(
                            "builtin:compareSaved",
                            &msg,
                            &[],
                        );
                    }
                }
                true
            }
            "workbench.action.files.compareWithClipboard"
            | "workbench.files.action.compareWithClipboard" => {
                let clip = self.clipboard_backend.read_text().unwrap_or_default();
                let backing = self
                    .view
                    .editor_area
                    .active_editor()
                    .and_then(|ed| ed.document.as_ref())
                    .and_then(|d| d.read().path.clone());
                match self.view.editor_area.compare_active_with_clipboard(&clip) {
                    Ok(diff_uri) => {
                        self.configure_diff_editor_for_uri(&diff_uri, backing);
                        self.view.focused_region = FocusedRegion::Editor;
                        self.sync_focus_context_keys();
                    }
                    Err(msg) => {
                        self.view.notifications.push_builtin_info(
                            "builtin:compareClipboard",
                            &msg,
                            &[],
                        );
                    }
                }
                true
            }
            "workbench.action.compareEditor.nextChange" => {
                if let Some(uri) = self.active_or_visible_diff_uri() {
                    if let Some(dv) = self.view.editor_area.diff_editors.get_mut(&uri) {
                        dv.next_hunk();
                    }
                }
                true
            }
            "workbench.action.compareEditor.previousChange" => {
                if let Some(uri) = self.active_or_visible_diff_uri() {
                    if let Some(dv) = self.view.editor_area.diff_editors.get_mut(&uri) {
                        dv.prev_hunk();
                    }
                }
                true
            }
            "workbench.action.compareEditor.stageHunk" => {
                if let Some(uri) = self
                    .view
                    .editor_area
                    .model
                    .current_group_ref()
                    .active_tab()
                    .map(|t| t.uri.clone())
                {
                    if let Some(dv) = self.view.editor_area.diff_editors.get_mut(&uri) {
                        let idx = dv.active_hunk.unwrap_or(0);
                        let _ = dv.stage_hunk(idx);
                    }
                    self.sync_active_diff_editor_actions();
                }
                true
            }
            "workbench.action.compareEditor.revertHunk" => {
                if let Some(uri) = self
                    .view
                    .editor_area
                    .model
                    .current_group_ref()
                    .active_tab()
                    .map(|t| t.uri.clone())
                {
                    if let Some(dv) = self.view.editor_area.diff_editors.get_mut(&uri) {
                        let idx = dv.active_hunk.unwrap_or(0);
                        let _ = dv.revert_hunk(idx);
                    }
                    self.sync_active_diff_editor_actions();
                }
                true
            }
            "workbench.action.compareEditor.toggleInlineView" => {
                if let Some(uri) = self
                    .view
                    .editor_area
                    .model
                    .current_group_ref()
                    .active_tab()
                    .map(|t| t.uri.clone())
                {
                    if let Some(dv) = self.view.editor_area.diff_editors.get_mut(&uri) {
                        dv.toggle_mode();
                    }
                }
                true
            }
            "workbench.action.compareEditor.toggleHideUnchangedRegions" => {
                if let Some(uri) = self
                    .view
                    .editor_area
                    .model
                    .current_group_ref()
                    .active_tab()
                    .map(|t| t.uri.clone())
                {
                    if let Some(dv) = self.view.editor_area.diff_editors.get_mut(&uri) {
                        let next = !dv.hide_unchanged_regions;
                        dv.set_hide_unchanged_regions(next);
                    }
                }
                true
            }
            _ => false,
        }
    }

    // ── Cross-File WorkspaceUndoStack Integration ───────────────────────────

    /// Record a multi-file transaction (Rename / WorkspaceEdit / Replace All) into
    /// `rustcode_editor::WorkspaceUndoStack` so both buffer-level cross-file undo AND redo work.
    pub(super) fn record_workspace_undo_transaction(
        &mut self,
        label: impl Into<String>,
        file_changes: Vec<(String, String, String)>,
    ) {
        if file_changes.is_empty() {
            return;
        }
        let mut file_edits = Vec::new();
        for (uri, old_text, new_text) in file_changes {
            if old_text == new_text {
                continue;
            }
            let edit = TextEdit {
                offset: 0,
                deleted_text: old_text,
                inserted_text: new_text,
            };
            file_edits.push(WorkspaceFileEdit::new(uri, vec![edit]));
        }
        if !file_edits.is_empty() {
            self.workspace_undo_stack
                .push_workspace_edit(Some(label.into()), file_edits);
        }
    }

    /// Attempt to undo the most recent cross-file edit transaction from
    /// `rustcode_editor::WorkspaceUndoStack`, reconciling any paired filesystem-level
    /// snapshot operations (created/deleted/renamed files) recorded in `workspace_edit_undo`.
    pub(super) fn try_undo_workspace_edit_live(&mut self) -> Option<usize> {
        // First try the `rustcode_editor::WorkspaceUndoStack` for full redo support across files.
        let mut docs_map: HashMap<String, Arc<parking_lot::RwLock<TextDocument>>> = HashMap::new();
        let mut disk_targets: Vec<(String, PathBuf)> = Vec::new();
        if let Some(peek) = self.workspace_undo_stack.peek_undo() {
            for f in &peek.files {
                if let Some(doc) = self
                    .view
                    .editor_area
                    .any_editor_for_uri(&f.doc_id)
                    .and_then(|ed| ed.document.clone())
                {
                    docs_map.insert(f.doc_id.clone(), doc);
                } else {
                    let path = rustcode_platform::file_uri_to_path(&f.doc_id);
                    if path.is_file() {
                        if let Ok(content) = std::fs::read_to_string(&path) {
                            let doc = Arc::new(parking_lot::RwLock::new(TextDocument::new(
                                &content,
                                Some(path.clone()),
                                None,
                            )));
                            docs_map.insert(f.doc_id.clone(), doc);
                            disk_targets.push((f.doc_id.clone(), path));
                        }
                    }
                }
            }
        }
        let outcome = self.workspace_undo_stack.undo_documents(&docs_map)?;
        for (uri, path) in disk_targets {
            if outcome.affected_docs.contains(&uri) {
                if let Some(doc) = docs_map.get(&uri) {
                    let text = doc.read().text();
                    let _ = self.file_system.write_atomic_sync(&path, &text);
                }
            }
        }
        for uri in &outcome.affected_docs {
            self.view.editor_area.for_each_editor_for_uri_mut(uri, |ed| {
                ed.sync_external_document_change();
                ed.recompute_folding();
            });
        }

        // Reconcile the paired `workspace_edit_undo` snapshot (if this transaction came from
        // `apply_workspace_edit_with_undo`) so structural filesystem operations such as
        // `CreateFile` / `DeleteFile` / `RenameFile` are also reverted atomically.
        let matches_top = self.workspace_edit_undo.peek().is_some_and(|top| {
            outcome.label.as_deref() == Some(top.label.as_str())
                && outcome
                    .affected_docs
                    .iter()
                    .chain(outcome.skipped_docs.iter())
                    .all(|uri| top.snapshots.iter().any(|s| &s.uri == uri))
        });
        let matching_entry = if matches_top {
            self.workspace_edit_undo.pop()
        } else {
            None
        };
        let mut restored_extra = 0usize;
        if let Some(entry) = matching_entry {
            let mut counted_remainder = Vec::new();
            let mut uncounted_cleanup = Vec::new();
            for snap in entry.snapshots {
                let was_affected = outcome.affected_docs.contains(&snap.uri);
                let was_skipped = outcome.skipped_docs.contains(&snap.uri);
                if !snap.existed_before && !snap.was_open {
                    if was_affected {
                        uncounted_cleanup.push(snap);
                    } else {
                        counted_remainder.push(snap);
                    }
                } else if snap.existed_before
                    && !was_affected
                    && (!was_skipped || snap.path.as_ref().is_some_and(|p| !p.exists()))
                {
                    counted_remainder.push(snap);
                }
            }
            if !uncounted_cleanup.is_empty() {
                let cleanup_entry = crate::refactor_preview::WorkspaceEditUndoEntry {
                    label: entry.label.clone(),
                    snapshots: uncounted_cleanup,
                };
                let _ = self
                    .view
                    .editor_area
                    .restore_workspace_edit_snapshot(&cleanup_entry);
            }
            if !counted_remainder.is_empty() {
                let extra_entry = crate::refactor_preview::WorkspaceEditUndoEntry {
                    label: entry.label,
                    snapshots: counted_remainder,
                };
                restored_extra = self
                    .view
                    .editor_area
                    .restore_workspace_edit_snapshot(&extra_entry);
            }
        }

        self.view.editor_area.sync_dirty_states();
        self.view.editor_area.sync_breadcrumbs(None);
        self.sync_document_lifecycle();
        self.sync_diagnostics();
        self.sync_configuration();
        Some(outcome.affected_docs.len() + restored_extra)
    }

    /// Undo the most recent cross-file edit transaction (Rename / WorkspaceEdit / Replace All)
    /// across both open `EditorView` buffers and on-disk workspace files.
    pub fn undo_workspace_edit_live(&mut self) -> usize {
        self.undo_last_workspace_edit()
    }

    /// Redo the most recently undone cross-file edit transaction across open & on-disk files.
    pub fn redo_workspace_edit_live(&mut self) -> usize {
        let mut docs_map: HashMap<String, Arc<parking_lot::RwLock<TextDocument>>> = HashMap::new();
        let mut disk_targets: Vec<(String, PathBuf)> = Vec::new();
        if let Some(peek) = self.workspace_undo_stack.peek_redo() {
            for f in &peek.files {
                if let Some(doc) = self
                    .view
                    .editor_area
                    .any_editor_for_uri(&f.doc_id)
                    .and_then(|ed| ed.document.clone())
                {
                    docs_map.insert(f.doc_id.clone(), doc);
                } else {
                    let path = rustcode_platform::file_uri_to_path(&f.doc_id);
                    if path.is_file() {
                        if let Ok(content) = std::fs::read_to_string(&path) {
                            let doc = Arc::new(parking_lot::RwLock::new(TextDocument::new(
                                &content,
                                Some(path.clone()),
                                None,
                            )));
                            docs_map.insert(f.doc_id.clone(), doc);
                            disk_targets.push((f.doc_id.clone(), path));
                        }
                    }
                }
            }
        }
        let Some(outcome) = self.workspace_undo_stack.redo_documents(&docs_map) else {
            return 0;
        };
        for (uri, path) in disk_targets {
            if outcome.affected_docs.contains(&uri) {
                if let Some(doc) = docs_map.get(&uri) {
                    let text = doc.read().text();
                    let _ = self.file_system.write_atomic_sync(&path, &text);
                }
            }
        }
        for uri in &outcome.affected_docs {
            self.view.editor_area.for_each_editor_for_uri_mut(uri, |ed| {
                ed.sync_external_document_change();
                ed.recompute_folding();
            });
        }
        self.view.editor_area.sync_dirty_states();
        self.sync_document_lifecycle();
        self.sync_diagnostics();
        self.sync_configuration();
        outcome.affected_docs.len()
    }

    // ── Complete M4.2 / M4.4 Command Dispatch ───────────────────────────────

    fn edit_active_editor(&mut self, edit: impl FnOnce(&mut EditorView) -> bool) {
        let changed = self.view.editor_area.active_editor_mut().is_some_and(edit);
        if changed {
            self.view.editor_area.sync_dirty_states();
            self.sync_document_lifecycle();
        }
        self.sync_live_status_bar_items();
    }

    /// Dispatch all M4.2 / M4.4 editor navigation, multi-cursor, editing, folding, peek & diff commands.
    pub(super) fn handle_phase4_editor_command(&mut self, command_id: &str) -> bool {
        if self.handle_diff_editor_command(command_id) {
            return true;
        }
        match command_id {
            // Word navigation & deletion
            "cursorWordLeft" => self.edit_active_editor(|e| {
                e.move_cursor_word_left(false);
                false
            }),
            "cursorWordLeftSelect" => self.edit_active_editor(|e| {
                e.move_cursor_word_left(true);
                false
            }),
            "cursorWordRight" => self.edit_active_editor(|e| {
                e.move_cursor_word_right(false);
                false
            }),
            "cursorWordRightSelect" => self.edit_active_editor(|e| {
                e.move_cursor_word_right(true);
                false
            }),
            "deleteWordLeft" => self.edit_active_editor(EditorView::delete_word_left),
            "deleteWordRight" => self.edit_active_editor(EditorView::delete_word_right),

            // Subword (CamelCase / snake_case) navigation & deletion
            "cursorWordPartLeft" => self.edit_active_editor(|e| {
                e.move_cursor_word_part_left(false);
                false
            }),
            "cursorWordPartLeftSelect" => self.edit_active_editor(|e| {
                e.move_cursor_word_part_left(true);
                false
            }),
            "cursorWordPartRight" => self.edit_active_editor(|e| {
                e.move_cursor_word_part_right(false);
                false
            }),
            "cursorWordPartRightSelect" => self.edit_active_editor(|e| {
                e.move_cursor_word_part_right(true);
                false
            }),
            "deleteWordPartLeft" => self.edit_active_editor(EditorView::delete_word_part_left),
            "deleteWordPartRight" => self.edit_active_editor(EditorView::delete_word_part_right),

            // PageUp/Down, Ctrl+Home/End, Ctrl+Up/Down viewport scroll
            "cursorPageUp" => self.edit_active_editor(|e| {
                e.move_cursor_page_up(false);
                false
            }),
            "cursorPageUpSelect" => self.edit_active_editor(|e| {
                e.move_cursor_page_up(true);
                false
            }),
            "cursorPageDown" => self.edit_active_editor(|e| {
                e.move_cursor_page_down(false);
                false
            }),
            "cursorPageDownSelect" => self.edit_active_editor(|e| {
                e.move_cursor_page_down(true);
                false
            }),
            "cursorTop" => self.edit_active_editor(|e| {
                e.move_cursor_document_start(false);
                false
            }),
            "cursorTopSelect" => self.edit_active_editor(|e| {
                e.move_cursor_document_start(true);
                false
            }),
            "cursorBottom" => self.edit_active_editor(|e| {
                e.move_cursor_document_end(false);
                false
            }),
            "cursorBottomSelect" => self.edit_active_editor(|e| {
                e.move_cursor_document_end(true);
                false
            }),
            "scrollLineUp" => self.edit_active_editor(|e| {
                e.scroll_viewport_lines(-1.0);
                false
            }),
            "scrollLineDown" => self.edit_active_editor(|e| {
                e.scroll_viewport_lines(1.0);
                false
            }),

            // Line selection, insert line above/below, jump to bracket
            "expandLineSelection" => self.edit_active_editor(|e| {
                e.select_line();
                false
            }),
            "editor.action.insertLineAfter" => self.edit_active_editor(EditorView::insert_line_below),
            "editor.action.insertLineBefore" => {
                self.edit_active_editor(EditorView::insert_line_above)
            }
            "editor.action.jumpToBracket" => self.edit_active_editor(|e| {
                e.jump_to_matching_bracket();
                false
            }),

            // Join/Sort/Dedupe/TransformCase/Transpose/Overtype/cursorRedo/BlockComment
            "editor.action.joinLines" => self.edit_active_editor(EditorView::join_lines),
            "editor.action.sortLinesAscending" => {
                self.edit_active_editor(EditorView::sort_lines_ascending)
            }
            "editor.action.sortLinesDescending" => {
                self.edit_active_editor(EditorView::sort_lines_descending)
            }
            "editor.action.removeDuplicateLines" => {
                self.edit_active_editor(EditorView::delete_duplicate_lines)
            }
            "editor.action.transformToUppercase" => {
                self.edit_active_editor(|e| e.transform_case(TransformCaseKind::Upper))
            }
            "editor.action.transformToLowercase" => {
                self.edit_active_editor(|e| e.transform_case(TransformCaseKind::Lower))
            }
            "editor.action.transformToTitlecase" => {
                self.edit_active_editor(|e| e.transform_case(TransformCaseKind::Title))
            }
            "editor.action.transformToSnakecase" => {
                self.edit_active_editor(|e| e.transform_case(TransformCaseKind::Snake))
            }
            "editor.action.transformToCamelcase" => {
                self.edit_active_editor(|e| e.transform_case(TransformCaseKind::Camel))
            }
            "editor.action.transformToKebabcase" => {
                self.edit_active_editor(|e| e.transform_case(TransformCaseKind::Kebab))
            }
            "editor.action.transpose" => {
                self.edit_active_editor(EditorView::transpose_characters)
            }
            "editor.action.toggleOvertypeInsertMode" => self.edit_active_editor(|e| {
                e.toggle_overtype_mode();
                false
            }),
            "cursorRedo" => self.edit_active_editor(|e| {
                e.cursor_redo();
                false
            }),
            "editor.action.blockComment" => {
                self.edit_active_editor(EditorView::toggle_block_comment)
            }

            // Multi-cursor: Ctrl+K Ctrl+D, Shift+Alt+I, box/column selection
            "editor.action.moveSelectionToNextFindMatch" => self.edit_active_editor(|e| {
                e.move_selection_to_next_find_match();
                false
            }),
            "editor.action.insertCursorAtEndOfEachLineSelected" => self.edit_active_editor(|e| {
                e.add_cursors_to_line_ends();
                false
            }),
            "cursorColumnSelectUp" => self.edit_active_editor(|e| {
                e.column_select_up();
                false
            }),
            "cursorColumnSelectDown" => self.edit_active_editor(|e| {
                e.column_select_down();
                false
            }),
            "cursorColumnSelectLeft" => self.edit_active_editor(|e| {
                e.column_select_left();
                false
            }),
            "cursorColumnSelectRight" => self.edit_active_editor(|e| {
                e.column_select_right();
                false
            }),
            "cursorColumnSelectPageUp" => self.edit_active_editor(|e| {
                e.column_select_page_up();
                false
            }),
            "cursorColumnSelectPageDown" => self.edit_active_editor(|e| {
                e.column_select_page_down();
                false
            }),

            // Formatting & whitespace commands
            "editor.action.formatSelection" => {
                if let Some(range) = self.view.editor_area.active_editor_mut().and_then(|e| {
                    e.request_format_selection();
                    e.take_format_selection_request()
                }) {
                    self.trigger_range_formatting(range);
                }
            }
            "editor.action.trimTrailingWhitespace" => {
                self.edit_active_editor(EditorView::trim_trailing_whitespace)
            }
            "editor.action.insertFinalNewline" => {
                self.edit_active_editor(EditorView::insert_final_newline)
            }
            "editor.action.trimFinalNewlines" => {
                self.edit_active_editor(EditorView::trim_final_newlines)
            }

            // Fold Levels 1-7 / Comments / Regions / Imports / Recursive / Manual
            "editor.foldLevel1" => self.edit_active_editor(|e| {
                e.fold_level(1);
                false
            }),
            "editor.foldLevel2" => self.edit_active_editor(|e| {
                e.fold_level(2);
                false
            }),
            "editor.foldLevel3" => self.edit_active_editor(|e| {
                e.fold_level(3);
                false
            }),
            "editor.foldLevel4" => self.edit_active_editor(|e| {
                e.fold_level(4);
                false
            }),
            "editor.foldLevel5" => self.edit_active_editor(|e| {
                e.fold_level(5);
                false
            }),
            "editor.foldLevel6" => self.edit_active_editor(|e| {
                e.fold_level(6);
                false
            }),
            "editor.foldLevel7" => self.edit_active_editor(|e| {
                e.fold_level(7);
                false
            }),
            "editor.foldAllBlockComments" => self.edit_active_editor(|e| {
                e.fold_all_comments();
                false
            }),
            "editor.foldAllMarkerRegions" => self.edit_active_editor(|e| {
                e.fold_all_regions();
                false
            }),
            "editor.unfoldAllMarkerRegions" => self.edit_active_editor(|e| {
                e.unfold_all_regions();
                false
            }),
            "editor.foldImports" => self.edit_active_editor(|e| {
                e.fold_all_imports();
                false
            }),
            "editor.foldRecursively" => self.edit_active_editor(|e| {
                e.fold_recursively_at_cursor();
                false
            }),
            "editor.unfoldRecursively" => self.edit_active_editor(|e| {
                e.unfold_recursively_at_cursor();
                false
            }),
            "editor.createFoldingRangeFromSelection" => self.edit_active_editor(|e| {
                e.create_manual_fold_from_selection();
                false
            }),
            "editor.removeManualFoldingRanges" => self.edit_active_editor(|e| {
                e.remove_manual_fold_at_cursor();
                false
            }),

            // Peek Implementation / TypeDefinition / CallHierarchy / TypeHierarchy
            "editor.action.peekImplementation" => {
                if let Some(pos) = self
                    .view
                    .editor_area
                    .active_editor()
                    .map(EditorView::primary_position)
                {
                    self.trigger_implementation_at(pos);
                }
            }
            "editor.action.peekTypeDefinition" => {
                if let Some(pos) = self
                    .view
                    .editor_area
                    .active_editor()
                    .map(EditorView::primary_position)
                {
                    self.trigger_type_definition_at(pos);
                }
            }
            "editor.action.peekCallHierarchy" => {
                if let Some(pos) = self
                    .view
                    .editor_area
                    .active_editor()
                    .map(EditorView::primary_position)
                {
                    self.trigger_peek_call_hierarchy_at(pos, HierarchyMode::CallIncoming);
                }
            }
            "editor.action.peekTypeHierarchy" => {
                if let Some(pos) = self
                    .view
                    .editor_area
                    .active_editor()
                    .map(EditorView::primary_position)
                {
                    self.trigger_peek_type_hierarchy_at(pos, HierarchyMode::TypeSupertypes);
                }
            }

            // Cross-file workspace redo
            "workbench.action.redoWorkspaceEdit" => {
                self.redo_workspace_edit_live();
            }

            _ => return false,
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustcode_editor::view::{
        CursorStyle, LineNumbersMode, MinimapRenderMode, MinimapSide, RenderWhitespace,
        WrappingIndent,
    };
    use rustcode_editor::AutoSaveMode;
    use rustcode_protocols::lsp::{LspPosition, LspRange, LspTextEdit, WorkspaceEdit};
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn make_phase4_temp_dir(tag: &str) -> PathBuf {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "rustcode_w3a_p4_{tag}_{}_{}",
            std::process::id(),
            n
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn select_all_in_editor(ed: &mut EditorView) {
        let (last_l, last_c) = {
            let buf = ed.buffer.read();
            let ll = buf.line_count().saturating_sub(1);
            let lc = buf
                .get_line_content(ll)
                .map(|s| s.chars().count())
                .unwrap_or(0);
            (ll, lc)
        };
        let sel = ed.cursor_state.primary_mut();
        sel.anchor = Position::new(0, 0);
        sel.active = Position::new(last_l, last_c);
    }

    #[test]
    fn test_phase4_autosave_default_off_and_close_unregister() {
        let dir = make_phase4_temp_dir("autosave");
        let file = dir.join("note.txt");
        std::fs::write(&file, "initial").unwrap();

        let mut win = WorkbenchWindow::default();
        // Default `files.autoSave` MUST be `"off"`.
        assert_eq!(win.auto_save.config().mode, AutoSaveMode::Off);
        assert!(win.open_path(&file, false));

        // Edit while autoSave == "off": tick_auto_save must NOT write to disk.
        if let Some(ed) = win.view.editor_area.active_editor_mut() {
            ed.insert_text(" edited");
        }
        win.sync_document_lifecycle();
        assert_eq!(win.tick_auto_save(), 0);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "initial");

        // Enable `afterDelay` with 0ms delay -> edit -> tick saves to disk.
        win.config
            .load_user_settings(r#"{ "files.autoSave": "afterDelay", "files.autoSaveDelay": 0 }"#)
            .unwrap();
        win.sync_configuration();
        assert_eq!(win.auto_save.config().mode, AutoSaveMode::AfterDelay);

        if let Some(ed) = win.view.editor_area.active_editor_mut() {
            ed.insert_text("!");
        }
        win.sync_document_lifecycle();
        let saved = win.tick_auto_save();
        assert_eq!(saved, 1);
        assert!(std::fs::read_to_string(&file).unwrap().contains("edited!"));

        // Close editor -> AutoSaveService unregisters AND closed path is queued for Wave 3B runtime.
        win.handle_builtin_command_effects("workbench.action.closeActiveEditor");
        assert_eq!(win.auto_save.registered_count(), 0);
        let closed = win.take_closed_document_paths();
        assert!(closed
            .iter()
            .any(|p| rustcode_platform::paths_equivalent(p, &file)));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_phase4_editor_settings_sync_and_language_override() {
        let dir = make_phase4_temp_dir("settings_sync");
        let rs_file = dir.join("main.rs");
        // No indented lines: with `editor.detectIndentation` on, indentation found in the file
        // would win over `[rust]`'s `editor.tabSize`, as in VS Code.
        std::fs::write(&rs_file, "fn main() {\nlet x = 1;\n}\n").unwrap();

        let mut win = WorkbenchWindow::default();
        win.config
            .load_user_settings(
                r#"{
                    "editor.maxTokenizationLineLength": 12345,
                    "editor.wordSeparators": "`~!@#",
                    "editor.renderWhitespace": "all",
                    "editor.renderControlCharacters": false,
                    "editor.rulers": [80, 120],
                    "editor.lineNumbers": "relative",
                    "editor.cursorStyle": "block",
                    "editor.wrappingIndent": "deepIndent",
                    "editor.minimap.renderCharacters": true,
                    "editor.minimap.side": "left",
                    "editor.stickyScroll.maxLineCount": 9,
                    "[rust]": {
                        "editor.tabSize": 2
                    }
                }"#,
            )
            .unwrap();

        assert!(win.open_path(&rs_file, false));
        win.sync_configuration();

        let ed = win.view.editor_area.active_editor().unwrap();
        assert_eq!(ed.max_tokenization_line_length, 12345);
        assert_eq!(ed.word_separators, "`~!@#");
        assert_eq!(ed.render_whitespace, RenderWhitespace::All);
        assert!(!ed.render_control_characters);
        assert_eq!(ed.rulers, vec![80, 120]);
        assert_eq!(ed.line_numbers, LineNumbersMode::Relative);
        assert_eq!(ed.cursor_style, CursorStyle::Block);
        assert_eq!(ed.wrapping_indent, WrappingIndent::DeepIndent);
        assert_eq!(ed.minimap_state.render_mode, MinimapRenderMode::Characters);
        assert_eq!(ed.minimap_state.side, MinimapSide::Left);
        assert_eq!(ed.sticky_scroll_max_lines, 9);
        assert_eq!(ed.tab_size, 2);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_phase4_extension_language_config_and_snippets_live_propagation() {
        let mut win = WorkbenchWindow::default();
        win.view.editor_area.snippet_registry.register_snippet(
            "rust",
            rustcode_editor::SnippetDefinition {
                name: "Wave 3A Demo".to_string(),
                prefixes: vec!["w3snip".to_string()],
                body: "fn ${1:demo}() { $0 }".to_string(),
                description: Some("Wave 3A live snippet".to_string()),
                scope: Some("rust".to_string()),
            },
        );
        win.open_file("file:///demo.rs", "demo.rs", "w3", false);

        let ed = win.view.editor_area.active_editor().unwrap();
        let snips = ed.snippet_registry.matching_prefix("rust", "w3");
        assert!(snips.iter().any(|s| s.prefixes.iter().any(|p| p == "w3snip")));
        assert_eq!(
            ed.language_config
                .as_ref()
                .and_then(|c| c.comments.line_comment.as_deref()),
            Some("//")
        );
    }

    #[test]
    fn test_phase4_editable_diff_editor_compare_saved_clipboard_hunk_nav_and_save() {
        let dir = make_phase4_temp_dir("diff_edit");
        let file = dir.join("app.rs");
        std::fs::write(&file, "line1\nline2\nline3\n").unwrap();

        let mut win = WorkbenchWindow::default();
        win.set_local_history_root(dir.join(".local-history"));
        assert!(win.open_path(&file, false));
        // Modify open buffer without saving
        if let Some(ed) = win.view.editor_area.active_editor_mut() {
            *ed.buffer.write() =
                rustcode_editor::PieceTable::from_str("line1\nLINE2_CHANGED\nline3\n");
            if let Some(doc) = &ed.document {
                doc.write().is_dirty = true;
            }
        }

        // Open Compare with Saved diff tab
        assert!(win.handle_workbench_command("workbench.action.files.compareWithSaved"));
        let diff_uri = win
            .view
            .editor_area
            .model
            .current_group_ref()
            .active_tab()
            .unwrap()
            .uri
            .clone();
        assert!(diff_uri.starts_with("diff://saved/"));

        // Verify DiffEditorView is editable on the modified side and compareEditor change commands navigate hunks
        {
            let dv = win.view.editor_area.diff_editors.get_mut(&diff_uri).unwrap();
            assert!(dv.modified_editable);
            dv.modified_text = "line1\nLINE2_FROM_DIFF\nline3\n".to_string();
        }
        assert!(win.handle_workbench_command("workbench.action.compareEditor.nextChange"));
        assert!(win.handle_workbench_command("workbench.action.compareEditor.previousChange"));

        // Save active Diff tab -> writes modified side to disk AND syncs open editor!
        assert!(win.save_active_file());
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "line1\nLINE2_FROM_DIFF\nline3\n"
        );
        let file_uri = rustcode_platform::path_to_file_uri(&file);
        assert_eq!(
            win.view.editor_area.editors.get(&file_uri).unwrap().text(),
            "line1\nLINE2_FROM_DIFF\nline3\n"
        );

        // Switch back to file tab and Compare with Clipboard
        assert!(win.open_path(&file, false));
        let _ = win.clipboard_backend.write_text("clipboard_line\n");
        assert!(win.handle_workbench_command("workbench.files.action.compareWithClipboard"));
        let clip_uri = win
            .view
            .editor_area
            .model
            .current_group_ref()
            .active_tab()
            .unwrap()
            .uri
            .clone();
        assert!(clip_uri.starts_with("diff://clipboard/"));
        assert!(win.view.editor_area.diff_editors.contains_key(&clip_uri));

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Iteration 2 note N9: typing in the read-only hex viewer must not leave an unsaved dot,
    /// before or after save, nor a hot-exit backup that comes back after a restart.
    #[test]
    fn test_read_only_binary_viewer_never_becomes_dirty() {
        use rustcode_platform::backups::{BackupEntry, BackupService};
        use rustcode_platform::keybindings::Modifiers;
        use rustcode_platform::render::{KeyCode, KeyEvent, MockRenderSurface};

        let dir = make_phase4_temp_dir("binary_typing");
        let ws = dir.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let bin_file = ws.join("binary.bin");
        let raw_bytes: Vec<u8> = vec![0x7F, b'E', b'L', b'F', 0x00, 0x01, 0x02, 0xFF, 0xFE, 0x00];
        std::fs::write(&bin_file, &raw_bytes).unwrap();
        let bin_uri = rustcode_platform::path_to_file_uri(&bin_file);
        let backups_root = dir.join("Backups");

        let service = Arc::new(BackupService::new(backups_root.clone(), Some(&ws)));
        let mut win = WorkbenchWindow::default().with_backup_service(Arc::clone(&service));
        win.open_workspace(&ws);
        let mut surface = MockRenderSurface::new(1280.0, 800.0);
        let bounds = Rect::from_xywh(0.0, 0.0, 1280.0, 800.0);
        assert!(win.open_path(&bin_file, false));
        win.render(&mut surface);
        let tab_dirty = |win: &WorkbenchWindow| {
            win.view.editor_area.model.current_group_ref().active_tab().unwrap().is_dirty
        };

        let none = Modifiers::none();
        let ctrl = Modifiers {
            ctrl: true,
            ..Modifiers::none()
        };
        for (code, mods) in [
            (KeyCode::Char('a'), none),
            (KeyCode::Enter, none),
            (KeyCode::Tab, none),
            (KeyCode::Backspace, none),
            (KeyCode::Delete, none),
            (KeyCode::Char('v'), ctrl),
        ] {
            win.dispatch_event(&InputEvent::KeyDown(KeyEvent::new(code.clone(), mods)), bounds);
            win.render(&mut surface);
            let ed = win.view.editor_area.active_editor().unwrap();
            assert_eq!(
                ed.visible_inline_message(),
                Some(rustcode_editor::view::READ_ONLY_EDIT_MESSAGE),
                "{code:?}"
            );
        }
        win.dispatch_event(&InputEvent::ImeCommit("q".into()), bounds);
        win.render(&mut surface);
        let ed = win.view.editor_area.active_editor().unwrap();
        assert!(!ed.is_dirty());
        assert!(!tab_dirty(&win));

        // Whatever path marks the document changed, it never shows as unsaved.
        if let Some(doc) = &ed.document {
            let mut d = doc.write();
            d.mark_edited();
            assert!(!d.is_dirty);
            d.is_dirty = true;
        }
        win.view.editor_area.sync_dirty_states();
        win.sync_document_lifecycle();
        assert!(!win.view.editor_area.active_editor().unwrap().is_dirty());
        assert!(!tab_dirty(&win));
        assert_eq!(win.flush_backups(), 0);
        let _ = win.save_active_file();
        assert_eq!(std::fs::read(&bin_file).unwrap(), raw_bytes);
        assert!(!tab_dirty(&win));

        // A backup left from before (hand test: the dot came back after a restart) is dropped.
        service.stage_dirty(BackupEntry {
            uri: bin_uri.clone(),
            title: "binary.bin".into(),
            file_path: Some(bin_file.clone()),
            is_untitled: false,
            encoding: "utf8".into(),
            eol: "\n".into(),
            version: 9,
            content: "00000000  7f 45 4c 46 typed".into(),
            updated_at_epoch_secs: 0,
        });
        service.flush_all();
        assert!(service.has_workspace_backups());
        let service2 = Arc::new(BackupService::new(backups_root, Some(&ws)));
        let mut win2 = WorkbenchWindow::default().with_backup_service(Arc::clone(&service2));
        win2.open_workspace(&ws);
        assert_eq!(win2.restore_workspace_backups(), 0);
        assert!(win2.view.editor_area.any_editor_for_uri(&bin_uri).is_none());
        assert!(!service2.has_workspace_backups());
        assert_eq!(std::fs::read(&bin_file).unwrap(), raw_bytes);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_phase4_binary_hex_viewer_readonly_preserves_disk_bytes() {
        let dir = make_phase4_temp_dir("binary_hex");
        let bin_file = dir.join("payload.bin");
        let raw_bytes: Vec<u8> = vec![0x7F, b'E', b'L', b'F', 0x00, 0x01, 0x02, 0xFF, 0xFE, 0x00];
        std::fs::write(&bin_file, &raw_bytes).unwrap();

        let mut win = WorkbenchWindow::default();
        assert!(win.open_path(&bin_file, false));

        let ed = win.view.editor_area.active_editor().unwrap();
        assert!(ed.is_binary_viewer());
        assert!(ed.is_read_only);
        assert!(ed.text().contains("7f 45 4c 46") || ed.text().contains("7F 45 4C 46"));

        // Attempt save on read-only binary viewer -> disk bytes MUST remain bit-exact!
        let _ = win.save_active_file();
        assert_eq!(std::fs::read(&bin_file).unwrap(), raw_bytes);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_phase4_workspace_undo_redo_across_workspace_edit_and_replace_all() {
        let dir = make_phase4_temp_dir("ws_undo");
        let file_a = dir.join("a.rs");
        let file_b = dir.join("b.rs");
        std::fs::write(&file_a, "let foo = 1;\n").unwrap();
        std::fs::write(&file_b, "let foo = 2;\n").unwrap();

        let mut win = WorkbenchWindow::default();
        win.open_workspace(&dir);
        assert!(win.open_path(&file_a, false));
        assert!(win.open_path(&file_b, false));

        // 1. Multi-file WorkspaceEdit -> undo -> redo
        let uri_a = rustcode_platform::path_to_file_uri(&file_a);
        let uri_b = rustcode_platform::path_to_file_uri(&file_b);
        let mut changes = HashMap::new();
        changes.insert(
            uri_a.clone(),
            vec![LspTextEdit {
                range: LspRange::new(LspPosition::new(0, 4), LspPosition::new(0, 7)),
                new_text: "bar".to_string(),
            }],
        );
        changes.insert(
            uri_b.clone(),
            vec![LspTextEdit {
                range: LspRange::new(LspPosition::new(0, 4), LspPosition::new(0, 7)),
                new_text: "bar".to_string(),
            }],
        );
        let edit = WorkspaceEdit {
            changes: Some(changes),
            document_changes: None,
        };
        assert_eq!(
            win.apply_workspace_edit_with_undo("Rename foo->bar", &edit),
            2
        );
        assert_eq!(win.view.editor_area.editors[&uri_a].text(), "let bar = 1;\n");
        assert_eq!(win.view.editor_area.editors[&uri_b].text(), "let bar = 2;\n");

        assert!(win.undo_last_workspace_edit() >= 2);
        assert_eq!(win.view.editor_area.editors[&uri_a].text(), "let foo = 1;\n");
        assert_eq!(win.view.editor_area.editors[&uri_b].text(), "let foo = 2;\n");

        assert!(win.redo_workspace_edit_live() >= 2);
        assert_eq!(win.view.editor_area.editors[&uri_a].text(), "let bar = 1;\n");
        assert_eq!(win.view.editor_area.editors[&uri_b].text(), "let bar = 2;\n");

        // 2. Multi-file Replace All -> undo via WorkspaceUndoStack
        win.view.search_view.query.query = "bar".to_string();
        win.view.search_view.replace_text = "baz".to_string();
        let outcome = win.execute_workspace_replace().unwrap();
        assert_eq!(outcome.files_modified, 2);
        assert_eq!(win.view.editor_area.editors[&uri_a].text(), "let baz = 1;\n");
        assert_eq!(win.view.editor_area.editors[&uri_b].text(), "let baz = 2;\n");

        assert!(win.undo_last_workspace_edit() >= 2);
        assert_eq!(win.view.editor_area.editors[&uri_a].text(), "let bar = 1;\n");
        assert_eq!(win.view.editor_area.editors[&uri_b].text(), "let bar = 2;\n");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_workspace_edit_undo_removes_created_files_and_preserves_stack_order() {
        use rustcode_protocols::lsp::{
            DocumentChange, OptionalVersionedTextDocumentIdentifier, TextDocumentEdit,
        };

        let dir = make_phase4_temp_dir("ws_undo_create_delete");
        let file_a = dir.join("a.rs");
        let file_b = dir.join("b.rs");
        let created = dir.join("generated.rs");
        let deleted = dir.join("obsolete.rs");
        std::fs::write(&file_a, "pub fn old_fn() {}\n").unwrap();
        std::fs::write(&file_b, "pub fn call() { old_fn(); }\n").unwrap();
        std::fs::write(&deleted, "pub const LEGACY: usize = 1;\n").unwrap();

        let mut win = WorkbenchWindow::default();
        win.open_workspace(&dir);
        assert!(win.open_path(&file_a, false));
        assert!(win.open_path(&file_b, false));

        // Empty-stack undo must return 0 cleanly without recursing.
        assert_eq!(win.undo_last_workspace_edit(), 0);
        assert_eq!(win.undo_workspace_edit_live(), 0);

        let uri_a = rustcode_platform::path_to_file_uri(&file_a);
        let uri_b = rustcode_platform::path_to_file_uri(&file_b);
        let uri_created = rustcode_platform::path_to_file_uri(&created);
        let uri_deleted = rustcode_platform::path_to_file_uri(&deleted);

        let edit = WorkspaceEdit {
            changes: None,
            document_changes: Some(vec![
                DocumentChange::CreateFile { uri: uri_created },
                DocumentChange::DeleteFile { uri: uri_deleted },
                DocumentChange::Edit(TextDocumentEdit {
                    text_document: OptionalVersionedTextDocumentIdentifier {
                        uri: uri_a.clone(),
                        version: None,
                    },
                    edits: vec![LspTextEdit {
                        range: LspRange::new(LspPosition::new(0, 7), LspPosition::new(0, 13)),
                        new_text: "new_fn".to_string(),
                    }],
                }),
                DocumentChange::Edit(TextDocumentEdit {
                    text_document: OptionalVersionedTextDocumentIdentifier {
                        uri: uri_b.clone(),
                        version: None,
                    },
                    edits: vec![LspTextEdit {
                        range: LspRange::new(LspPosition::new(0, 16), LspPosition::new(0, 22)),
                        new_text: "new_fn".to_string(),
                    }],
                }),
            ]),
        };

        assert!(win.apply_workspace_edit_with_undo("Refactor Rename", &edit) >= 4);
        assert!(created.exists());
        assert!(!deleted.exists());
        assert_eq!(win.view.editor_area.editors[&uri_a].text(), "pub fn new_fn() {}\n");
        assert_eq!(
            win.view.editor_area.editors[&uri_b].text(),
            "pub fn call() { new_fn(); }\n"
        );

        // Interleave a Replace All transaction (only pushed to `workspace_undo_stack`):
        // undoing Replace All MUST NOT pop or touch the earlier WorkspaceEdit snapshot.
        win.view.search_view.query.query = "new_fn".to_string();
        win.view.search_view.replace_text = "latest_fn".to_string();
        let replace_out = win.execute_workspace_replace().unwrap();
        assert_eq!(replace_out.files_modified, 2);
        assert_eq!(
            win.view.editor_area.editors[&uri_a].text(),
            "pub fn latest_fn() {}\n"
        );

        // 1st undo reverts Replace All only; `created` remains on disk.
        assert_eq!(win.undo_last_workspace_edit(), 2);
        assert!(created.exists());
        assert!(!deleted.exists());
        assert_eq!(win.view.editor_area.editors[&uri_a].text(), "pub fn new_fn() {}\n");

        // 2nd undo reverts WorkspaceEdit text buffers, deletes `created`, and restores `deleted`.
        let reverted = win.undo_last_workspace_edit();
        assert!(reverted >= 4);
        assert!(!created.exists());
        assert_eq!(
            std::fs::read_to_string(&deleted).unwrap(),
            "pub const LEGACY: usize = 1;\n"
        );
        assert_eq!(win.view.editor_area.editors[&uri_a].text(), "pub fn old_fn() {}\n");
        assert_eq!(
            win.view.editor_area.editors[&uri_b].text(),
            "pub fn call() { old_fn(); }\n"
        );

        // Stacks are now empty again; further undo returns 0 cleanly.
        assert_eq!(win.undo_last_workspace_edit(), 0);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_phase4_m42_m44_editing_folding_and_multicursor_commands() {
        let mut win = WorkbenchWindow::default();
        win.open_file("file:///edit.rs", "edit.rs", "beta   \nalpha\nalpha\n", false);

        // Trim trailing whitespace
        assert!(win.handle_workbench_command("editor.action.trimTrailingWhitespace"));
        assert_eq!(
            win.view.editor_area.active_editor().unwrap().text(),
            "beta\nalpha\nalpha\n"
        );

        // Sort lines ascending & remove duplicate lines
        if let Some(ed) = win.view.editor_area.active_editor_mut() {
            select_all_in_editor(ed);
        }
        assert!(win.handle_workbench_command("editor.action.sortLinesAscending"));
        assert!(win.handle_workbench_command("editor.action.removeDuplicateLines"));
        assert_eq!(
            win.view.editor_area.active_editor().unwrap().text(),
            "alpha\nbeta\n"
        );

        // Transform to uppercase
        if let Some(ed) = win.view.editor_area.active_editor_mut() {
            select_all_in_editor(ed);
        }
        assert!(win.handle_workbench_command("editor.action.transformToUppercase"));
        assert_eq!(
            win.view.editor_area.active_editor().unwrap().text(),
            "ALPHA\nBETA\n"
        );

        // Join lines
        assert!(win.handle_workbench_command("editor.action.joinLines"));
        assert_eq!(
            win.view.editor_area.active_editor().unwrap().text(),
            "ALPHA BETA\n"
        );

        // Multi-cursor & folding commands execute cleanly
        win.open_file(
            "file:///fold.rs",
            "fold.rs",
            "/* comment\n   line2 */\nfn main() {\n    let x = 1;\n    let x = 2;\n}\n",
            false,
        );
        if let Some(ed) = win.view.editor_area.active_editor_mut() {
            select_all_in_editor(ed);
        }
        assert!(win.handle_workbench_command("editor.action.insertCursorAtEndOfEachLineSelected"));
        assert!(
            win.view
                .editor_area
                .active_editor()
                .unwrap()
                .cursor_state
                .selections
                .len()
                > 1
        );
        assert!(win.handle_workbench_command("editor.foldAllBlockComments"));
        assert!(win.handle_workbench_command("editor.foldLevel1"));
        win.handle_builtin_command_effects("editor.unfoldAll");
    }

    #[test]
    fn test_phase4_gutter_fold_click_hides_folded_lines() {
        use rustcode_platform::render::{
            FontMetrics, InputEvent, MockRenderSurface, MouseButton, MouseEvent, Point, Rect,
        };
        let mut window = WorkbenchWindow::default();
        let mut surface = MockRenderSurface::new(1024.0, 768.0);
        let bounds = Rect::from_xywh(0.0, 0.0, 1024.0, 768.0);
        window.open_file(
            "file:///workspace/fold.rs",
            "fold.rs",
            "fn first() {\n    let hidden_one = 1;\n}\nfn second() {\n    let hidden_two = 2;\n}\n",
            false,
        );
        let _scene_open = window.render(&mut surface);
        let font = FontMetrics::default_monospace();
        let regions = window.view.compute_regions(bounds);
        let content_rect = window.view.editor_area.content_rect(regions.editor_area);
        let gutter_w = window
            .view
            .editor_area
            .active_editor()
            .unwrap()
            .gutter_width(&font);
        let fold_click = InputEvent::MouseDown(MouseEvent::new(
            Point::new(
                content_rect.min_x() + gutter_w - 8.0,
                content_rect.min_y() + 0.5 * font.line_height,
            ),
            MouseButton::Left,
        ));
        assert_eq!(
            window.dispatch_event(&fold_click, bounds),
            EventResult::Consumed
        );
        assert!(window
            .view
            .editor_area
            .active_editor()
            .unwrap()
            .folding_model
            .is_collapsed(0));
        let scene_folded = window.render(&mut surface);
        assert!(!scene_folded.contains_text("hidden_one"));
        assert!(scene_folded.contains_text("hidden_two"));
    }

    #[test]
    fn test_phase4_builtin_snippets_survive_open_file_and_default_keybindings_survive_user_reload() {
        use rustcode_platform::keybindings::KeybindingSource;

        let mut win = WorkbenchWindow::default();

        // 1. Built-in snippets MUST survive `open_file()` (not wiped out by empty EditorAreaView registry).
        win.open_file("file:///workspace/snips.rs", "snips.rs", "fn main() {}\n", false);
        let ed = win.view.editor_area.active_editor().unwrap();
        assert!(
            !ed.snippet_registry.matching_prefix("rust", "fn").is_empty(),
            "built-in Rust `fn` snippet must remain available after open_file()"
        );
        assert!(
            !ed.snippet_registry.matching_prefix("rust", "pfn").is_empty(),
            "built-in Rust `pfn` snippet must remain available after open_file()"
        );

        // Adding a custom snippet keeps both built-in AND custom snippets alive across subsequent opens.
        win.view.editor_area.snippet_registry.register_snippet(
            "rust",
            rustcode_editor::SnippetDefinition {
                name: "Custom Keep Builtins".to_string(),
                prefixes: vec!["ckb".to_string()],
                body: "let ${1:v} = 1;".to_string(),
                description: None,
                scope: Some("rust".to_string()),
            },
        );
        win.open_file("file:///workspace/snips2.rs", "snips2.rs", "fn two() {}\n", false);
        let ed2 = win.view.editor_area.active_editor().unwrap();
        assert!(!ed2.snippet_registry.matching_prefix("rust", "fn").is_empty());
        assert!(!ed2.snippet_registry.matching_prefix("rust", "ckb").is_empty());

        // 2. Phase 4 default keybindings live in `KeybindingSource::Default` with intact `when_raw`
        //    and MUST survive `load_user_keybindings_json("[]")`!
        let active_before = win.keybindings.active_keybindings();
        let expand_entry = active_before
            .iter()
            .find(|(b, _)| b.command == "expandLineSelection")
            .expect("expandLineSelection must be bound");
        assert_eq!(expand_entry.1, KeybindingSource::Default);
        assert_eq!(
            win.keybindings.when_clause("expandLineSelection").as_deref(),
            Some("editorTextFocus")
        );
        assert_eq!(
            win.keybindings
                .when_clause("workbench.action.compareEditor.nextChange")
                .as_deref(),
            Some("textCompareEditorVisible")
        );
        assert_eq!(
            win.keybindings
                .when_clause("workbench.action.editor.nextChange")
                .as_deref(),
            Some("editorTextFocus && !textCompareEditorActive && quickDiffDecorationCount != '0'")
        );
        let empty_ctx = ContextKeyService::new();
        let compare_ctx = ContextKeyService::new();
        compare_ctx.set_bool("textCompareEditorVisible", true);
        let editor_change_ctx = ContextKeyService::new();
        editor_change_ctx.set_bool("editorTextFocus", true);
        editor_change_ctx.set_bool("textCompareEditorActive", false);
        editor_change_ctx.set_i64("quickDiffDecorationCount", 2);
        let editor_clean_ctx = ContextKeyService::new();
        editor_clean_ctx.set_bool("editorTextFocus", true);
        editor_clean_ctx.set_bool("textCompareEditorActive", false);
        editor_clean_ctx.set_i64("quickDiffDecorationCount", 0);
        let alt_f5 = rustcode_platform::keybindings::KeyChord::parse("alt+f5").unwrap();
        let shift_alt_f5 =
            rustcode_platform::keybindings::KeyChord::parse("shift+alt+f5").unwrap();
        let f7 = rustcode_platform::keybindings::KeyChord::parse("f7").unwrap();
        let shift_f7 = rustcode_platform::keybindings::KeyChord::parse("shift+f7").unwrap();
        let escape = rustcode_platform::keybindings::KeyChord::parse("escape").unwrap();
        let diff_ctx = ContextKeyService::new();
        diff_ctx.set_bool("isInDiffEditor", true);
        let acc_diff_ctx = ContextKeyService::new();
        acc_diff_ctx.set_bool("accessibleDiffViewerVisible", true);
        assert!(
            active_before.iter().any(|(b, src)| {
                *src == KeybindingSource::Default
                    && b.command == "workbench.action.compareEditor.nextChange"
                    && b.chord == alt_f5
                    && b.when
                        .as_ref()
                        .is_some_and(|w| w.evaluate(&compare_ctx) && !w.evaluate(&empty_ctx))
            }),
            "alt+f5 compareEditor.nextChange default fallback must match textCompareEditorVisible"
        );
        assert!(
            active_before.iter().any(|(b, src)| {
                *src == KeybindingSource::Default
                    && b.command == "workbench.action.compareEditor.previousChange"
                    && b.chord == shift_alt_f5
                    && b.when
                        .as_ref()
                        .is_some_and(|w| w.evaluate(&compare_ctx) && !w.evaluate(&empty_ctx))
            }),
            "shift+alt+f5 compareEditor.previousChange default fallback must match textCompareEditorVisible"
        );
        assert!(
            !active_before.iter().any(|(b, _)| {
                (b.chord == f7 || b.chord == shift_f7)
                    && matches!(
                        b.command.as_str(),
                        "workbench.action.compareEditor.nextChange"
                            | "workbench.action.compareEditor.previousChange"
                    )
            }),
            "f7/shift+f7 must not bind compareEditor change navigation"
        );
        assert!(
            active_before.iter().any(|(b, src)| {
                *src == KeybindingSource::Default
                    && b.command == "editor.action.accessibleDiffViewer.next"
                    && b.chord == f7
                    && b.when
                        .as_ref()
                        .is_some_and(|w| w.evaluate(&diff_ctx) && !w.evaluate(&empty_ctx))
            }),
            "f7 accessibleDiffViewer.next default fallback must match isInDiffEditor"
        );
        assert!(
            active_before.iter().any(|(b, src)| {
                *src == KeybindingSource::Default
                    && b.command == "editor.action.accessibleDiffViewer.prev"
                    && b.chord == shift_f7
                    && b.when
                        .as_ref()
                        .is_some_and(|w| w.evaluate(&diff_ctx) && !w.evaluate(&empty_ctx))
            }),
            "shift+f7 accessibleDiffViewer.prev default fallback must match isInDiffEditor"
        );
        assert!(
            !active_before.iter().any(|(b, _)| {
                b.command == "closeAccessibleDiffViewer"
                    || (b.chord == escape
                        && b.when
                            .as_ref()
                            .is_some_and(|w| w.evaluate(&acc_diff_ctx) && !w.evaluate(&empty_ctx)))
            }),
            "VS Code has no closeAccessibleDiffViewer default binding; Escape is handled inside the viewer widget"
        );
        assert!(
            active_before.iter().any(|(b, src)| {
                *src == KeybindingSource::Default
                    && b.command == "workbench.action.editor.nextChange"
                    && b.chord == alt_f5
                    && b.when.as_ref().is_some_and(|w| {
                        w.evaluate(&editor_change_ctx)
                            && !w.evaluate(&editor_clean_ctx)
                            && !w.evaluate(&empty_ctx)
                    })
            }),
            "alt+f5 editor.nextChange default fallback must match non-empty quick diff in normal editor"
        );
        assert!(
            active_before.iter().any(|(b, src)| {
                *src == KeybindingSource::Default
                    && b.command == "workbench.action.editor.previousChange"
                    && b.chord == shift_alt_f5
                    && b.when.as_ref().is_some_and(|w| {
                        w.evaluate(&editor_change_ctx)
                            && !w.evaluate(&editor_clean_ctx)
                            && !w.evaluate(&empty_ctx)
                    })
            }),
            "shift+alt+f5 editor.previousChange default fallback must match non-empty quick diff in normal editor"
        );

        // Reload empty user keybindings (as happens on keybindings.json load or ResetKeybinding)
        win.keybindings.load_user_keybindings_json("[]").unwrap();
        assert!(
            win.keybindings
                .effective_keybinding("expandLineSelection")
                .is_some(),
            "Phase 4 default keybindings must survive user keybindings reload"
        );
        assert!(
            win.keybindings
                .effective_keybinding("editor.action.insertLineAfter")
                .is_some()
        );
        assert_eq!(
            win.keybindings
                .when_clause("editor.action.formatSelection")
                .as_deref(),
            Some("editorTextFocus && editorHasSelection")
        );
    }

    #[test]
    fn opened_files_use_their_own_indentation_unless_detection_is_off() {
        let dir = tempfile::tempdir().unwrap();
        let css = dir.path().join("style.css");
        std::fs::write(&css, "body {\n  margin: 0;\n}\n\na {\n  color: red;\n}\n").unwrap();
        let html = dir.path().join("index.html");
        std::fs::write(
            &html,
            "<html>\n  <body>\n    <p>hi</p>\n  </body>\n</html>\n",
        )
        .unwrap();

        let mut win = WorkbenchWindow::default();
        assert!(win.open_path(&css, false));
        win.sync_configuration();
        win.sync_phase4_editor_settings();
        let ed = win.view.editor_area.active_editor().unwrap();
        assert_eq!((ed.insert_spaces, ed.tab_size), (true, 2));
        assert_eq!(
            win.view
                .status_bar
                .model
                .item(crate::statusbar::STATUS_INDENTATION_ID)
                .map(|i| i.text.clone())
                .as_deref(),
            Some("Spaces: 2")
        );
        // A new line inside a block gets two spaces, and so does Tab.
        let ed = win.view.editor_area.active_editor_mut().unwrap();
        ed.set_primary_position(Position::new(0, 6));
        use rustcode_platform::render::{InputEvent, KeyCode, KeyEvent, Rect, View};
        ed.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(
                KeyCode::Enter,
                rustcode_platform::keybindings::Modifiers::none(),
            )),
            Rect::from_xywh(0.0, 0.0, 800.0, 600.0),
        );
        assert_eq!(ed.buffer.read().get_line_content(1).as_deref(), Some("  "));
        assert_eq!(ed.primary_position(), Position::new(1, 2));

        assert!(win.open_path(&html, false));
        win.sync_configuration();
        let ed = win.view.editor_area.active_editor().unwrap();
        assert_eq!((ed.insert_spaces, ed.tab_size), (true, 2));

        // `editor.detectIndentation: false` uses the settings as they are.
        win.config
            .load_user_settings(r#"{ "editor.detectIndentation": false }"#)
            .unwrap();
        win.sync_configuration();
        let ed = win.view.editor_area.active_editor().unwrap();
        assert_eq!((ed.insert_spaces, ed.tab_size), (true, 4));

        // An indentation picked by hand survives a settings sync.
        win.config
            .load_user_settings(r#"{ "editor.detectIndentation": true }"#)
            .unwrap();
        win.set_active_editor_indentation(Some(false), Some(8));
        win.sync_configuration();
        let ed = win.view.editor_area.active_editor().unwrap();
        assert_eq!((ed.insert_spaces, ed.tab_size), (false, 8));
    }
}
