//! Undo / Redo stack with composite edit grouping, typing coalescing / undo stops,
//! saved-state tracking, and cross-file workspace undo support.

use crate::document::TextDocument;
use crate::model::piece_table::PieceTable;
use parking_lot::RwLock;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Default idle interval after which consecutive typing starts a new undo stop.
pub const DEFAULT_UNDO_COALESCE_TIMEOUT: Duration = Duration::from_millis(1000);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextEdit {
    pub offset: usize,
    pub deleted_text: String,
    pub inserted_text: String,
}

impl TextEdit {
    pub fn insert(offset: usize, inserted_text: &str) -> Self {
        Self {
            offset,
            deleted_text: String::new(),
            inserted_text: inserted_text.to_string(),
        }
    }

    pub fn delete(offset: usize, deleted_text: &str) -> Self {
        Self {
            offset,
            deleted_text: deleted_text.to_string(),
            inserted_text: String::new(),
        }
    }

    pub fn replace(offset: usize, deleted_text: &str, inserted_text: &str) -> Self {
        Self {
            offset,
            deleted_text: deleted_text.to_string(),
            inserted_text: inserted_text.to_string(),
        }
    }
}

#[derive(Debug, Clone)]
pub enum UndoElement {
    Single(TextEdit),
    Group(Vec<TextEdit>),
}

/// Kind of interactive typing edit eligible for coalescing within an undo stop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TypingEditKind {
    Insert,
    Backspace,
    DeleteForward,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CoalesceBucket {
    InsertNonWs,
    InsertWs,
    Backspace,
    DeleteForward,
}

#[derive(Debug, Clone, Copy)]
struct StateTransition {
    before_state_id: u64,
    after_state_id: u64,
}

pub struct UndoRedoStack {
    past: Vec<UndoElement>,
    future: Vec<UndoElement>,
    past_states: Vec<StateTransition>,
    future_states: Vec<StateTransition>,
    grouping: Option<Vec<TextEdit>>,
    current_state_id: u64,
    saved_state_id: u64,
    next_state_id: u64,
    coalesce_open: bool,
    last_bucket: Option<CoalesceBucket>,
    last_typing_at: Option<Instant>,
    coalesce_timeout: Duration,
}

impl Default for UndoRedoStack {
    fn default() -> Self {
        Self::new()
    }
}

impl UndoRedoStack {
    pub fn new() -> Self {
        Self {
            past: Vec::new(),
            future: Vec::new(),
            past_states: Vec::new(),
            future_states: Vec::new(),
            grouping: None,
            current_state_id: 0,
            saved_state_id: 0,
            next_state_id: 1,
            coalesce_open: false,
            last_bucket: None,
            last_typing_at: None,
            coalesce_timeout: DEFAULT_UNDO_COALESCE_TIMEOUT,
        }
    }

    fn alloc_state_id(&mut self) -> u64 {
        let id = self.next_state_id;
        self.next_state_id = self.next_state_id.wrapping_add(1).max(1);
        id
    }

    /// Configure the idle timeout before typing opens a new undo stop.
    pub fn set_coalesce_timeout(&mut self, timeout: Duration) {
        self.coalesce_timeout = timeout;
    }

    /// Explicitly terminate any active typing coalescing run so the next edit
    /// starts a fresh undo stop (matching VS Code `pushStackElement`).
    pub fn push_undo_stop(&mut self) {
        self.coalesce_open = false;
        self.last_bucket = None;
        self.last_typing_at = None;
    }

    /// Record that the current buffer state matches the saved file on disk.
    /// Also pushes an undo stop so subsequent typing never coalesces across the save point.
    pub fn mark_saved(&mut self) {
        self.saved_state_id = self.current_state_id;
        self.push_undo_stop();
    }

    /// Reset undo/redo history after the underlying buffer was replaced wholesale
    /// (e.g., disk reload, revert, or external replace) and align state tracking with
    /// the document's `current_state_id` and `saved_state_id` so subsequent edits allocate
    /// strictly fresh state IDs that cannot collide with the saved state.
    pub fn reset_to_state(&mut self, current_state_id: u64, saved_state_id: u64) {
        self.past.clear();
        self.future.clear();
        self.past_states.clear();
        self.future_states.clear();
        self.grouping = None;
        self.current_state_id = current_state_id;
        self.saved_state_id = saved_state_id;
        let floor = current_state_id.max(saved_state_id).wrapping_add(1).max(1);
        if self.next_state_id < floor {
            self.next_state_id = floor;
        }
        self.push_undo_stop();
    }

