//! Multi-file Refactoring Preview Overlay and Atomic WorkspaceEdit Undo Stack.
//!
//! Supports per-edit and tri-state per-file checkboxes (`apply_checked_edits()`),
//! inline word-level diff preview powered by `rustcode_editor::diff`, vertical scrolling,
//! and full LSP 3.17 `changeAnnotations` (`label`, `needsConfirmation`, `description`).

use parking_lot::Mutex;
use rustcode_editor::diff::{compute_line_diff, compute_word_diff, split_diff_lines, WordSpan};
use rustcode_platform::render::{
    Edges, EventResult, FontMetrics, GlyphRun, InputEvent, KeyCode, MouseButton, Point, Quad, Rect,
    Rgba, Scene, Shadow, View, WorkbenchThemeStyles,
};
use rustcode_protocols::lsp::{
    DocumentChange, LspRange, LspTextEdit, OptionalVersionedTextDocumentIdentifier,
    TextDocumentEdit, WorkspaceEdit,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;

/// Tri-state checkbox status for file and annotation group checkboxes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckboxState {
    Checked,
    Unchecked,
    Indeterminate,
}

impl CheckboxState {
    pub fn symbol(self) -> &'static str {
        match self {
            Self::Checked => "[x]",
            Self::Unchecked => "[ ]",
            Self::Indeterminate => "[-]",
        }
    }
}

/// LSP 3.17 `ChangeAnnotation` metadata attached to annotated text edits and resource operations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangeAnnotation {
    pub label: String,
    #[serde(default)]
    pub needs_confirmation: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// Kind of individual previewed change within a file entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditItemKind {
    TextEdit(LspTextEdit),
    CreateFile { uri: String },
    RenameFile { old_uri: String, new_uri: String },
    DeleteFile { uri: String },
}

/// Individual editable/checkable edit item under a [`FileEditPreview`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditItemPreview {
    pub id: usize,
    pub uri: String,
    pub kind: EditItemKind,
    pub enabled: bool,
    pub annotation_id: Option<String>,
    pub annotation: Option<ChangeAnnotation>,
    pub summary: String,
}

/// One paired line inside the inline word-level diff preview pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineWordDiffPreview {
    pub line_number: usize,
    pub original_line: String,
    pub modified_line: String,
    pub word_spans: Vec<WordSpan>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileEditPreview {
    pub uri: String,
    pub display_path: String,
    pub summary: String,
    pub edit_count: usize,
    pub enabled: bool,
    pub edits: Vec<EditItemPreview>,
    pub expanded: bool,
}

impl FileEditPreview {
    /// Tri-state checkbox reflecting child edit selections.
    pub fn check_state(&self) -> CheckboxState {
        if self.edits.is_empty() {
            return if self.enabled {
                CheckboxState::Checked
            } else {
                CheckboxState::Unchecked
            };
        }
        let enabled_count = self.edits.iter().filter(|e| e.enabled).count();
        if enabled_count == 0 {
            CheckboxState::Unchecked
        } else if enabled_count == self.edits.len() {
            CheckboxState::Checked
        } else {
            CheckboxState::Indeterminate
        }
    }

    pub fn enabled_edit_count(&self) -> usize {
        self.edits.iter().filter(|e| e.enabled).count()
    }