    /// Returns `true` when the undo/redo stack is currently at the saved state.
    pub fn is_at_saved_state(&self) -> bool {
        self.current_state_id == self.saved_state_id
    }

    /// Unique content state identifier of the current point in undo/redo history.
    pub fn current_state_id(&self) -> u64 {
        self.current_state_id
    }

    /// Unique content state identifier of the last saved state.
    pub fn saved_state_id(&self) -> u64 {
        self.saved_state_id
    }

    pub fn begin_group(&mut self) {
        self.push_undo_stop();
        self.grouping = Some(Vec::new());
    }

    pub fn end_group(&mut self) {
        if let Some(group) = self.grouping.take() {
            if !group.is_empty() {
                let before = self.current_state_id;
                let after = self.alloc_state_id();
                self.past.push(UndoElement::Group(group));
                self.past_states.push(StateTransition {
                    before_state_id: before,
                    after_state_id: after,
                });
                self.current_state_id = after;
                self.future.clear();
                self.future_states.clear();
                self.push_undo_stop();
            }
        }
    }

    pub fn push_edit(&mut self, edit: TextEdit) {
        if let Some(ref mut group) = self.grouping {
            group.push(edit);
        } else {
            let before = self.current_state_id;
            let after = self.alloc_state_id();
            self.past.push(UndoElement::Single(edit));
            self.past_states.push(StateTransition {
                before_state_id: before,
                after_state_id: after,
            });
            self.current_state_id = after;
            self.future.clear();
            self.future_states.clear();
            self.push_undo_stop();
        }
    }

    /// Push a single-cursor interactive typing/deletion edit, coalescing contiguous edits
    /// of the same kind within the active undo stop.
    ///
    /// Returns `true` if `edit` merged into the previous undo element, or `false` if a
    /// new undo element was created.
    pub fn push_typing_edit(&mut self, edit: TextEdit, kind: TypingEditKind) -> bool {
        self.push_typing_edit_at(edit, kind, Instant::now())
    }

    /// Same as [`Self::push_typing_edit`] with an explicit timestamp (useful for deterministic tests).
    pub fn push_typing_edit_at(
        &mut self,
        edit: TextEdit,
        kind: TypingEditKind,
        now: Instant,
    ) -> bool {
        if let Some(ref mut group) = self.grouping {
            group.push(edit);
            return false;
        }

        let contains_newline = edit.inserted_text.contains('\n')
            || edit.inserted_text.contains('\r')
            || edit.deleted_text.contains('\n')
            || edit.deleted_text.contains('\r');

        let bucket = match kind {
            TypingEditKind::Insert => {
                if !edit.deleted_text.is_empty() || edit.inserted_text.is_empty() || contains_newline
                {
                    None
                } else if edit.inserted_text.chars().all(|c| c == ' ' || c == '\t') {
                    Some(CoalesceBucket::InsertWs)
                } else {
                    Some(CoalesceBucket::InsertNonWs)
                }
            }
            TypingEditKind::Backspace => {
                if !edit.inserted_text.is_empty() || edit.deleted_text.is_empty() || contains_newline
                {
                    None
                } else {
                    Some(CoalesceBucket::Backspace)
                }
            }
            TypingEditKind::DeleteForward => {
                if !edit.inserted_text.is_empty() || edit.deleted_text.is_empty() || contains_newline
                {
                    None
                } else {
                    Some(CoalesceBucket::DeleteForward)
                }
            }
        };

        let within_timeout = self
            .last_typing_at
            .is_some_and(|prev| now.saturating_duration_since(prev) <= self.coalesce_timeout);

        // Never coalesce across a saved-state boundary so undoing always lands cleanly on the saved version.
        let can_try_coalesce = self.coalesce_open
            && within_timeout
            && self.current_state_id != self.saved_state_id
            && bucket.is_some()
            && self.last_bucket == bucket;

        if can_try_coalesce {
            if let Some(UndoElement::Single(prev)) = self.past.last_mut() {
                let merged = match bucket {
                    Some(CoalesceBucket::InsertNonWs | CoalesceBucket::InsertWs)
                        if prev.deleted_text.is_empty()
                            && prev.offset + prev.inserted_text.len() == edit.offset =>
                    {
                        prev.inserted_text.push_str(&edit.inserted_text);
                        true
                    }
                    Some(CoalesceBucket::Backspace)
                        if prev.inserted_text.is_empty()
                            && edit.offset + edit.deleted_text.len() == prev.offset =>
                    {
                        let mut combined =
                            String::with_capacity(edit.deleted_text.len() + prev.deleted_text.len());
                        combined.push_str(&edit.deleted_text);
                        combined.push_str(&prev.deleted_text);
                        prev.offset = edit.offset;
                        prev.deleted_text = combined;
                        true
                    }
                    Some(CoalesceBucket::DeleteForward)
                        if prev.inserted_text.is_empty() && edit.offset == prev.offset =>
                    {
                        prev.deleted_text.push_str(&edit.deleted_text);
                        true
                    }
                    _ => false,
                };

                if merged {
                    let after = self.alloc_state_id();
                    if let Some(st) = self.past_states.last_mut() {
                        st.after_state_id = after;
                    }
                    self.current_state_id = after;
                    self.future.clear();
                    self.future_states.clear();
                    self.last_typing_at = Some(now);
                    return true;
                }
            }
        }

        let before = self.current_state_id;
        let after = self.alloc_state_id();
        self.past.push(UndoElement::Single(edit));
        self.past_states.push(StateTransition {
            before_state_id: before,
            after_state_id: after,
        });
        self.current_state_id = after;
        self.future.clear();
        self.future_states.clear();

        if let Some(b) = bucket {
            self.coalesce_open = true;
            self.last_bucket = Some(b);
            self.last_typing_at = Some(now);
        } else {
            self.push_undo_stop();
        }
        false
    }

    pub fn can_undo(&self) -> bool {
        !self.past.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.future.is_empty()
    }

    pub fn past_len(&self) -> usize {
        self.past.len()
    }

    pub fn future_len(&self) -> usize {
        self.future.len()
    }

    pub fn undo(&mut self, table: &mut PieceTable) -> Option<usize> {
        self.undo_with_line_deltas(table).map(|(off, _)| off)
    }

    pub fn undo_with_line_deltas(
        &mut self,
        table: &mut PieceTable,
    ) -> Option<(usize, Vec<(usize, isize)>)> {
        let element = self.past.pop()?;
        let state = self.past_states.pop();
        self.push_undo_stop();

        let mut line_shifts = Vec::new();
        let mut revert_and_record = |table: &mut PieceTable, edit: &TextEdit| -> usize {
            let edit_start_line = table.offset_to_position(edit.offset.min(table.len())).0;
            let ins_lines = edit.inserted_text.bytes().filter(|&b| b == b'\n').count() as isize;
            let del_lines = edit.deleted_text.bytes().filter(|&b| b == b'\n').count() as isize;
            let delta = del_lines - ins_lines;
            if delta != 0 {
                line_shifts.push((edit_start_line, delta));
            }
            Self::revert_edit(table, edit)
        };
        let target_offset = match &element {
            UndoElement::Single(edit) => revert_and_record(table, edit),
            UndoElement::Group(edits) => {
                let mut last_off = None;
                for edit in edits.iter().rev() {
                    last_off = Some(revert_and_record(table, edit));
                }
                last_off.unwrap_or(0)
            }
        };

        if let Some(st) = state {
            self.current_state_id = st.before_state_id;
            self.future_states.push(st);
        }
        self.future.push(element);
        Some((target_offset, line_shifts))
    }

    pub fn redo(&mut self, table: &mut PieceTable) -> Option<usize> {
        self.redo_with_line_deltas(table).map(|(off, _)| off)
    }

    pub fn redo_with_line_deltas(
        &mut self,
        table: &mut PieceTable,
    ) -> Option<(usize, Vec<(usize, isize)>)> {
        let element = self.future.pop()?;
        let state = self.future_states.pop();
        self.push_undo_stop();

        let mut line_shifts = Vec::new();
        let mut apply_and_record = |table: &mut PieceTable, edit: &TextEdit| -> usize {
            let edit_start_line = table.offset_to_position(edit.offset.min(table.len())).0;
            let del_lines = edit.deleted_text.bytes().filter(|&b| b == b'\n').count() as isize;
            let ins_lines = edit.inserted_text.bytes().filter(|&b| b == b'\n').count() as isize;
            let delta = ins_lines - del_lines;
            if delta != 0 {
                line_shifts.push((edit_start_line, delta));
            }
            Self::apply_edit(table, edit)
        };
        let target_offset = match &element {
            UndoElement::Single(edit) => apply_and_record(table, edit),
            UndoElement::Group(edits) => {
                let mut last_off = None;
                for edit in edits {
                    last_off = Some(apply_and_record(table, edit));
                }
                last_off.unwrap_or(0)
            }
        };

        if let Some(st) = state {
            self.current_state_id = st.after_state_id;
            self.past_states.push(st);
        }
        self.past.push(element);
        Some((target_offset, line_shifts))
    }