    fn sync_enabled_from_children(&mut self) {
        self.enabled = self.check_state() != CheckboxState::Unchecked;
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RefactorPreviewAction {
    ApplySelected,
    Cancel,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileUndoSnapshot {
    pub uri: String,
    pub path: Option<PathBuf>,
    pub existed_before: bool,
    pub previous_content: Option<String>,
    pub was_open: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceEditUndoEntry {
    pub label: String,
    pub snapshots: Vec<FileUndoSnapshot>,
}

#[derive(Debug, Default)]
pub struct WorkspaceEditUndoStack {
    entries: Vec<WorkspaceEditUndoEntry>,
}

impl WorkspaceEditUndoStack {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, entry: WorkspaceEditUndoEntry) {
        if !entry.snapshots.is_empty() {
            self.entries.push(entry);
        }
    }

    pub fn pop(&mut self) -> Option<WorkspaceEditUndoEntry> {
        self.entries.pop()
    }

    pub fn peek(&self) -> Option<&WorkspaceEditUndoEntry> {
        self.entries.last()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewRowRef {
    File(usize),
    Edit(usize, usize),
}

#[derive(Debug, Default)]
struct PreviewLayoutCache {
    overlay_rect: Option<Rect>,
    list_rect: Option<Rect>,
    diff_rect: Option<Rect>,
    apply_rect: Option<Rect>,
    cancel_rect: Option<Rect>,
    confirm_all_rect: Option<Rect>,
    visible_rows: Vec<(Rect, PreviewRowRef, Rect, Option<Rect>)>, // (row_rect, row_ref, checkbox_rect, chevron_rect)
}

pub struct RefactorPreviewOverlay {
    pub is_visible: bool,
    pub title: String,
    pub edit: Option<WorkspaceEdit>,
    pub files: Vec<FileEditPreview>,
    /// Index into flattened visible rows (`visible_tree_rows()`).
    pub selected_index: usize,
    pub scroll_top: f32,
    pub diff_scroll_top: f32,
    pub change_annotations: BTreeMap<String, ChangeAnnotation>,
    /// Optional in-memory original file contents keyed by URI for accurate word-level diff preview.
    pub original_documents: HashMap<String, String>,
    pub last_action: Option<RefactorPreviewAction>,
    pub last_bounds: Mutex<Option<Rect>>,
    doc_change_orders: HashMap<usize, usize>,
    layout: Mutex<PreviewLayoutCache>,
}

impl Default for RefactorPreviewOverlay {
    fn default() -> Self {
        Self::new()
    }
}

impl RefactorPreviewOverlay {
    pub const HEADER_HEIGHT: f32 = 34.0;
    pub const ROW_HEIGHT: f32 = 24.0;
    pub const DIFF_PANE_HEIGHT: f32 = 112.0;
    pub const FOOTER_HEIGHT: f32 = 38.0;

    pub fn new() -> Self {
        Self {
            is_visible: false,
            title: String::new(),
            edit: None,
            files: Vec::new(),
            selected_index: 0,
            scroll_top: 0.0,
            diff_scroll_top: 0.0,
            change_annotations: BTreeMap::new(),
            original_documents: HashMap::new(),
            last_action: None,
            last_bounds: Mutex::new(None),
            doc_change_orders: HashMap::new(),
            layout: Mutex::new(PreviewLayoutCache::default()),
        }
    }

    pub fn set_original_document(&mut self, uri: impl Into<String>, content: impl Into<String>) {
        self.original_documents.insert(uri.into(), content.into());
    }

    fn display_name_for_uri(uri: &str) -> String {
        rustcode_platform::file_uri_to_path(uri)
            .file_name()
            .and_then(|n| n.to_str())
            .map(ToString::to_string)
            .unwrap_or_else(|| uri.to_string())
    }

    fn summarize_text_edit(edit: &LspTextEdit) -> String {
        let single_line = edit.new_text.replace('\r', "").replace('\n', "↵");
        let snippet = truncate_chars(&single_line, 48);
        format!("L{}: -> \"{}\"", edit.range.start.line + 1, snippet)
    }

    pub fn open(&mut self, title: impl Into<String>, edit: WorkspaceEdit) {
        self.open_with_annotations(title, edit, HashMap::new(), HashMap::new());
    }

    /// Open refactor preview with explicit LSP 3.17 `changeAnnotations` and per-edit annotation IDs.
    ///
    /// Edits whose annotation has `needs_confirmation == true` start unchecked until explicitly
    /// confirmed by the user (matching VS Code's confirmation behavior).
    pub fn open_with_annotations(
        &mut self,
        title: impl Into<String>,
        edit: WorkspaceEdit,
        annotations: HashMap<String, ChangeAnnotation>,
        edit_annotation_ids: HashMap<(String, usize), String>,
    ) {
        let mut by_uri: BTreeMap<String, Vec<EditItemPreview>> = BTreeMap::new();
        let mut doc_change_orders: HashMap<usize, usize> = HashMap::new();
        let mut next_id = 0usize;
        let mut uri_edit_counts: HashMap<String, usize> = HashMap::new();

        if let Some(changes_map) = edit.changes.as_ref() {
            let mut sorted_uris: Vec<String> = changes_map.keys().cloned().collect();
            sorted_uris.sort();
            for uri in sorted_uris {
                if let Some(edits) = changes_map.get(&uri) {
                    let list = by_uri.entry(uri.clone()).or_default();
                    for (edit_idx, te) in edits.iter().enumerate() {
                        let ann_id = edit_annotation_ids.get(&(uri.clone(), edit_idx)).cloned();
                        let ann = ann_id.as_ref().and_then(|id| annotations.get(id)).cloned();
                        let default_enabled = !ann.as_ref().is_some_and(|a| a.needs_confirmation);
                        list.push(EditItemPreview {
                            id: next_id,
                            uri: uri.clone(),
                            kind: EditItemKind::TextEdit(te.clone()),
                            enabled: default_enabled,
                            annotation_id: ann_id,
                            annotation: ann,
                            summary: Self::summarize_text_edit(te),
                        });
                        next_id += 1;
                    }
                    uri_edit_counts.insert(uri, edits.len());
                }
            }
        }

        if let Some(changes) = edit.document_changes.as_ref() {
            for (dc_idx, change) in changes.iter().enumerate() {
                match change {
                    DocumentChange::Edit(tde) => {
                        let uri = tde.text_document.uri.clone();
                        let base_idx = *uri_edit_counts.get(&uri).unwrap_or(&0);
                        let list = by_uri.entry(uri.clone()).or_default();
                        for (idx, te) in tde.edits.iter().enumerate() {
                            let ann_id = edit_annotation_ids
                                .get(&(uri.clone(), base_idx + idx))
                                .cloned();
                            let ann = ann_id.as_ref().and_then(|id| annotations.get(id)).cloned();
                            let default_enabled =
                                !ann.as_ref().is_some_and(|a| a.needs_confirmation);
                            list.push(EditItemPreview {
                                id: next_id,
                                uri: uri.clone(),
                                kind: EditItemKind::TextEdit(te.clone()),
                                enabled: default_enabled,
                                annotation_id: ann_id,
                                annotation: ann,
                                summary: Self::summarize_text_edit(te),
                            });
                            doc_change_orders.insert(next_id, dc_idx);
                            next_id += 1;
                        }
                        uri_edit_counts.insert(uri, base_idx + tde.edits.len());
                    }
                    DocumentChange::CreateFile { uri } => {
                        let ann_id = edit_annotation_ids
                            .get(&(format!("__doc_change__:{dc_idx}"), 0))
                            .or_else(|| edit_annotation_ids.get(&(uri.clone(), usize::MAX)))
                            .cloned();
                        let ann = ann_id.as_ref().and_then(|id| annotations.get(id)).cloned();
                        let default_enabled = !ann.as_ref().is_some_and(|a| a.needs_confirmation);
                        by_uri.entry(uri.clone()).or_default().push(EditItemPreview {
                            id: next_id,
                            uri: uri.clone(),
                            kind: EditItemKind::CreateFile { uri: uri.clone() },
                            enabled: default_enabled,
                            annotation_id: ann_id,
                            annotation: ann,
                            summary: "Create file".to_string(),
                        });
                        doc_change_orders.insert(next_id, dc_idx);
                        next_id += 1;
                    }
                    DocumentChange::RenameFile { old_uri, new_uri } => {
                        let ann_id = edit_annotation_ids
                            .get(&(format!("__doc_change__:{dc_idx}"), 0))
                            .or_else(|| edit_annotation_ids.get(&(old_uri.clone(), usize::MAX)))
                            .cloned();
                        let ann = ann_id.as_ref().and_then(|id| annotations.get(id)).cloned();
                        let default_enabled = !ann.as_ref().is_some_and(|a| a.needs_confirmation);
                        by_uri
                            .entry(old_uri.clone())
                            .or_default()
                            .push(EditItemPreview {
                                id: next_id,
                                uri: old_uri.clone(),
                                kind: EditItemKind::RenameFile {
                                    old_uri: old_uri.clone(),
                                    new_uri: new_uri.clone(),
                                },
                                enabled: default_enabled,
                                annotation_id: ann_id,
                                annotation: ann,
                                summary: format!("Rename -> {}", Self::display_name_for_uri(new_uri)),
                            });
                        doc_change_orders.insert(next_id, dc_idx);
                        next_id += 1;
                    }
                    DocumentChange::DeleteFile { uri } => {
                        let ann_id = edit_annotation_ids
                            .get(&(format!("__doc_change__:{dc_idx}"), 0))
                            .or_else(|| edit_annotation_ids.get(&(uri.clone(), usize::MAX)))
                            .cloned();
                        let ann = ann_id.as_ref().and_then(|id| annotations.get(id)).cloned();
                        let default_enabled = !ann.as_ref().is_some_and(|a| a.needs_confirmation);
                        by_uri.entry(uri.clone()).or_default().push(EditItemPreview {
                            id: next_id,
                            uri: uri.clone(),
                            kind: EditItemKind::DeleteFile { uri: uri.clone() },
                            enabled: default_enabled,
                            annotation_id: ann_id,
                            annotation: ann,
                            summary: "Delete file".to_string(),
                        });
                        doc_change_orders.insert(next_id, dc_idx);
                        next_id += 1;
                    }
                }
            }
        }

        let mut files: Vec<FileEditPreview> = by_uri
            .into_iter()
            .map(|(uri, edits)| {
                let display_path = Self::display_name_for_uri(&uri);
                let summary = edits
                    .first()
                    .map(|e| e.summary.clone())
                    .unwrap_or_default();
                let edit_count = edits.len();
                let mut file = FileEditPreview {
                    uri,
                    display_path,
                    summary,
                    edit_count,
                    enabled: true,
                    edits,
                    expanded: true,
                };
                file.sync_enabled_from_children();
                file
            })
            .collect();
        files.sort_by(|a, b| a.display_path.cmp(&b.display_path));

        self.title = title.into();
        self.edit = Some(edit);
        self.files = files;
        self.change_annotations = annotations.into_iter().collect();
        self.doc_change_orders = doc_change_orders;
        self.selected_index = 0;
        self.scroll_top = 0.0;
        self.diff_scroll_top = 0.0;
        self.last_action = None;
        self.is_visible = !self.files.is_empty();
    }

    /// Open refactor preview directly from raw LSP 3.17 `WorkspaceEdit` JSON including
    /// `changeAnnotations`, `AnnotatedTextEdit.annotationId`, and resource-op `annotationId`.
    pub fn open_from_lsp_json(
        &mut self,
        title: impl Into<String>,
        raw_edit: &serde_json::Value,
    ) -> Result<(), serde_json::Error> {
        let ws_edit: WorkspaceEdit = serde_json::from_value(raw_edit.clone())?;
        let mut annotations: HashMap<String, ChangeAnnotation> = HashMap::new();
        if let Some(map) = raw_edit.get("changeAnnotations").and_then(|v| v.as_object()) {
            for (id, val) in map {
                if let Ok(ann) = serde_json::from_value::<ChangeAnnotation>(val.clone()) {
                    annotations.insert(id.clone(), ann);
                }
            }
        }

        let mut edit_annotation_ids: HashMap<(String, usize), String> = HashMap::new();
        // Count per-URI text edits from `changes` first so `documentChanges` indices align with `all_text_edits()`.
        let mut uri_offsets: HashMap<String, usize> = HashMap::new();
        if let Some(changes_obj) = raw_edit.get("changes").and_then(|v| v.as_object()) {
            for (uri, val) in changes_obj {
                if let Some(arr) = val.as_array() {
                    for (idx, item) in arr.iter().enumerate() {
                        if let Some(ann_id) = item.get("annotationId").and_then(|v| v.as_str()) {
                            edit_annotation_ids.insert((uri.clone(), idx), ann_id.to_string());
                        }
                    }
                    uri_offsets.insert(uri.clone(), arr.len());
                }
            }
        }
        if let Some(dc_arr) = raw_edit.get("documentChanges").and_then(|v| v.as_array()) {
            for (dc_idx, dc) in dc_arr.iter().enumerate() {
                if let Some(kind) = dc.get("kind").and_then(|v| v.as_str()) {
                    if matches!(kind, "create" | "rename" | "delete") {
                        if let Some(ann_id) = dc.get("annotationId").and_then(|v| v.as_str()) {
                            edit_annotation_ids
                                .insert((format!("__doc_change__:{dc_idx}"), 0), ann_id.to_string());
                        }
                    }
                    continue;
                }
                if let Some(uri) = dc
                    .get("textDocument")
                    .and_then(|td| td.get("uri"))
                    .and_then(|u| u.as_str())
                {
                    let base = *uri_offsets.get(uri).unwrap_or(&0);
                    if let Some(edits) = dc.get("edits").and_then(|v| v.as_array()) {
                        for (idx, item) in edits.iter().enumerate() {
                            if let Some(ann_id) = item.get("annotationId").and_then(|v| v.as_str())
                            {
                                edit_annotation_ids
                                    .insert((uri.to_string(), base + idx), ann_id.to_string());
                            }
                        }
                        uri_offsets.insert(uri.to_string(), base + edits.len());
                    }
                }
            }
        }

        self.open_with_annotations(title, ws_edit, annotations, edit_annotation_ids);
        Ok(())
    }

    pub fn close(&mut self) {
        self.is_visible = false;
        self.edit = None;
        self.files.clear();
        self.change_annotations.clear();
        self.doc_change_orders.clear();
        self.selected_index = 0;
        self.scroll_top = 0.0;
        self.diff_scroll_top = 0.0;
        *self.last_bounds.lock() = None;
    }

    /// Flattened visible tree rows (file headers + expanded child edits).
    pub fn visible_tree_rows(&self) -> Vec<PreviewRowRef> {
        let mut rows = Vec::new();
        for (fi, file) in self.files.iter().enumerate() {
            rows.push(PreviewRowRef::File(fi));
            if file.expanded {
                for ei in 0..file.edits.len() {
                    rows.push(PreviewRowRef::Edit(fi, ei));
                }
            }
        }
        rows
    }

    /// Toggle all edits under `file_idx` (tri-state -> all unchecked if fully checked, else all checked).
    pub fn toggle_file(&mut self, file_idx: usize) {
        let Some(file) = self.files.get_mut(file_idx) else {
            return;
        };
        if file.edits.is_empty() {
            file.enabled = !file.enabled;
            return;
        }
        let next_checked = file.check_state() != CheckboxState::Checked;
        for edit in &mut file.edits {
            edit.enabled = next_checked;
        }
        file.sync_enabled_from_children();
    }

    /// Toggle a single edit under `file_idx`, updating the parent file's tri-state checkbox.
    pub fn toggle_edit(&mut self, file_idx: usize, edit_idx: usize) {
        let Some(file) = self.files.get_mut(file_idx) else {
            return;
        };
        if let Some(edit) = file.edits.get_mut(edit_idx) {
            edit.enabled = !edit.enabled;
        }
        file.sync_enabled_from_children();
    }

    pub fn toggle_file_expanded(&mut self, file_idx: usize) {
        if let Some(file) = self.files.get_mut(file_idx) {
            file.expanded = !file.expanded;
        }
        let total = self.visible_tree_rows().len();
        if self.selected_index >= total {
            self.selected_index = total.saturating_sub(1);
        }
    }

    /// Toggle all edits belonging to a specific LSP `changeAnnotation` group.
    pub fn toggle_annotation_group(&mut self, annotation_id: &str) {
        let mut all_enabled = true;
        let mut any_found = false;
        for file in &self.files {
            for edit in &file.edits {
                if edit.annotation_id.as_deref() == Some(annotation_id) {
                    any_found = true;
                    if !edit.enabled {
                        all_enabled = false;
                    }
                }
            }
        }
        if !any_found {
            return;
        }
        let target = !all_enabled;
        for file in &mut self.files {
            for edit in &mut file.edits {
                if edit.annotation_id.as_deref() == Some(annotation_id) {
                    edit.enabled = target;
                }
            }
            file.sync_enabled_from_children();
        }
    }

    /// Returns annotations with `needs_confirmation == true` that still have unchecked edits.
    pub fn unconfirmed_annotations(&self) -> Vec<(&str, &ChangeAnnotation)> {
        let mut pending = HashSet::new();
        for file in &self.files {
            for edit in &file.edits {
                if !edit.enabled {
                    if let (Some(id), Some(ann)) = (&edit.annotation_id, &edit.annotation) {
                        if ann.needs_confirmation {
                            pending.insert(id.as_str());
                        }
                    }
                }
            }
        }
        self.change_annotations
            .iter()
            .filter(|(id, ann)| ann.needs_confirmation && pending.contains(id.as_str()))
            .map(|(id, ann)| (id.as_str(), ann))
            .collect()
    }

    pub fn has_unconfirmed_edits(&self) -> bool {
        !self.unconfirmed_annotations().is_empty()
    }

    /// Confirm (check) all edits requiring confirmation.
    pub fn confirm_all(&mut self) {
        for file in &mut self.files {
            for edit in &mut file.edits {
                if edit
                    .annotation
                    .as_ref()
                    .is_some_and(|a| a.needs_confirmation)
                {
                    edit.enabled = true;
                }
            }
            file.sync_enabled_from_children();
        }
    }

    /// Returns a [`WorkspaceEdit`] containing ONLY currently checked individual edits & resource ops.
    ///
    /// Preserves original `documentChanges` ordering when present; otherwise emits `CreateFile`
    /// before `TextDocumentEdit`, and `RenameFile`/`DeleteFile` after `TextDocumentEdit` so edits
    /// on a file always apply before it is renamed or deleted.
    pub fn apply_checked_edits(&self) -> Option<WorkspaceEdit> {
        let mut changes: HashMap<String, Vec<LspTextEdit>> = HashMap::new();
        let mut doc_changes: Vec<DocumentChange> = Vec::new();
        let has_resource_ops = self.files.iter().any(|f| {
            f.edits
                .iter()
                .any(|e| e.enabled && !matches!(e.kind, EditItemKind::TextEdit(_)))
        });

        if has_resource_ops {
            // 1. Collect unordered items (e.g. from `changes` map or synthetic edits) in safe order:
            //    CreateFile -> TextDocumentEdit -> RenameFile/DeleteFile.
            let mut unordered_creates: Vec<DocumentChange> = Vec::new();
            let mut unordered_edits: Vec<DocumentChange> = Vec::new();
            let mut unordered_post: Vec<DocumentChange> = Vec::new();
            // 2. Collect items with recorded original `documentChanges` index to preserve exact LSP order.
            let mut ordered_items: BTreeMap<usize, Vec<(&str, &EditItemKind)>> = BTreeMap::new();

            for file in &self.files {
                let mut file_unordered_text_edits = Vec::new();
                for item in &file.edits {
                    if !item.enabled {
                        continue;
                    }
                    if let Some(&dc_idx) = self.doc_change_orders.get(&item.id) {
                        ordered_items
                            .entry(dc_idx)
                            .or_default()
                            .push((file.uri.as_str(), &item.kind));
                    } else {
                        match &item.kind {
                            EditItemKind::TextEdit(te) => {
                                file_unordered_text_edits.push(te.clone());
                            }
                            EditItemKind::CreateFile { uri } => {
                                unordered_creates.push(DocumentChange::CreateFile {
                                    uri: uri.clone(),
                                });
                            }
                            EditItemKind::RenameFile { old_uri, new_uri } => {
                                unordered_post.push(DocumentChange::RenameFile {
                                    old_uri: old_uri.clone(),
                                    new_uri: new_uri.clone(),
                                });
                            }
                            EditItemKind::DeleteFile { uri } => {
                                unordered_post.push(DocumentChange::DeleteFile {
                                    uri: uri.clone(),
                                });
                            }
                        }
                    }
                }
                if !file_unordered_text_edits.is_empty() {
                    unordered_edits.push(DocumentChange::Edit(TextDocumentEdit {
                        text_document: OptionalVersionedTextDocumentIdentifier {
                            uri: file.uri.clone(),
                            version: None,
                        },
                        edits: file_unordered_text_edits,
                    }));
                }
            }

            doc_changes.extend(unordered_creates);
            doc_changes.extend(unordered_edits);

            for (_dc_idx, group) in ordered_items {
                let mut text_edits: Vec<LspTextEdit> = Vec::new();
                let mut text_uri: Option<String> = None;
                let mut post_ops: Vec<DocumentChange> = Vec::new();
                for (uri, kind) in group {
                    match kind {
                        EditItemKind::TextEdit(te) => {
                            if text_uri.is_none() {
                                text_uri = Some(uri.to_string());
                            }
                            text_edits.push(te.clone());
                        }
                        EditItemKind::CreateFile { uri } => {
                            doc_changes.push(DocumentChange::CreateFile { uri: uri.clone() });
                        }
                        EditItemKind::RenameFile { old_uri, new_uri } => {
                            post_ops.push(DocumentChange::RenameFile {
                                old_uri: old_uri.clone(),
                                new_uri: new_uri.clone(),
                            });
                        }
                        EditItemKind::DeleteFile { uri } => {
                            post_ops.push(DocumentChange::DeleteFile { uri: uri.clone() });
                        }
                    }
                }
                if !text_edits.is_empty() {
                    if let Some(uri) = text_uri {
                        doc_changes.push(DocumentChange::Edit(TextDocumentEdit {
                            text_document: OptionalVersionedTextDocumentIdentifier {
                                uri,
                                version: None,
                            },
                            edits: text_edits,
                        }));
                    }
                }
                doc_changes.extend(post_ops);
            }

            doc_changes.extend(unordered_post);
        } else {
            for file in &self.files {
                let mut file_text_edits = Vec::new();
                for item in &file.edits {
                    if !item.enabled {
                        continue;
                    }
                    if let EditItemKind::TextEdit(te) = &item.kind {
                        file_text_edits.push(te.clone());
                    }
                }
                if !file_text_edits.is_empty() {
                    changes.insert(file.uri.clone(), file_text_edits);
                }
            }
        }

        if changes.is_empty() && doc_changes.is_empty() {
            return None;
        }
        Some(WorkspaceEdit {
            changes: (!changes.is_empty()).then_some(changes),
            document_changes: (!doc_changes.is_empty()).then_some(doc_changes),
        })
    }

    /// Backwards-compatible alias delegating to [`Self::apply_checked_edits`].
    pub fn filtered_workspace_edit(&self) -> Option<WorkspaceEdit> {
        self.apply_checked_edits()
    }

    /// Returns the currently selected edit item (or the first edit of the selected file).
    pub fn selected_edit_item(&self) -> Option<&EditItemPreview> {
        let rows = self.visible_tree_rows();
        let row_ref = rows.get(self.selected_index).copied()?;
        match row_ref {
            PreviewRowRef::File(fi) => self.files.get(fi).and_then(|f| f.edits.first()),
            PreviewRowRef::Edit(fi, ei) => self.files.get(fi).and_then(|f| f.edits.get(ei)),
        }
    }

    fn original_text_for_uri(&self, uri: &str) -> Option<String> {
        if let Some(cached) = self.original_documents.get(uri) {
            return Some(cached.clone());
        }
        let path = rustcode_platform::file_uri_to_path(uri);
        std::fs::read_to_string(path).ok()
    }

    /// Computes word-level inline diff preview lines for the currently selected edit using
    /// `rustcode_editor::diff::compute_word_diff` and `compute_line_diff`.
    pub fn selected_edit_diff_preview(&self) -> Vec<InlineWordDiffPreview> {
        let Some(item) = self.selected_edit_item() else {
            return Vec::new();
        };
        match &item.kind {
            EditItemKind::CreateFile { uri } => vec![InlineWordDiffPreview {
                line_number: 1,
                original_line: String::new(),
                modified_line: format!("+ Create file {}", Self::display_name_for_uri(uri)),
                word_spans: Vec::new(),
            }],
            EditItemKind::DeleteFile { uri } => vec![InlineWordDiffPreview {
                line_number: 1,
                original_line: format!("- Delete file {}", Self::display_name_for_uri(uri)),
                modified_line: String::new(),
                word_spans: Vec::new(),
            }],
            EditItemKind::RenameFile { old_uri, new_uri } => {
                let orig = Self::display_name_for_uri(old_uri);
                let modif = Self::display_name_for_uri(new_uri);
                let spans = compute_word_diff(&orig, &modif);
                vec![InlineWordDiffPreview {
                    line_number: 1,
                    original_line: orig,
                    modified_line: modif,
                    word_spans: spans,
                }]
            }
            EditItemKind::TextEdit(te) => {
                let Some(doc_text) = self.original_text_for_uri(&item.uri) else {
                    let orig_placeholder = format!(
                        "<L{}:{}-L{}:{}>",
                        te.range.start.line + 1,
                        te.range.start.character + 1,
                        te.range.end.line + 1,
                        te.range.end.character + 1
                    );
                    let spans = compute_word_diff(&orig_placeholder, &te.new_text);
                    return vec![InlineWordDiffPreview {
                        line_number: te.range.start.line as usize + 1,
                        original_line: orig_placeholder,
                        modified_line: te.new_text.clone(),
                        word_spans: spans,
                    }];
                };

                let (orig_slice, mod_slice, start_line) =
                    apply_single_lsp_edit_to_excerpt(&doc_text, te.range, &te.new_text);
                let orig_lines = split_diff_lines(&orig_slice);
                let mod_lines = split_diff_lines(&mod_slice);
                let hunks = compute_line_diff(&orig_slice, &mod_slice);

                let mut preview = Vec::new();
                if hunks.is_empty() {
                    let o = orig_lines.first().copied().unwrap_or("").to_string();
                    let m = mod_lines.first().copied().unwrap_or("").to_string();
                    let spans = compute_word_diff(&o, &m);
                    preview.push(InlineWordDiffPreview {
                        line_number: start_line + 1,
                        original_line: o,
                        modified_line: m,
                        word_spans: spans,
                    });
                } else {
                    for hunk in hunks {
                        let o_slice = &orig_lines[hunk.orig_start..hunk.orig_end];
                        let m_slice = &mod_lines[hunk.mod_start..hunk.mod_end];
                        let count = o_slice.len().max(m_slice.len());
                        for idx in 0..count {
                            let o = o_slice.get(idx).copied().unwrap_or("").to_string();
                            let m = m_slice.get(idx).copied().unwrap_or("").to_string();
                            let spans = compute_word_diff(&o, &m);
                            preview.push(InlineWordDiffPreview {
                                line_number: start_line + hunk.orig_start + idx + 1,
                                original_line: o,
                                modified_line: m,
                                word_spans: spans,
                            });
                        }
                    }
                }
                preview
            }
        }
    }

    pub fn compute_bounds(&self, workbench_bounds: Rect) -> Option<Rect> {
        if !self.is_visible || !workbench_bounds.is_finite_positive() {
            return None;
        }
        let w = (workbench_bounds.width() * 0.68).clamp(380.0, 780.0);
        let max_h = (workbench_bounds.height() - 48.0).max(240.0);
        let row_count = self.visible_tree_rows().len().max(1);
        let h = (Self::HEADER_HEIGHT
            + Self::FOOTER_HEIGHT
            + Self::DIFF_PANE_HEIGHT
            + (row_count as f32) * Self::ROW_HEIGHT
            + 20.0)
            .clamp(240.0, max_h);
        let x = workbench_bounds.min_x() + (workbench_bounds.width() - w) * 0.5;
        let y = workbench_bounds.min_y() + (workbench_bounds.height() - h) * 0.5;
        let r = Rect::from_xywh(x, y, w, h);
        r.is_finite_positive().then_some(r)
    }

    fn ensure_selected_visible(&mut self, list_h: f32) {
        if !list_h.is_finite() || list_h <= 0.0 {
            return;
        }
        let total_rows = self.visible_tree_rows().len();
        let total_h = total_rows as f32 * Self::ROW_HEIGHT;
        let max_scroll = (total_h - list_h).max(0.0);
        let safe_scroll = if self.scroll_top.is_finite() {
            self.scroll_top.clamp(0.0, max_scroll)
        } else {
            0.0
        };
        let row_top = self.selected_index as f32 * Self::ROW_HEIGHT;
        let row_bottom = row_top + Self::ROW_HEIGHT;
        let next = if row_top < safe_scroll {
            row_top
        } else if row_bottom > safe_scroll + list_h {
            row_bottom - list_h
        } else {
            safe_scroll
        };
        self.scroll_top = next.clamp(0.0, max_scroll);
    }
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (idx, ch) in s.chars().enumerate() {
        if idx >= max_chars {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

/// Converts a UTF-16 code-unit index within `s` into a valid UTF-8 byte boundary.
fn utf16_to_byte_offset(s: &str, utf16_col: usize) -> usize {
    let mut u16_pos = 0usize;
    for (byte_idx, ch) in s.char_indices() {
        if u16_pos >= utf16_col {
            return byte_idx;
        }
        u16_pos += ch.len_utf16();
    }
    s.len()
}

fn apply_single_lsp_edit_to_excerpt(
    doc: &str,
    range: LspRange,
    new_text: &str,
) -> (String, String, usize) {
    let lines = split_diff_lines(doc);
    let start_line = (range.start.line as usize).min(lines.len().saturating_sub(1));
    let end_line = (range.end.line as usize)
        .max(start_line)
        .min(lines.len().saturating_sub(1));

    if lines.is_empty() {
        return (String::new(), new_text.to_string(), 0);
    }

    let orig_excerpt = lines[start_line..=end_line].join("\n");
    let first_line = lines[start_line];
    let last_line = lines[end_line];
    let prefix_end = utf16_to_byte_offset(first_line, range.start.character as usize);
    let suffix_start = utf16_to_byte_offset(last_line, range.end.character as usize);
    let mod_excerpt = format!(
        "{}{}{}",
        &first_line[..prefix_end],
        new_text,
        &last_line[suffix_start..]
    );
    (orig_excerpt, mod_excerpt, start_line)
}

#[allow(clippy::too_many_arguments)]
fn push_highlighted_diff_line(
    scene: &mut Scene,
    prefix: &str,
    line: &str,
    spans: &[(usize, usize)], // (utf16_start, utf16_end)
    origin: Point,
    clip: Rect,
    font: &FontMetrics,
    font_size: f32,
    text_color: Rgba,
    highlight_bg: Rgba,
) {
    let prefix_w = font.text_width_sized(prefix, font_size);
    scene.push_finite_text(
        GlyphRun::new(
            prefix.to_string(),
            origin,
            clip,
            text_color,
            font_size,
        )
        .with_font_metrics(font),
    );
    let base_x = origin.x + prefix_w;
    for &(u16_s, u16_e) in spans {
        if u16_e <= u16_s {
            continue;
        }
        let bs = utf16_to_byte_offset(line, u16_s);
        let be = utf16_to_byte_offset(line, u16_e);
        if be <= bs {
            continue;
        }
        let x0 = base_x + font.text_width_sized(&line[..bs], font_size);
        let x1 = base_x + font.text_width_sized(&line[..be], font_size);
        let hl = Rect::from_xywh(x0, origin.y, (x1 - x0).max(2.0), font.line_height.min(18.0))
            .clamp_to_bounds(clip);
        if hl.is_finite_positive() {
            scene.push_finite_quad(
                Quad::new(hl)
                    .with_background(highlight_bg)
                    .with_corner_radius(2.0),
            );
        }
    }
    scene.push_finite_text(
        GlyphRun::new(
            line.to_string(),
            Point::new(base_x, origin.y),
            clip,
            text_color,
            font_size,
        )
        .with_font_metrics(font),
    );
}

impl View for RefactorPreviewOverlay {
    fn render(
        &self,
        bounds: Rect,
        theme: &WorkbenchThemeStyles,
        font: &FontMetrics,
        scene: &mut Scene,
    ) {
        let Some(rect) = self.compute_bounds(bounds) else {
            return;
        };
        if !font.is_finite() {
            return;
        }
        *self.last_bounds.lock() = Some(rect);

        scene.push_finite_shadow(Shadow {
            bounds: rect,
            offset: Point::new(0.0, 6.0),
            blur: 14.0,
            spread: 0.0,
            color: Rgba::new(0.0, 0.0, 0.0, 0.45),
        });
        scene.push_finite_quad(
            Quad::new(rect)
                .with_background(theme.command_palette_bg)
                .with_border_edges(theme.activity_bar_active_border, Edges::all(1.5))
                .with_corner_radius(4.0),
        );

        let header = Rect::from_xywh(rect.min_x(), rect.min_y(), rect.width(), Self::HEADER_HEIGHT);
        scene.push_finite_quad(
            Quad::new(header)
                .with_background(theme.panel_bg)
                .with_border_edges(theme.panel_border, Edges::new(0.0, 0.0, 1.0, 0.0)),
        );
        let enabled_total: usize = self.files.iter().map(FileEditPreview::enabled_edit_count).sum();
        let all_total: usize = self.files.iter().map(|f| f.edits.len()).sum();
        let header_title = format!("{}  ({}/{} edits selected)", self.title, enabled_total, all_total);
        scene.push_finite_text(
            GlyphRun::new(
                header_title,
                Point::new(header.min_x() + 12.0, header.min_y() + 8.0),
                header,
                theme.editor_foreground,
                font.font_size * 0.92,
            )
            .with_font_metrics(font),
        );

        // Optional confirmation warning bar when any `needsConfirmation` annotation is unconfirmed
        let unconfirmed = self.unconfirmed_annotations();
        let warn_h = if unconfirmed.is_empty() { 0.0 } else { 24.0 };
        let mut confirm_all_rect = None;
        if !unconfirmed.is_empty() {
            let warn_rect = Rect::from_xywh(
                rect.min_x() + 4.0,
                rect.min_y() + Self::HEADER_HEIGHT + 2.0,
                rect.width() - 8.0,
                warn_h,
            );
            scene.push_finite_quad(
                Quad::new(warn_rect)
                    .with_background(Rgba::new(0.45, 0.30, 0.08, 0.45))
                    .with_corner_radius(2.0),
            );
            let labels: Vec<&str> = unconfirmed.iter().map(|(_, a)| a.label.as_str()).collect();
            let warn_text = format!("⚠ Needs confirmation: {}", labels.join(", "));
            scene.push_finite_text(
                GlyphRun::new(
                    warn_text,
                    Point::new(warn_rect.min_x() + 8.0, warn_rect.min_y() + 4.0),
                    Rect::from_xywh(
                        warn_rect.min_x() + 8.0,
                        warn_rect.min_y() + 2.0,
                        (warn_rect.width() - 110.0).max(40.0),
                        warn_h,
                    ),
                    theme.editor_warning_foreground,
                    font.font_size * 0.82,
                )
                .with_font_metrics(font),
            );
            let btn = Rect::from_xywh(warn_rect.max_x() - 96.0, warn_rect.min_y() + 3.0, 90.0, 18.0);
            scene.push_finite_quad(
                Quad::new(btn)
                    .with_background(theme.activity_bar_active_border)
                    .with_corner_radius(2.0),
            );
            scene.push_finite_text(
                GlyphRun::new(
                    "Confirm All".to_string(),
                    Point::new(btn.min_x() + 10.0, btn.min_y() + 2.0),
                    btn,
                    theme.editor_foreground,
                    font.font_size * 0.78,
                )
                .with_font_metrics(font),
            );
            confirm_all_rect = Some(btn);
        }

        let rows_top = rect.min_y() + Self::HEADER_HEIGHT + warn_h + 4.0;
        let diff_top = (rect.max_y() - Self::FOOTER_HEIGHT - Self::DIFF_PANE_HEIGHT).max(rows_top + Self::ROW_HEIGHT);
        let list_h = (diff_top - rows_top).max(0.0);
        let list_rect = Rect::from_xywh(rect.min_x() + 4.0, rows_top, rect.width() - 8.0, list_h);

        let tree_rows = self.visible_tree_rows();
        let total_content_h = tree_rows.len() as f32 * Self::ROW_HEIGHT;
        let max_scroll = (total_content_h - list_h).max(0.0);
        let safe_scroll = if self.scroll_top.is_finite() {
            self.scroll_top.clamp(0.0, max_scroll)
        } else {
            0.0
        };

        let mut visible_rows = Vec::new();
        if list_rect.is_finite_positive() {
            scene.push_clip(list_rect);
            for (flat_idx, row_ref) in tree_rows.iter().enumerate() {
                let ry = rows_top + flat_idx as f32 * Self::ROW_HEIGHT - safe_scroll;
                if ry + Self::ROW_HEIGHT < rows_top || ry > diff_top {
                    continue;
                }
                let row_rect = Rect::from_xywh(list_rect.min_x(), ry, list_rect.width(), Self::ROW_HEIGHT);
                if flat_idx == self.selected_index {
                    scene.push_finite_quad(Quad::new(row_rect).with_background(theme.editor_selection));
                }

                match *row_ref {
                    PreviewRowRef::File(fi) => {
                        let file = &self.files[fi];
                        let chevron = if file.expanded { "▾" } else { "▸" };
                        let check = file.check_state().symbol();
                        let chevron_rect = Rect::from_xywh(row_rect.min_x() + 4.0, ry, 18.0, Self::ROW_HEIGHT);
                        let check_rect = Rect::from_xywh(row_rect.min_x() + 22.0, ry, 28.0, Self::ROW_HEIGHT);
                        visible_rows.push((row_rect, *row_ref, check_rect, Some(chevron_rect)));

                        let text = format!(
                            "{} {} {} ({}/{} edits)",
                            chevron,
                            check,
                            file.display_path,
                            file.enabled_edit_count(),
                            file.edit_count
                        );
                        scene.push_finite_text(
                            GlyphRun::new(
                                text,
                                Point::new(row_rect.min_x() + 6.0, ry + 4.0),
                                row_rect,
                                theme.editor_foreground,
                                font.font_size * 0.9,
                            )
                            .with_style(true, false, false)
                            .with_font_metrics(font),
                        );
                    }
                    PreviewRowRef::Edit(fi, ei) => {
                        let item = &self.files[fi].edits[ei];
                        let check = if item.enabled { "[x]" } else { "[ ]" };
                        let check_rect = Rect::from_xywh(row_rect.min_x() + 28.0, ry, 28.0, Self::ROW_HEIGHT);
                        visible_rows.push((row_rect, *row_ref, check_rect, None));

                        let ann_badge = match &item.annotation {
                            Some(ann) if ann.needs_confirmation => {
                                format!("  [⚠ {}]", ann.label)
                            }
                            Some(ann) => format!("  [{}]", ann.label),
                            None => String::new(),
                        };
                        let text = format!("{} {}{}", check, item.summary, ann_badge);
                        let fg = if item.enabled {
                            theme.editor_foreground
                        } else {
                            theme.editor_line_number
                        };
                        scene.push_finite_text(
                            GlyphRun::new(
                                text,
                                Point::new(row_rect.min_x() + 28.0, ry + 4.0),
                                row_rect,
                                fg,
                                font.font_size * 0.85,
                            )
                            .with_font_metrics(font),
                        );
                    }
                }
            }
            scene.pop_clip();
            theme.push_scrollbar(scene, list_rect, total_content_h, safe_scroll);
        }

        // Inline word-level diff preview pane
        let diff_rect = Rect::from_xywh(
            rect.min_x() + 4.0,
            diff_top,
            rect.width() - 8.0,
            (rect.max_y() - Self::FOOTER_HEIGHT - diff_top).max(0.0),
        );
        if diff_rect.is_finite_positive() {
            scene.push_finite_quad(
                Quad::new(diff_rect)
                    .with_background(theme.editor_background)
                    .with_border_edges(theme.panel_border, Edges::new(1.0, 0.0, 1.0, 0.0)),
            );
            scene.push_clip(diff_rect);

            let diff_header = if let Some(item) = self.selected_edit_item() {
                if let Some(ann) = &item.annotation {
                    if let Some(desc) = &ann.description {
                        format!("Diff Preview — {} ({})", ann.label, desc)
                    } else {
                        format!("Diff Preview — {}", ann.label)
                    }
                } else {
                    format!("Diff Preview — {}", Self::display_name_for_uri(&item.uri))
                }
            } else {
                "Diff Preview".to_string()
            };
            scene.push_finite_text(
                GlyphRun::new(
                    diff_header,
                    Point::new(diff_rect.min_x() + 8.0, diff_rect.min_y() + 3.0),
                    diff_rect,
                    theme.sidebar_header_fg,
                    font.font_size * 0.8,
                )
                .with_font_metrics(font),
            );

            let diff_lines = self.selected_edit_diff_preview();
            let line_h = font.line_height.max(16.0);
            let mut dy = diff_rect.min_y() + 22.0 - self.diff_scroll_top.max(0.0);
            let diff_font_size = font.font_size * 0.85;

            for pair in &diff_lines {
                if dy > diff_rect.max_y() {
                    break;
                }
                let del_spans: Vec<(usize, usize)> = pair
                    .word_spans
                    .iter()
                    .filter(|s| s.orig_end > s.orig_start)
                    .map(|s| (s.orig_start, s.orig_end))
                    .collect();
                let ins_spans: Vec<(usize, usize)> = pair
                    .word_spans
                    .iter()
                    .filter(|s| s.mod_end > s.mod_start)
                    .map(|s| (s.mod_start, s.mod_end))
                    .collect();

                if !pair.original_line.is_empty() {
                    let row_r = Rect::from_xywh(diff_rect.min_x(), dy, diff_rect.width(), line_h);
                    scene.push_finite_quad(
                        Quad::new(row_r).with_background(Rgba::new(0.55, 0.14, 0.14, 0.22)),
                    );
                    push_highlighted_diff_line(
                        scene,
                        &format!("- {:>3} ", pair.line_number),
                        &pair.original_line,
                        &del_spans,
                        Point::new(diff_rect.min_x() + 6.0, dy + 1.0),
                        row_r,
                        font,
                        diff_font_size,
                        theme.editor_foreground,
                        Rgba::new(0.85, 0.22, 0.22, 0.45),
                    );
                    dy += line_h;
                }

                if !pair.modified_line.is_empty() && dy <= diff_rect.max_y() {
                    let row_r = Rect::from_xywh(diff_rect.min_x(), dy, diff_rect.width(), line_h);
                    scene.push_finite_quad(
                        Quad::new(row_r).with_background(Rgba::new(0.14, 0.48, 0.22, 0.22)),
                    );
                    push_highlighted_diff_line(
                        scene,
                        &format!("+ {:>3} ", pair.line_number),
                        &pair.modified_line,
                        &ins_spans,
                        Point::new(diff_rect.min_x() + 6.0, dy + 1.0),
                        row_r,
                        font,
                        diff_font_size,
                        theme.editor_foreground,
                        Rgba::new(0.20, 0.72, 0.34, 0.45),
                    );
                    dy += line_h;
                }
            }
            scene.pop_clip();
        }

        // Footer buttons: Apply & Cancel
        let footer_y = rect.max_y() - Self::FOOTER_HEIGHT + 6.0;
        let apply_rect = Rect::from_xywh(rect.max_x() - 188.0, footer_y, 86.0, 26.0);
        let cancel_rect = Rect::from_xywh(rect.max_x() - 94.0, footer_y, 82.0, 26.0);
        scene.push_finite_quad(
            Quad::new(apply_rect)
                .with_background(theme.activity_bar_active_border)
                .with_corner_radius(3.0),
        );
        scene.push_finite_text(
            GlyphRun::new(
                "Apply".to_string(),
                Point::new(apply_rect.min_x() + 24.0, apply_rect.min_y() + 5.0),
                apply_rect,
                theme.editor_foreground,
                font.font_size * 0.92,
            )
            .with_font_metrics(font),
        );
        scene.push_finite_quad(
            Quad::new(cancel_rect)
                .with_background(theme.panel_bg)
                .with_border_edges(theme.panel_border, Edges::all(1.0))
                .with_corner_radius(3.0),
        );
        scene.push_finite_text(
            GlyphRun::new(
                "Cancel".to_string(),
                Point::new(cancel_rect.min_x() + 18.0, cancel_rect.min_y() + 5.0),
                cancel_rect,
                theme.editor_foreground,
                font.font_size * 0.92,
            )
            .with_font_metrics(font),
        );

        let mut cache = self.layout.lock();
        cache.overlay_rect = Some(rect);
        cache.list_rect = Some(list_rect);
        cache.diff_rect = Some(diff_rect);
        cache.apply_rect = Some(apply_rect);
        cache.cancel_rect = Some(cancel_rect);
        cache.confirm_all_rect = confirm_all_rect;
        cache.visible_rows = visible_rows;
    }

    fn handle_event(&mut self, event: &InputEvent, bounds: Rect) -> EventResult {
        let Some(rect) = self.compute_bounds(bounds) else {
            return EventResult::Ignored;
        };
        let warn_h = if self.has_unconfirmed_edits() { 24.0 } else { 0.0 };
        let rows_top = rect.min_y() + Self::HEADER_HEIGHT + warn_h + 4.0;
        let diff_top = (rect.max_y() - Self::FOOTER_HEIGHT - Self::DIFF_PANE_HEIGHT)
            .max(rows_top + Self::ROW_HEIGHT);
        let list_h = (diff_top - rows_top).max(0.0);

        match event {
            InputEvent::ScrollWheel(scroll) => {
                if !scroll.position.x.is_finite()
                    || !scroll.position.y.is_finite()
                    || !scroll.delta_y.is_finite()
                    || !rect.contains(scroll.position)
                {
                    return EventResult::Ignored;
                }
                if scroll.position.y >= diff_top && scroll.position.y < rect.max_y() - Self::FOOTER_HEIGHT {
                    let next = (self.diff_scroll_top - scroll.delta_y).max(0.0);
                    if next.is_finite() {
                        self.diff_scroll_top = next;
                    }
                    return EventResult::Consumed;
                }
                let total_h = self.visible_tree_rows().len() as f32 * Self::ROW_HEIGHT;
                let max_scroll = (total_h - list_h).max(0.0);
                let safe = if self.scroll_top.is_finite() {
                    self.scroll_top.clamp(0.0, max_scroll)
                } else {
                    0.0
                };
                let next = safe - scroll.delta_y;
                if next.is_finite() {
                    self.scroll_top = next.clamp(0.0, max_scroll);
                }
                EventResult::Consumed
            }
            InputEvent::MouseDown(mouse) if mouse.button == MouseButton::Left => {
                if !mouse.position.x.is_finite() || !mouse.position.y.is_finite() {
                    return EventResult::Ignored;
                }
                if !rect.contains(mouse.position) {
                    self.last_action = Some(RefactorPreviewAction::Cancel);
                    self.close();
                    return EventResult::Consumed;
                }
                let footer_y = rect.max_y() - Self::FOOTER_HEIGHT + 6.0;
                let apply_rect = Rect::from_xywh(rect.max_x() - 188.0, footer_y, 86.0, 26.0);
                let cancel_rect = Rect::from_xywh(rect.max_x() - 94.0, footer_y, 82.0, 26.0);
                if apply_rect.contains(mouse.position) {
                    self.last_action = Some(RefactorPreviewAction::ApplySelected);
                    return EventResult::Consumed;
                }
                if cancel_rect.contains(mouse.position) {
                    self.last_action = Some(RefactorPreviewAction::Cancel);
                    self.close();
                    return EventResult::Consumed;
                }
                let confirm_btn = self.layout.lock().confirm_all_rect;
                if let Some(confirm_btn) = confirm_btn {
                    if confirm_btn.contains(mouse.position) {
                        self.confirm_all();
                        return EventResult::Consumed;
                    }
                }
                if mouse.position.y >= rows_top && mouse.position.y < diff_top {
                    let cached_hit = self
                        .layout
                        .lock()
                        .visible_rows
                        .iter()
                        .find(|(r, _, _, _)| r.contains(mouse.position))
                        .cloned();
                    if let Some((_, row_ref, check_rect, chevron_rect)) = cached_hit {
                        let tree_rows = self.visible_tree_rows();
                        if let Some(flat_idx) = tree_rows.iter().position(|r| *r == row_ref) {
                            self.selected_index = flat_idx;
                            self.diff_scroll_top = 0.0;
                        }
                        match row_ref {
                            PreviewRowRef::File(fi) => {
                                if chevron_rect.is_some_and(|c| c.contains(mouse.position)) {
                                    self.toggle_file_expanded(fi);
                                } else if check_rect.contains(mouse.position) {
                                    self.toggle_file(fi);
                                }
                            }
                            PreviewRowRef::Edit(fi, ei) => {
                                if check_rect.contains(mouse.position) {
                                    self.toggle_edit(fi, ei);
                                }
                            }
                        }
                    } else {
                        // Fallback when click arrives before render populates layout cache
                        let safe_scroll = if self.scroll_top.is_finite() {
                            self.scroll_top.max(0.0)
                        } else {
                            0.0
                        };
                        let idx = ((mouse.position.y - rows_top + safe_scroll) / Self::ROW_HEIGHT)
                            .floor()
                            .max(0.0) as usize;
                        let tree_rows = self.visible_tree_rows();
                        if let Some(row_ref) = tree_rows.get(idx).copied() {
                            self.selected_index = idx;
                            self.diff_scroll_top = 0.0;
                            match row_ref {
                                PreviewRowRef::File(fi) => self.toggle_file(fi),
                                PreviewRowRef::Edit(fi, ei) => self.toggle_edit(fi, ei),
                            }
                        }
                    }
                }
                EventResult::Consumed
            }
            InputEvent::KeyDown(key) => {
                let rows = self.visible_tree_rows();
                match key.key {
                    KeyCode::Escape => {
                        self.last_action = Some(RefactorPreviewAction::Cancel);
                        self.close();
                        EventResult::Consumed
                    }
                    KeyCode::Enter => {
                        self.last_action = Some(RefactorPreviewAction::ApplySelected);
                        EventResult::Consumed
                    }
                    KeyCode::Space => {
                        if let Some(row_ref) = rows.get(self.selected_index).copied() {
                            match row_ref {
                                PreviewRowRef::File(fi) => self.toggle_file(fi),
                                PreviewRowRef::Edit(fi, ei) => self.toggle_edit(fi, ei),
                            }
                        }
                        EventResult::Consumed
                    }
                    KeyCode::ArrowRight => {
                        if let Some(PreviewRowRef::File(fi)) = rows.get(self.selected_index).copied() {
                            if !self.files[fi].expanded {
                                self.toggle_file_expanded(fi);
                            }
                        }
                        EventResult::Consumed
                    }
                    KeyCode::ArrowLeft => {
                        if let Some(row_ref) = rows.get(self.selected_index).copied() {
                            match row_ref {
                                PreviewRowRef::File(fi) if self.files[fi].expanded => {
                                    self.toggle_file_expanded(fi);
                                }
                                PreviewRowRef::Edit(fi, _) => {
                                    if let Some(file_pos) =
                                        rows.iter().position(|r| *r == PreviewRowRef::File(fi))
                                    {
                                        self.selected_index = file_pos;
                                        self.ensure_selected_visible(list_h);
                                    }
                                }
                                _ => {}
                            }
                        }
                        EventResult::Consumed
                    }
                    KeyCode::ArrowDown => {
                        if !rows.is_empty() {
                            self.selected_index = (self.selected_index + 1) % rows.len();
                            self.diff_scroll_top = 0.0;
                            self.ensure_selected_visible(list_h);
                        }
                        EventResult::Consumed
                    }
                    KeyCode::ArrowUp => {
                        if !rows.is_empty() {
                            self.selected_index = if self.selected_index == 0 {
                                rows.len() - 1
                            } else {
                                self.selected_index - 1
                            };
                            self.diff_scroll_top = 0.0;
                            self.ensure_selected_visible(list_h);
                        }
                        EventResult::Consumed
                    }
                    _ => EventResult::Consumed,
                }
            }
            _ => EventResult::Ignored,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustcode_platform::render::ScrollEvent;
    use rustcode_protocols::lsp::LspPosition;

    #[test]
    fn test_refactor_preview_filtering_and_undo_stack() {
        let mut changes = HashMap::new();
        changes.insert(
            "file:///src/a.rs".to_string(),
            vec![LspTextEdit {
                range: LspRange::new(LspPosition::new(0, 0), LspPosition::new(0, 3)),
                new_text: "bar".to_string(),
            }],
        );
        changes.insert(
            "file:///src/b.rs".to_string(),
            vec![LspTextEdit {
                range: LspRange::new(LspPosition::new(2, 0), LspPosition::new(2, 3)),
                new_text: "bar".to_string(),
            }],
        );
        let ws = WorkspaceEdit::with_changes(changes);
        let mut preview = RefactorPreviewOverlay::new();
        preview.open("Rename Preview: foo -> bar", ws);
        assert!(preview.is_visible);
        assert_eq!(preview.files.len(), 2);

        // Uncheck first file (`a.rs`), keep second (`b.rs`)
        preview.toggle_file(0);
        let filtered = preview.filtered_workspace_edit().unwrap();
        let edited_uris = filtered.all_text_edits();
        assert_eq!(edited_uris.len(), 1);
        assert!(edited_uris.contains_key("file:///src/b.rs"));

        let mut undo = WorkspaceEditUndoStack::new();
        undo.push(WorkspaceEditUndoEntry {
            label: "Rename foo -> bar".to_string(),
            snapshots: vec![FileUndoSnapshot {
                uri: "file:///src/b.rs".to_string(),
                path: Some(PathBuf::from("/src/b.rs")),
                existed_before: true,
                previous_content: Some("foo".to_string()),
                was_open: true,
            }],
        });
        assert_eq!(undo.len(), 1);
        assert!(undo.pop().is_some());
        assert!(undo.is_empty());
    }

    #[test]
    fn test_refactor_preview_per_edit_tri_state_and_apply_checked_edits() {
        let mut changes = HashMap::new();
        changes.insert(
            "file:///src/lib.rs".to_string(),
            vec![
                LspTextEdit {
                    range: LspRange::new(LspPosition::new(0, 4), LspPosition::new(0, 7)),
                    new_text: "baz".to_string(),
                },
                LspTextEdit {
                    range: LspRange::new(LspPosition::new(5, 4), LspPosition::new(5, 7)),
                    new_text: "baz".to_string(),
                },
            ],
        );
        let mut preview = RefactorPreviewOverlay::new();
        preview.open("Rename foo -> baz", WorkspaceEdit::with_changes(changes));

        assert_eq!(preview.files[0].check_state(), CheckboxState::Checked);
        // Uncheck only the first edit -> parent file becomes Indeterminate
        preview.toggle_edit(0, 0);
        assert_eq!(preview.files[0].check_state(), CheckboxState::Indeterminate);
        assert!(preview.files[0].enabled);

        let checked = preview.apply_checked_edits().unwrap();
        let edits = &checked.all_text_edits()["file:///src/lib.rs"];
        assert_eq!(edits.len(), 1);
        assert_eq!(edits[0].range.start.line, 5);

        // Uncheck second edit -> parent becomes Unchecked and apply_checked_edits returns None
        preview.toggle_edit(0, 1);
        assert_eq!(preview.files[0].check_state(), CheckboxState::Unchecked);
        assert!(preview.apply_checked_edits().is_none());

        // Toggling parent re-checks all edits
        preview.toggle_file(0);
        assert_eq!(preview.files[0].check_state(), CheckboxState::Checked);
        assert_eq!(
            preview.apply_checked_edits().unwrap().all_text_edits()["file:///src/lib.rs"].len(),
            2
        );
    }

    #[test]
    fn test_refactor_preview_word_level_diff_and_utf8_safety() {
        let mut preview = RefactorPreviewOverlay::new();
        preview.set_original_document(
            "file:///src/greet.rs",
            "let greeting = \"こんにちは old_name!\";\n",
        );
        let mut changes = HashMap::new();
        changes.insert(
            "file:///src/greet.rs".to_string(),
            vec![LspTextEdit {
                range: LspRange::new(LspPosition::new(0, 22), LspPosition::new(0, 30)),
                new_text: "new_name".to_string(),
            }],
        );
        preview.open("Rename", WorkspaceEdit::with_changes(changes));

        let diff_lines = preview.selected_edit_diff_preview();
        assert_eq!(diff_lines.len(), 1);
        assert!(diff_lines[0].original_line.contains("old_name"));
        assert!(diff_lines[0].modified_line.contains("new_name"));
        assert!(!diff_lines[0].word_spans.is_empty());

        // Rendering with multi-byte UTF-8 and word highlights must not panic
        let bounds = Rect::from_xywh(0.0, 0.0, 1000.0, 700.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();
        let mut scene = Scene::new();
        preview.render(bounds, &theme, &font, &mut scene);
        assert!(scene.contains_text("Diff Preview"));
        assert!(scene.contains_text("new_name"));
    }

    #[test]
    fn test_refactor_preview_lsp_change_annotations_and_confirmation() {
        let raw_json = serde_json::json!({
            "documentChanges": [
                {
                    "textDocument": { "uri": "file:///src/api.rs", "version": 1 },
                    "edits": [
                        {
                            "range": {
                                "start": { "line": 0, "character": 0 },
                                "end": { "line": 0, "character": 3 }
                            },
                            "newText": "pub",
                            "annotationId": "safe"
                        },
                        {
                            "range": {
                                "start": { "line": 2, "character": 0 },
                                "end": { "line": 2, "character": 6 }
                            },
                            "newText": "unsafe",
                            "annotationId": "risky"
                        }
                    ]
                }
            ],
            "changeAnnotations": {
                "safe": {
                    "label": "Update visibility",
                    "needsConfirmation": false,
                    "description": "Routine visibility update"
                },
                "risky": {
                    "label": "Breaking API change",
                    "needsConfirmation": true,
                    "description": "Modifies public signature"
                }
            }
        });

        let mut preview = RefactorPreviewOverlay::new();
        preview.open_from_lsp_json("Refactor API", &raw_json).unwrap();
        assert_eq!(preview.files.len(), 1);
        assert_eq!(preview.files[0].edits.len(), 2);
        // Safe edit is checked by default; needsConfirmation edit is unchecked by default
        assert!(preview.files[0].edits[0].enabled);
        assert!(!preview.files[0].edits[1].enabled);
        assert_eq!(preview.files[0].check_state(), CheckboxState::Indeterminate);
        assert!(preview.has_unconfirmed_edits());

        let checked_before = preview.apply_checked_edits().unwrap();
        assert_eq!(
            checked_before.all_text_edits()["file:///src/api.rs"].len(),
            1
        );

        // Confirm all enables the risky edit and clears unconfirmed warning
        preview.confirm_all();
        assert!(!preview.has_unconfirmed_edits());
        assert_eq!(preview.files[0].check_state(), CheckboxState::Checked);
        assert_eq!(
            preview.apply_checked_edits().unwrap().all_text_edits()["file:///src/api.rs"].len(),
            2
        );
    }

    #[test]
    fn test_refactor_preview_vertical_scroll_and_nan_safety() {
        let mut changes = HashMap::new();
        for i in 0..30 {
            changes.insert(
                format!("file:///src/mod_{i:02}.rs"),
                vec![LspTextEdit {
                    range: LspRange::new(LspPosition::new(0, 0), LspPosition::new(0, 3)),
                    new_text: "new".to_string(),
                }],
            );
        }
        let mut preview = RefactorPreviewOverlay::new();
        preview.open("Bulk rename", WorkspaceEdit::with_changes(changes));
        let bounds = Rect::from_xywh(0.0, 0.0, 900.0, 420.0);
        let overlay = preview.compute_bounds(bounds).unwrap();
        let scroll_pt = Point::new(overlay.min_x() + 80.0, overlay.min_y() + 60.0);

        let res = preview.handle_event(
            &InputEvent::ScrollWheel(ScrollEvent::new(scroll_pt, 0.0, -72.0)),
            bounds,
        );
        assert_eq!(res, EventResult::Consumed);
        assert!(preview.scroll_top > 0.0);

        // NaN scroll must be ignored safely
        let res_nan = preview.handle_event(
            &InputEvent::ScrollWheel(ScrollEvent::new(scroll_pt, 0.0, f32::NAN)),
            bounds,
        );
        assert_eq!(res_nan, EventResult::Ignored);
        assert!(preview.scroll_top.is_finite());
    }

    #[test]
    fn test_regression_apply_checked_edits_preserves_edit_before_rename_and_delete() {
        let edit_a = LspTextEdit {
            range: LspRange::new(LspPosition::new(0, 0), LspPosition::new(0, 3)),
            new_text: "bar".to_string(),
        };

        // Case A: [TextDocumentEdit(a.rs), RenameFile(a.rs -> b.rs)] must emit Edit BEFORE RenameFile
        let ws_rename = WorkspaceEdit {
            changes: None,
            document_changes: Some(vec![
                DocumentChange::Edit(TextDocumentEdit {
                    text_document: OptionalVersionedTextDocumentIdentifier {
                        uri: "file:///src/a.rs".to_string(),
                        version: None,
                    },
                    edits: vec![edit_a.clone()],
                }),
                DocumentChange::RenameFile {
                    old_uri: "file:///src/a.rs".to_string(),
                    new_uri: "file:///src/b.rs".to_string(),
                },
            ]),
        };
        let mut preview = RefactorPreviewOverlay::new();
        preview.open("Rename module", ws_rename);
        let applied = preview.apply_checked_edits().unwrap();
        let dcs = applied.document_changes.unwrap();
        assert_eq!(dcs.len(), 2);
        assert!(matches!(dcs[0], DocumentChange::Edit(ref t) if t.text_document.uri == "file:///src/a.rs"));
        assert!(matches!(
            dcs[1],
            DocumentChange::RenameFile { ref old_uri, ref new_uri }
            if old_uri == "file:///src/a.rs" && new_uri == "file:///src/b.rs"
        ));

        // Case B: [TextDocumentEdit(a.rs), DeleteFile(a.rs)] must emit Edit BEFORE DeleteFile
        let ws_delete = WorkspaceEdit {
            changes: None,
            document_changes: Some(vec![
                DocumentChange::Edit(TextDocumentEdit {
                    text_document: OptionalVersionedTextDocumentIdentifier {
                        uri: "file:///src/a.rs".to_string(),
                        version: None,
                    },
                    edits: vec![edit_a.clone()],
                }),
                DocumentChange::DeleteFile {
                    uri: "file:///src/a.rs".to_string(),
                },
            ]),
        };
        preview.open("Delete module", ws_delete);
        let applied_del = preview.apply_checked_edits().unwrap();
        let dcs_del = applied_del.document_changes.unwrap();
        assert_eq!(dcs_del.len(), 2);
        assert!(matches!(dcs_del[0], DocumentChange::Edit(_)));
        assert!(matches!(dcs_del[1], DocumentChange::DeleteFile { .. }));

        // Case C: [CreateFile(c.rs), TextDocumentEdit(c.rs)] must emit CreateFile BEFORE Edit
        let ws_create = WorkspaceEdit {
            changes: None,
            document_changes: Some(vec![
                DocumentChange::CreateFile {
                    uri: "file:///src/c.rs".to_string(),
                },
                DocumentChange::Edit(TextDocumentEdit {
                    text_document: OptionalVersionedTextDocumentIdentifier {
                        uri: "file:///src/c.rs".to_string(),
                        version: None,
                    },
                    edits: vec![edit_a.clone()],
                }),
            ]),
        };
        preview.open("Create module", ws_create);
        let applied_create = preview.apply_checked_edits().unwrap();
        let dcs_create = applied_create.document_changes.unwrap();
        assert_eq!(dcs_create.len(), 2);
        assert!(matches!(dcs_create[0], DocumentChange::CreateFile { .. }));
        assert!(matches!(dcs_create[1], DocumentChange::Edit(_)));

        // Case D: mixed `changes` map + `document_changes` RenameFile emits Edit BEFORE RenameFile
        let mut mixed_changes = HashMap::new();
        mixed_changes.insert("file:///src/a.rs".to_string(), vec![edit_a]);
        let ws_mixed = WorkspaceEdit {
            changes: Some(mixed_changes),
            document_changes: Some(vec![DocumentChange::RenameFile {
                old_uri: "file:///src/a.rs".to_string(),
                new_uri: "file:///src/b.rs".to_string(),
            }]),
        };
        preview.open("Mixed edit + rename", ws_mixed);
        let applied_mixed = preview.apply_checked_edits().unwrap();
        let dcs_mixed = applied_mixed.document_changes.unwrap();
        assert_eq!(dcs_mixed.len(), 2);
        assert!(matches!(dcs_mixed[0], DocumentChange::Edit(_)));
        assert!(matches!(dcs_mixed[1], DocumentChange::RenameFile { .. }));
    }
}