    pub(crate) fn revert_edit(table: &mut PieceTable, edit: &TextEdit) -> usize {
        if !edit.inserted_text.is_empty() {
            let _ = table.delete_exact(edit.offset, edit.inserted_text.len());
        }
        if !edit.deleted_text.is_empty() {
            let at = table.insert_exact(edit.offset, &edit.deleted_text);
            at + edit.deleted_text.len()
        } else {
            edit.offset
        }
    }

    pub(crate) fn apply_edit(table: &mut PieceTable, edit: &TextEdit) -> usize {
        if !edit.deleted_text.is_empty() {
            let _ = table.delete_exact(edit.offset, edit.deleted_text.len());
        }
        if !edit.inserted_text.is_empty() {
            let at = table.insert_exact(edit.offset, &edit.inserted_text);
            at + edit.inserted_text.len()
        } else {
            edit.offset
        }
    }
}

/// Edits belonging to one document within a cross-file workspace undo transaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceFileEdit {
    pub doc_id: String,
    pub edits: Vec<TextEdit>,
    /// Optional document `alternative_version_id` recorded immediately before the workspace edit.
    pub alt_version_before: Option<u64>,
    /// Optional document `alternative_version_id` recorded immediately after the workspace edit.
    pub alt_version_after: Option<u64>,
    /// Optional monotonic `version_id` expected on undo (detects external divergence).
    pub expected_version_id: Option<u64>,
}

impl WorkspaceFileEdit {
    pub fn new(doc_id: impl Into<String>, edits: Vec<TextEdit>) -> Self {
        Self {
            doc_id: doc_id.into(),
            edits,
            alt_version_before: None,
            alt_version_after: None,
            expected_version_id: None,
        }
    }

    pub fn with_versions(
        mut self,
        alt_before: u64,
        alt_after: u64,
        expected_version_id: u64,
    ) -> Self {
        self.alt_version_before = Some(alt_before);
        self.alt_version_after = Some(alt_after);
        self.expected_version_id = Some(expected_version_id);
        self
    }
}

/// Atomic cross-file workspace undo/redo transaction (e.g., Rename Symbol or Replace in Files).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceUndoElement {
    pub id: u64,
    pub label: Option<String>,
    pub files: Vec<WorkspaceFileEdit>,
}

/// Result returned when undoing or redoing a cross-file workspace edit group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceUndoOutcome {
    pub element_id: u64,
    pub label: Option<String>,
    pub affected_docs: Vec<String>,
    pub skipped_docs: Vec<String>,
}

/// Cross-file workspace undo/redo coordinator mirroring VS Code's `WorkspaceUndoRedoElement`.
#[derive(Debug, Default)]
pub struct WorkspaceUndoStack {
    past: Vec<WorkspaceUndoElement>,
    future: Vec<WorkspaceUndoElement>,
    next_id: u64,
    pending_label: Option<String>,
    pending_files: Option<Vec<WorkspaceFileEdit>>,
}

impl WorkspaceUndoStack {
    pub fn new() -> Self {
        Self {
            past: Vec::new(),
            future: Vec::new(),
            next_id: 1,
            pending_label: None,
            pending_files: None,
        }
    }

    pub fn begin_transaction(&mut self, label: Option<impl Into<String>>) {
        self.pending_label = label.map(Into::into);
        self.pending_files = Some(Vec::new());
    }

    pub fn add_file_edits(&mut self, file_edit: WorkspaceFileEdit) {
        if file_edit.edits.is_empty() {
            return;
        }
        if let Some(ref mut files) = self.pending_files {
            if let Some(existing) = files.iter_mut().find(|f| f.doc_id == file_edit.doc_id) {
                existing.edits.extend(file_edit.edits);
                if file_edit.alt_version_after.is_some() {
                    existing.alt_version_after = file_edit.alt_version_after;
                }
                if file_edit.expected_version_id.is_some() {
                    existing.expected_version_id = file_edit.expected_version_id;
                }
            } else {
                files.push(file_edit);
            }
        } else {
            self.push_workspace_edit(None::<String>, vec![file_edit]);
        }
    }

    pub fn commit_transaction(&mut self) -> Option<u64> {
        let label = self.pending_label.take();
        let files = self.pending_files.take()?;
        if files.is_empty() {
            return None;
        }
        Some(self.push_workspace_edit(label, files))
    }

    pub fn push_workspace_edit(
        &mut self,
        label: Option<impl Into<String>>,
        files: Vec<WorkspaceFileEdit>,
    ) -> u64 {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        self.past.push(WorkspaceUndoElement {
            id,
            label: label.map(Into::into),
            files,
        });
        self.future.clear();
        id
    }

    pub fn can_undo(&self) -> bool {
        !self.past.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.future.is_empty()
    }

    pub fn past_len(&self) -> usize {
        self.past.len()
    }

    pub fn future_len(&self) -> usize {
        self.future.len()
    }

    pub fn peek_undo(&self) -> Option<&WorkspaceUndoElement> {
        self.past.last()
    }

    pub fn peek_redo(&self) -> Option<&WorkspaceUndoElement> {
        self.future.last()
    }

    /// Undo the most recent cross-file edit across buffers resolved via `get_table`.
    pub fn undo_with<'a, F>(&mut self, mut get_table: F) -> Option<WorkspaceUndoOutcome>
    where
        F: FnMut(&str) -> Option<&'a mut PieceTable>,
    {
        let element = self.past.pop()?;
        let mut affected_docs = Vec::new();
        let mut skipped_docs = Vec::new();

        for file in element.files.iter().rev() {
            if let Some(table) = get_table(&file.doc_id) {
                for edit in file.edits.iter().rev() {
                    UndoRedoStack::revert_edit(table, edit);
                }
                affected_docs.push(file.doc_id.clone());
            } else {
                skipped_docs.push(file.doc_id.clone());
            }
        }

        let outcome = WorkspaceUndoOutcome {
            element_id: element.id,
            label: element.label.clone(),
            affected_docs,
            skipped_docs,
        };
        self.future.push(element);
        Some(outcome)
    }

    /// Redo the most recently undone cross-file edit across buffers resolved via `get_table`.
    pub fn redo_with<'a, F>(&mut self, mut get_table: F) -> Option<WorkspaceUndoOutcome>
    where
        F: FnMut(&str) -> Option<&'a mut PieceTable>,
    {
        let element = self.future.pop()?;
        let mut affected_docs = Vec::new();
        let mut skipped_docs = Vec::new();

        for file in &element.files {
            if let Some(table) = get_table(&file.doc_id) {
                for edit in &file.edits {
                    UndoRedoStack::apply_edit(table, edit);
                }
                affected_docs.push(file.doc_id.clone());
            } else {
                skipped_docs.push(file.doc_id.clone());
            }
        }

        let outcome = WorkspaceUndoOutcome {
            element_id: element.id,
            label: element.label.clone(),
            affected_docs,
            skipped_docs,
        };
        self.past.push(element);
        Some(outcome)
    }

    /// Undo the latest cross-file edit directly against managed `TextDocument`s,
    /// updating each document's dirty/version state cleanly.
    pub fn undo_documents(
        &mut self,
        docs: &HashMap<String, Arc<RwLock<TextDocument>>>,
    ) -> Option<WorkspaceUndoOutcome> {
        let mut element = self.past.pop()?;
        let mut affected_docs = Vec::new();
        let mut skipped_docs = Vec::new();

        for file in element.files.iter_mut().rev() {
            let Some(doc_lock) = docs.get(&file.doc_id) else {
                skipped_docs.push(file.doc_id.clone());
                continue;
            };
            let mut doc = doc_lock.write();
            if let Some(expected_vid) = file.expected_version_id {
                if doc.version_id != expected_vid {
                    skipped_docs.push(file.doc_id.clone());
                    continue;
                }
            }
            {
                let mut buf = doc.buffer.write();
                for edit in file.edits.iter().rev() {
                    UndoRedoStack::revert_edit(&mut buf, edit);
                }
            }
            if let Some(alt_before) = file.alt_version_before {
                doc.mark_state_id(alt_before);
            } else {
                doc.mark_edited();
            }
            file.expected_version_id = Some(doc.version_id);
            affected_docs.push(file.doc_id.clone());
        }

        let outcome = WorkspaceUndoOutcome {
            element_id: element.id,
            label: element.label.clone(),
            affected_docs,
            skipped_docs,
        };
        self.future.push(element);
        Some(outcome)
    }

    /// Redo the latest undone cross-file edit directly against managed `TextDocument`s.
    pub fn redo_documents(
        &mut self,
        docs: &HashMap<String, Arc<RwLock<TextDocument>>>,
    ) -> Option<WorkspaceUndoOutcome> {
        let mut element = self.future.pop()?;
        let mut affected_docs = Vec::new();
        let mut skipped_docs = Vec::new();

        for file in &mut element.files {
            let Some(doc_lock) = docs.get(&file.doc_id) else {
                skipped_docs.push(file.doc_id.clone());
                continue;
            };
            let mut doc = doc_lock.write();
            if let Some(expected_vid) = file.expected_version_id {
                if doc.version_id != expected_vid {
                    skipped_docs.push(file.doc_id.clone());
                    continue;
                }
            }
            {
                let mut buf = doc.buffer.write();
                for edit in &file.edits {
                    UndoRedoStack::apply_edit(&mut buf, edit);
                }
            }
            if let Some(alt_after) = file.alt_version_after {
                doc.mark_state_id(alt_after);
            } else {
                doc.mark_edited();
            }
            file.expected_version_id = Some(doc.version_id);
            affected_docs.push(file.doc_id.clone());
        }

        let outcome = WorkspaceUndoOutcome {
            element_id: element.id,
            label: element.label.clone(),
            affected_docs,
            skipped_docs,
        };
        self.past.push(element);
        Some(outcome)
    }

    /// Drop references to a closed/removed document from history stacks.
    pub fn remove_document(&mut self, doc_id: &str) {
        for elem in &mut self.past {
            elem.files.retain(|f| f.doc_id != doc_id);
        }
        self.past.retain(|e| !e.files.is_empty());
        for elem in &mut self.future {
            elem.files.retain(|f| f.doc_id != doc_id);
        }
        self.future.retain(|e| !e.files.is_empty());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_undo_redo() {
        let mut table = PieceTable::from_str("Hello");
        let mut stack = UndoRedoStack::new();

        // Perform edit: insert " World" at offset 5
        table.insert(5, " World");
        stack.push_edit(TextEdit::insert(5, " World"));
        assert_eq!(table.to_string(), "Hello World");

        // Undo
        assert!(stack.can_undo());
        stack.undo(&mut table);
        assert_eq!(table.to_string(), "Hello");

        // Redo
        assert!(stack.can_redo());
        stack.redo(&mut table);
        assert_eq!(table.to_string(), "Hello World");
    }

    #[test]
    fn test_undo_typing_coalescing_undo_stops_and_saved_state() {
        let mut table = PieceTable::from_str("");
        let mut stack = UndoRedoStack::new();
        let t0 = Instant::now();
        assert!(stack.is_at_saved_state());

        // Sequential single-char typing within timeout coalesces into one undo step
        for (i, ch) in ['h', 'e', 'l', 'l', 'o'].into_iter().enumerate() {
            let s = ch.to_string();
            table.insert(i, &s);
            let merged = stack.push_typing_edit_at(
                TextEdit::insert(i, &s),
                TypingEditKind::Insert,
                t0 + Duration::from_millis((i as u64) * 50),
            );
            assert_eq!(merged, i > 0);
        }
        assert_eq!(table.to_string(), "hello");
        assert_eq!(stack.past_len(), 1);
        assert!(!stack.is_at_saved_state());

        // Explicit undo stop breaks coalescing
        stack.push_undo_stop();
        table.insert(5, "!");
        assert!(!stack.push_typing_edit_at(
            TextEdit::insert(5, "!"),
            TypingEditKind::Insert,
            t0 + Duration::from_millis(260),
        ));
        assert_eq!(stack.past_len(), 2);

        // Newlines never coalesce
        table.insert(6, "\n");
        assert!(!stack.push_typing_edit_at(
            TextEdit::insert(6, "\n"),
            TypingEditKind::Insert,
            t0 + Duration::from_millis(270),
        ));
        assert_eq!(stack.past_len(), 3);

        // Mark saved at "hello!\n"
        stack.mark_saved();
        assert!(stack.is_at_saved_state());

        // Typing after save MUST NOT coalesce into pre-save entry (preserves saved boundary)
        table.insert(7, "x");
        assert!(!stack.push_typing_edit_at(
            TextEdit::insert(7, "x"),
            TypingEditKind::Insert,
            t0 + Duration::from_millis(280),
        ));
        table.insert(8, "y");
        assert!(stack.push_typing_edit_at(
            TextEdit::insert(8, "y"),
            TypingEditKind::Insert,
            t0 + Duration::from_millis(285),
        ));
        assert!(!stack.is_at_saved_state());

        // Backspace coalescing on non-newline chars
        let d1 = table.delete(8, 1); // 'y'
        stack.push_typing_edit_at(
            TextEdit::delete(8, &d1),
            TypingEditKind::Backspace,
            t0 + Duration::from_millis(290),
        );
        let d2 = table.delete(7, 1); // 'x'
        assert!(stack.push_typing_edit_at(
            TextEdit::delete(7, &d2),
            TypingEditKind::Backspace,
            t0 + Duration::from_millis(320),
        ));
        assert_eq!(table.to_string(), "hello!\n");

        // Undo back to saved state clears dirty (`is_at_saved_state() == true`)
        assert!(stack.undo(&mut table).is_some()); // undo coalesced backspaces -> "hello!\nxy"
        assert_eq!(table.to_string(), "hello!\nxy");
        assert!(!stack.is_at_saved_state());
        assert!(stack.undo(&mut table).is_some()); // undo "xy" -> "hello!\n" (saved!)
        assert_eq!(table.to_string(), "hello!\n");
        assert!(stack.is_at_saved_state());

        // Undo past saved state becomes dirty again; redo returns to saved state
        assert!(stack.undo(&mut table).is_some());
        assert!(!stack.is_at_saved_state());
        assert!(stack.redo(&mut table).is_some());
        assert!(stack.is_at_saved_state());

        // Timeout breaks coalescing
        table.insert(7, "a");
        stack.push_typing_edit_at(
            TextEdit::insert(7, "a"),
            TypingEditKind::Insert,
            t0 + Duration::from_secs(10),
        );
        table.insert(8, "b");
        assert!(!stack.push_typing_edit_at(
            TextEdit::insert(8, "b"),
            TypingEditKind::Insert,
            t0 + Duration::from_secs(20),
        ));
    }

    #[test]
    fn test_workspace_undo_stack_cross_file_undo_redo() {
        use crate::document::TextDocument;
        use parking_lot::RwLock;
        use std::collections::HashMap;
        use std::sync::Arc;

        let doc_a = Arc::new(RwLock::new(TextDocument::new("fn old() {}", None, Some("rust"))));
        let doc_b = Arc::new(RwLock::new(TextDocument::new("old();", None, Some("rust"))));
        let mut docs: HashMap<String, Arc<RwLock<TextDocument>>> = HashMap::new();
        docs.insert("a.rs".to_string(), doc_a.clone());
        docs.insert("b.rs".to_string(), doc_b.clone());

        let mut ws = WorkspaceUndoStack::new();
        ws.begin_transaction(Some("Rename old -> new"));

        // Apply cross-file rename to doc_a and doc_b
        {
            let mut d = doc_a.write();
            let alt_before = d.alternative_version_id;
            d.buffer.write().delete(3, 3);
            d.buffer.write().insert(3, "new");
            d.mark_edited();
            let alt_after = d.alternative_version_id;
            ws.add_file_edits(
                WorkspaceFileEdit::new("a.rs", vec![TextEdit::replace(3, "old", "new")])
                    .with_versions(alt_before, alt_after, d.version_id),
            );
        }
        {
            let mut d = doc_b.write();
            let alt_before = d.alternative_version_id;
            d.buffer.write().delete(0, 3);
            d.buffer.write().insert(0, "new");
            d.mark_edited();
            let alt_after = d.alternative_version_id;
            ws.add_file_edits(
                WorkspaceFileEdit::new("b.rs", vec![TextEdit::replace(0, "old", "new")])
                    .with_versions(alt_before, alt_after, d.version_id),
            );
        }
        assert!(ws.commit_transaction().is_some());
        assert_eq!(doc_a.read().text(), "fn new() {}");
        assert_eq!(doc_b.read().text(), "new();");
        assert!(doc_a.read().is_dirty);
        assert!(doc_b.read().is_dirty);

        // Undo reverts both documents and restores clean saved state
        let undo_out = ws.undo_documents(&docs).unwrap();
        assert_eq!(undo_out.affected_docs.len(), 2);
        assert!(undo_out.skipped_docs.is_empty());
        assert_eq!(doc_a.read().text(), "fn old() {}");
        assert_eq!(doc_b.read().text(), "old();");
        assert!(!doc_a.read().is_dirty);
        assert!(!doc_b.read().is_dirty);

        // Redo re-applies both documents and marks dirty again
        let redo_out = ws.redo_documents(&docs).unwrap();
        assert_eq!(redo_out.affected_docs.len(), 2);
        assert_eq!(doc_a.read().text(), "fn new() {}");
        assert_eq!(doc_b.read().text(), "new();");
        assert!(doc_a.read().is_dirty);
        assert!(doc_b.read().is_dirty);

        // Missing/closed document is gracefully reported in skipped_docs
        docs.remove("b.rs");
        let partial = ws.undo_documents(&docs).unwrap();
        assert_eq!(partial.affected_docs, vec!["a.rs".to_string()]);
        assert_eq!(partial.skipped_docs, vec!["b.rs".to_string()]);
        assert_eq!(doc_a.read().text(), "fn old() {}");
    }

    #[test]
    fn test_undo_redo_exact_crlf_adjacent_edits_never_corrupt() {
        // 1. Insert '\r' immediately before '\n' -> undo restores exact "a\n" (not "a")
        let mut t1 = PieceTable::from_str("a\n");
        let mut s1 = UndoRedoStack::new();
        let off = t1.insert_aligned(1, "\r");
        assert_eq!(off, 1);
        assert_eq!(t1.to_string(), "a\r\n");
        assert!(!t1.has_split_crlf());
        s1.push_edit(TextEdit::insert(off, "\r"));
        assert!(s1.undo(&mut t1).is_some());
        assert_eq!(t1.to_string(), "a\n");
        assert!(s1.redo(&mut t1).is_some());
        assert_eq!(t1.to_string(), "a\r\n");
        assert!(!t1.has_split_crlf());

        // 2. Insert '\n' immediately after '\r' -> undo restores exact "a\r" (not "a")
        let mut t2 = PieceTable::from_str("a\r");
        let mut s2 = UndoRedoStack::new();
        let off2 = t2.insert_aligned(2, "\n");
        assert_eq!(off2, 2);
        assert_eq!(t2.to_string(), "a\r\n");
        assert!(!t2.has_split_crlf());
        s2.push_edit(TextEdit::insert(off2, "\n"));
        assert!(s2.undo(&mut t2).is_some());
        assert_eq!(t2.to_string(), "a\r");
        assert!(s2.redo(&mut t2).is_some());
        assert_eq!(t2.to_string(), "a\r\n");
        assert!(!t2.has_split_crlf());

        // 3. Delete text between '\r' and '\n' (triggering CRLF stitch) -> undo restores exact original
        let mut t3 = PieceTable::from_str("x\rMIDDLE\ny");
        let mut s3 = UndoRedoStack::new();
        let (del_off, deleted) = t3.delete_aligned(2, 6);
        assert_eq!(del_off, 2);
        assert_eq!(deleted, "MIDDLE");
        assert_eq!(t3.to_string(), "x\r\ny");
        assert!(!t3.has_split_crlf());
        s3.push_edit(TextEdit::delete(del_off, &deleted));
        assert!(s3.undo(&mut t3).is_some());
        assert_eq!(t3.to_string(), "x\rMIDDLE\ny");
        assert!(s3.redo(&mut t3).is_some());
        assert_eq!(t3.to_string(), "x\r\ny");
        assert!(!t3.has_split_crlf());
    }

    #[test]
    fn test_reset_to_state_advances_next_state_id_past_saved_state() {
        let mut stack = UndoRedoStack::new();
        stack.push_edit(TextEdit::insert(0, "a"));
        assert_eq!(stack.current_state_id(), 1);
        stack.mark_saved();
        // Simulate external reload bumping document saved_alternative_version_id to 2
        stack.reset_to_state(2, 2);
        assert!(!stack.can_undo());
        assert!(!stack.can_redo());
        assert!(stack.is_at_saved_state());
        assert_eq!(stack.current_state_id(), 2);
        assert_eq!(stack.saved_state_id(), 2);

        // Next edit MUST allocate a strictly fresh state ID (> 2), never colliding with saved 2
        stack.push_edit(TextEdit::insert(0, "b"));
        assert_eq!(stack.current_state_id(), 3);
        assert!(!stack.is_at_saved_state());
    }
}
