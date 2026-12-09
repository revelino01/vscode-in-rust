//! VS Code editing commands that act on whole lines and selections.

use super::*;

/// Largest number of selection snapshots kept for `cursorUndo` and shrink selection.
const MAX_SELECTION_HISTORY: usize = 100;

/// Byte ranges of the bracket pair that most closely encloses `start..end` in `text`.
fn enclosing_brackets(text: &str, start: usize, end: usize) -> Option<(usize, usize)> {
    let bytes = text.as_bytes();
    let mut depth = [0usize; 3];
    let kind = |b: u8| match b {
        b'(' | b')' => 0,
        b'[' | b']' => 1,
        _ => 2,
    };
    let mut open = None;
    for i in (0..start.min(bytes.len())).rev() {
        match bytes[i] {
            b')' | b']' | b'}' => depth[kind(bytes[i])] += 1,
            b'(' | b'[' | b'{' => {
                let k = kind(bytes[i]);
                if depth[k] == 0 {
                    open = Some(i);
                    break;
                }
                depth[k] -= 1;
            }
            _ => {}
        }
    }
    let open = open?;
    let (opening, closing) = match bytes[open] {
        b'(' => (b'(', b')'),
        b'[' => (b'[', b']'),
        _ => (b'{', b'}'),
    };
    let mut nested = 0usize;
    for (i, &b) in bytes.iter().enumerate().skip(open + 1) {
        if b == opening {
            nested += 1;
        } else if b == closing {
            if nested == 0 {
                return (i >= end).then_some((open, i));
            }
            nested -= 1;
        }
    }
    None
}

impl EditorView {
    /// Line ranges touched by the selections, sorted, with adjacent ranges merged.
    pub(super) fn selected_line_blocks(&self) -> Vec<(usize, usize)> {
        let mut blocks: Vec<(usize, usize)> = self
            .cursor_state
            .selections
            .iter()
            .map(|sel| {
                let start = sel.start();
                let end = sel.end();
                let last = if end.line > start.line && end.column == 0 {
                    end.line - 1
                } else {
                    end.line
                };
                (start.line, last)
            })
            .collect();
        blocks.sort_unstable();
        let mut merged: Vec<(usize, usize)> = Vec::with_capacity(blocks.len());
        for (start, end) in blocks {
            match merged.last_mut() {
                Some(last) if start <= last.1 + 1 => last.1 = last.1.max(end),
                _ => merged.push((start, end)),
            }
        }
        merged
    }

    /// Remember `selections` so `cursorUndo` can return to them.
    pub(super) fn push_selection_history(&mut self, selections: Vec<Selection>) {
        if self.selection_history.last() == Some(&selections) {
            return;
        }
        if self.selection_history.len() >= MAX_SELECTION_HISTORY {
            self.selection_history.remove(0);
        }
        self.selection_history.push(selections);
        self.selection_redo_history.clear();
    }

    /// `editor.action.deleteLines` (Ctrl+Shift+K) — truly multi-cursor.
    pub fn delete_lines(&mut self) -> bool {
        if self.is_read_only {
            return false;
        }
        self.preferred_visual_col = None;
        self.auto_closed_offsets.clear();
        self.undo_stack.push_undo_stop();
        let orig_sels = self.cursor_state.selections.clone();
        let blocks = self.selected_line_blocks();
        if blocks.is_empty() {
            return false;
        }
        let edits: Vec<(usize, usize, String)> = {
            let buf = self.buffer.read();
            blocks
                .iter()
                .filter_map(|&(first, last)| {
                    let (mut start, _) = buf.get_line_offsets(first)?;
                    let end = match buf.get_line_offsets(last + 1) {
                        Some((next_start, _)) => next_start,
                        None => {
                            // Last line of the file: remove the preceding newline instead.
                            if first > 0 {
                                let previous = buf.get_line_content(first - 1).unwrap_or_default();
                                start = buf.get_line_offsets(first - 1)?.0 + previous.len();
                            }
                            buf.len()
                        }
                    };
                    Some((start, end, String::new()))
                })
                .collect()
        };
        if !self.apply_offset_edits(edits) {
            return false;
        }
        let new_sels: Vec<Selection> = {
            let buf = self.buffer.read();
            let max_line = buf.line_count().saturating_sub(1);
            orig_sels
                .iter()
                .map(|sel| {
                    let line = sel.start().line;
                    let col = sel.active.column;
                    let mut deleted_above = 0usize;
                    let mut block_start = line;
                    for &(b_first, b_last) in &blocks {
                        if b_last < line {
                            deleted_above += b_last - b_first + 1;
                        } else if b_first <= line && line <= b_last {
                            block_start = b_first;
                            break;
                        }
                    }
                    let target_line = block_start.saturating_sub(deleted_above).min(max_line);
                    let content = buf.get_line_content(target_line).unwrap_or_default();
                    Selection::cursor(Position::new(target_line, clamp_utf16_col(&content, col)))
                })
                .collect()
        };
        self.cursor_state.selections = new_sels;
        self.cursor_state.normalize_and_merge();
        true
    }

    /// `editor.action.indentLines`: indent every selected line by one unit.
    pub fn indent_lines(&mut self) -> bool {
        if self.is_read_only {
            return false;
        }
        self.preferred_visual_col = None;
        self.auto_closed_offsets.clear();
        self.undo_stack.push_undo_stop();
        let selections = self.cursor_state.selections.clone();
        let blocks = self.selected_line_blocks();
        let unit = self.indent_unit();
        let unit_len: usize = unit.chars().map(char::len_utf16).sum();
        let edits: Vec<(usize, usize, String)> = {
            let buf = self.buffer.read();
            blocks
                .iter()
                .flat_map(|&(first, last)| first..=last)
                .filter_map(|line| buf.get_line_offsets(line))
                .map(|(start, _)| (start, start, unit.clone()))
                .collect()
        };
        if !self.apply_offset_edits(edits) {
            return false;
        }
        let shift = |p: Position| {
            if blocks.iter().any(|&(first, last)| p.line >= first && p.line <= last) {
                Position::new(p.line, p.column + unit_len)
            } else {
                p
            }
        };
        self.cursor_state.selections = selections
            .iter()
            .map(|sel| Selection::new(shift(sel.anchor), shift(sel.active)))
            .collect();
        self.cursor_state.normalize_and_merge();
        true
    }

    /// `editor.action.selectHighlights` (Ctrl+Shift+L): a selection on every occurrence of the
    /// selected text, or of the word under the cursor.
    pub fn select_highlights(&mut self) -> bool {
        let before = self.cursor_state.selections.clone();
        let primary = self.cursor_state.primary().clone();
        let (start, end) = if primary.is_empty() {
            self.word_range_at(primary.active)
        } else {
            (primary.start(), primary.end())
        };
        if start == end {
            return false;
        }
        let selections: Vec<Selection> = {
            let buf = self.buffer.read();
            let text = buf.to_string();
            let from = buf.position_to_offset(start.line, start.column);
            let to = buf.position_to_offset(end.line, end.column);
            let Some(needle) = text.get(from..to).filter(|n| !n.trim().is_empty()) else {
                return false;
            };
            let position = |offset: usize| {
                let (line, column) = buf.offset_to_position(offset);
                Position::new(line, column)
            };
            let mut found: Vec<Selection> = text
                .match_indices(needle)
                .map(|(i, m)| Selection::new(position(i), position(i + m.len())))
                .collect();
            // The selection that was already there stays primary.
            if let Some(index) = found.iter().position(|s| s.start() == start) {
                found.swap(0, index);
            }
            found
        };
        if selections.is_empty() {
            return false;
        }
        self.push_selection_history(before);
        self.cursor_state.selections = selections;
        true
    }

    /// Strict word range (classifier == 2) touching `pos`, returning `None` on whitespace or
    /// punctuation. UTF-16 column safe.
    fn strict_word_range_at(&self, pos: Position) -> Option<(Position, Position)> {
        let buf = self.buffer.read();
        let line_content = buf.get_line_content(pos.line)?;
        let byte_col = utf16_col_to_byte_offset(&line_content, pos.column);
        let is_word = |c: char| self.classify_word_char(c) == 2;
        let on_word = line_content[byte_col..].chars().next().is_some_and(is_word);
        let before_word = byte_col > 0
            && line_content[..byte_col]
                .chars()
                .next_back()
                .is_some_and(is_word);
        if !on_word && !before_word {
            return None;
        }
        let mut word_start = byte_col;
        while let Some((prev_idx, ch)) = line_content[..word_start].char_indices().next_back() {
            if is_word(ch) {
                word_start = prev_idx;
            } else {
                break;
            }
        }
        let mut word_end = byte_col;
        while let Some(ch) = line_content[word_end..].chars().next() {
            if is_word(ch) {
                word_end += ch.len_utf8();
            } else {
                break;
            }
        }
        if word_end <= word_start {
            return None;
        }
        let start_col = crate::model::byte_offset_to_utf16_col(&line_content, word_start);
        let end_col = crate::model::byte_offset_to_utf16_col(&line_content, word_end);
        Some((Position::new(pos.line, start_col), Position::new(pos.line, end_col)))
    }

    /// All highlighted occurrences of the word under the primary cursor (whole-word) or of the
    /// primary non-empty selection (exact match), in ascending document order.
    fn word_highlight_ranges(&self) -> Vec<(Position, Position)> {
        let primary = self.cursor_state.primary().clone();
        let (start, end, whole_word) = if primary.is_empty() {
            let Some((s, e)) = self.strict_word_range_at(primary.active) else {
                return Vec::new();
            };
            (s, e, true)
        } else {
            (primary.start(), primary.end(), false)
        };
        if start == end {
            return Vec::new();
        }
        let is_word = |c: char| self.classify_word_char(c) == 2;
        let buf = self.buffer.read();
        let text = buf.to_string();
        let from = buf.position_to_offset(start.line, start.column);
        let to = buf.position_to_offset(end.line, end.column);
        let Some(needle) = text.get(from..to).filter(|n| !n.trim().is_empty()) else {
            return Vec::new();
        };
        text.match_indices(needle)
            .filter(|&(i, m)| {
                if !whole_word {
                    return true;
                }
                let prev_word = text[..i].chars().next_back().is_some_and(is_word);
                let next_word = text[i + m.len()..].chars().next().is_some_and(is_word);
                !prev_word && !next_word
            })
            .map(|(i, m)| {
                let (sl, sc) = buf.offset_to_position(i);
                let (el, ec) = buf.offset_to_position(i + m.len());
                (Position::new(sl, sc), Position::new(el, ec))
            })
            .collect()
    }

    /// Whether the primary cursor/selection currently produces any word highlights.
    /// Computed in O(line_len) without cloning the buffer so keybinding evaluation stays cheap.
    pub fn has_word_highlights(&self) -> bool {
        let primary = self.cursor_state.primary();
        if primary.is_empty() {
            return self.strict_word_range_at(primary.active).is_some();
        }
        let s = primary.start();
        let e = primary.end();
        let buf = self.buffer.read();
        for line in s.line..=e.line {
            let Some(content) = buf.get_line_content(line) else {
                continue;
            };
            let start_b = if line == s.line {
                utf16_col_to_byte_offset(&content, s.column)
            } else {
                0
            };
            let end_b = if line == e.line {
                utf16_col_to_byte_offset(&content, e.column)
            } else {
                content.len()
            };
            if start_b < end_b && content[start_b..end_b].chars().any(|c| !c.is_whitespace()) {
                return true;
            }
        }
        false
    }

    /// `editor.action.changeAll` (`Ctrl+F2`): select every whole-word occurrence of the word under
    /// the cursor (or every occurrence of the active selection), keeping the active occurrence
    /// primary.
    pub fn change_all_occurrences(&mut self) -> bool {
        let before = self.cursor_state.selections.clone();
        let primary = self.cursor_state.primary().clone();
        let anchor_pos = if primary.is_empty() {
            self.strict_word_range_at(primary.active).map(|(s, _)| s)
        } else {
            Some(primary.start())
        };
        let ranges = self.word_highlight_ranges();
        if ranges.is_empty() {
            return false;
        }
        let mut found: Vec<Selection> = ranges
            .into_iter()
            .map(|(s, e)| Selection::new(s, e))
            .collect();
        if let Some(target_start) = anchor_pos {
            if let Some(idx) = found.iter().position(|s| s.start() == target_start) {
                found.swap(0, idx);
            }
        }
        self.push_selection_history(before);
        self.cursor_state.selections = found;
        true
    }

    /// `editor.action.wordHighlight.next` / `prev` (`F7` / `Shift+F7`): jump to the next or
    /// previous occurrence of the current word/selection, wrapping around the document.
    pub fn goto_word_highlight(&mut self, forward: bool) -> bool {
        let ranges = self.word_highlight_ranges();
        if ranges.len() < 2 {
            return false;
        }
        let before = self.cursor_state.selections.clone();
        let primary = self.cursor_state.primary().clone();
        let was_non_empty = !primary.is_empty();
        let cur = primary.start();
        let target = if let Some(idx) = ranges.iter().position(|&(s, e)| s <= cur && cur <= e) {
            let next_idx = if forward {
                (idx + 1) % ranges.len()
            } else {
                (idx + ranges.len() - 1) % ranges.len()
            };
            ranges[next_idx]
        } else if forward {
            ranges
                .iter()
                .copied()
                .find(|&(s, _)| s > cur)
                .unwrap_or(ranges[0])
        } else {
            ranges
                .iter()
                .rev()
                .copied()
                .find(|&(s, _)| s < cur)
                .unwrap_or(ranges[ranges.len() - 1])
        };
        self.push_selection_history(before);
        self.cursor_state.clear_secondary_cursors();
        self.jump_to_position_and_unfold(target.0);
        if was_non_empty {
            *self.cursor_state.primary_mut() = Selection::new(target.0, target.1);
        }
        true
    }

    /// `editor.action.addSelectionToPreviousFindMatch`: mirror of
    /// [`Self::add_selection_to_next_find_match`] scanning backwards and wrapping to the end.
    pub fn add_selection_to_previous_find_match(&mut self) -> bool {
        if self.cursor_state.selections.len() == 1 && self.cursor_state.primary().is_empty() {
            let Some((start, end)) = self.strict_word_range_at(self.primary_position()) else {
                return false;
            };
            let before = self.cursor_state.selections.clone();
            self.push_selection_history(before);
            *self.cursor_state.primary_mut() = Selection::new(start, end);
            return true;
        }

        let primary = self.cursor_state.primary().clone();
        if primary.is_empty() {
            return false;
        }
        let buf = self.buffer.read();
        let p_s = primary.start();
        let p_e = primary.end();
        let p_start_off = buf.position_to_offset(p_s.line, p_s.column);
        let p_end_off = buf.position_to_offset(p_e.line, p_e.column);
        let needle = buf.get_range(p_start_off, p_end_off);
        if needle.is_empty() {
            return false;
        }
        let existing_ranges: Vec<(usize, usize)> = self
            .cursor_state
            .selections
            .iter()
            .map(|sel| {
                let s = sel.start();
                let e = sel.end();
                let so = buf.position_to_offset(s.line, s.column);
                let eo = buf.position_to_offset(e.line, e.column);
                if so <= eo { (so, eo) } else { (eo, so) }
            })
            .collect();
        let search_before = existing_ranges
            .iter()
            .map(|&(so, _)| so)
            .min()
            .unwrap_or(p_start_off);
        let text = buf.to_string();
        let find_prev = |from_byte: usize, to_byte: usize| -> Option<(usize, usize)> {
            let start = buf.floor_char_boundary(from_byte.min(text.len()));
            let end = buf.floor_char_boundary(to_byte.min(text.len()));
            if start >= end {
                return None;
            }
            for (rel, m) in text[start..end].rmatch_indices(&needle) {
                let m_start = start + rel;
                let m_end = m_start + m.len();
                let overlaps = existing_ranges
                    .iter()
                    .any(|&(es, ee)| m_start < ee && es < m_end);
                if !overlaps {
                    return Some((m_start, m_end));
                }
            }
            None
        };
        let found = find_prev(0, search_before).or_else(|| find_prev(search_before, text.len()));
        if let Some((m_start, m_end)) = found {
            let (s_line, s_col) = buf.offset_to_position(m_start);
            let (e_line, e_col) = buf.offset_to_position(m_end);
            drop(buf);
            let before = self.cursor_state.selections.clone();
            self.push_selection_history(before);
            self.cursor_state.add_selection(Selection::new(
                Position::new(s_line, s_col),
                Position::new(e_line, e_col),
            ));
            let u1 = self.folding_model.unfold_containing(s_line);
            let u2 = self.folding_model.unfold_containing(e_line);
            if u1 || u2 {
                self.bump_folding_layout_epoch();
            }
            self.cursor_state.normalize_and_merge();
            true
        } else {
            false
        }
    }

    /// `editor.action.duplicateSelection`: duplicates each non-empty selection inline right after
    /// itself (keeping the copy selected), or duplicates the line down for empty cursors.
    pub fn duplicate_selection(&mut self) -> bool {
        if self.is_read_only {
            return false;
        }
        if self.cursor_state.selections.iter().all(Selection::is_empty) {
            return self.duplicate_lines_down();
        }
        self.preferred_visual_col = None;
        self.auto_closed_offsets.clear();
        self.undo_stack.push_undo_stop();
        self.cursor_state.normalize_and_merge();

        struct DupItem {
            orig_idx: usize,
            insert_at: usize,
            inserted: String,
            anchor_rel: usize,
            active_rel: usize,
        }

        let eol = self.end_of_line().as_str().to_string();
        let mut items: Vec<DupItem> = {
            let buf = self.buffer.read();
            self.cursor_state
                .selections
                .iter()
                .enumerate()
                .filter_map(|(orig_idx, sel)| {
                    if sel.is_empty() {
                        let line = sel.active.line;
                        let line_text = buf.get_line_content(line)?;
                        let (line_start, _) = buf.get_line_offsets(line)?;
                        let line_end = line_start + line_text.len();
                        let col_byte = utf16_col_to_byte_offset(&line_text, sel.active.column);
                        let inserted = format!("{eol}{line_text}");
                        let rel = eol.len() + col_byte;
                        Some(DupItem {
                            orig_idx,
                            insert_at: line_end,
                            inserted,
                            anchor_rel: rel,
                            active_rel: rel,
                        })
                    } else {
                        let s = sel.start();
                        let e = sel.end();
                        let s_off = buf.position_to_offset(s.line, s.column);
                        let e_off = buf.position_to_offset(e.line, e.column);
                        let (so, eo) = if s_off <= e_off { (s_off, e_off) } else { (e_off, s_off) };
                        let copied = buf.get_range(so, eo);
                        let len = copied.len();
                        let (anchor_rel, active_rel) = if sel.anchor > sel.active {
                            (len, 0)
                        } else {
                            (0, len)
                        };
                        Some(DupItem {
                            orig_idx,
                            insert_at: eo,
                            inserted: copied,
                            anchor_rel,
                            active_rel,
                        })
                    }
                })
                .collect()
        };
        if items.is_empty() {
            return false;
        }
        items.sort_by_key(|it| (it.insert_at, it.orig_idx));

        // Combine any edits sharing the exact same `insert_at` so `apply_offset_edits` receives
        // strictly distinct offsets and post-edit byte positions remain exact.
        let mut edits: Vec<(usize, usize, String)> = Vec::with_capacity(items.len());
        let mut new_byte_ranges: Vec<(usize, usize, usize)> = Vec::with_capacity(items.len());
        let mut cum_delta = 0usize;
        for item in items {
            let base = item.insert_at + cum_delta;
            new_byte_ranges.push((
                item.orig_idx,
                base + item.anchor_rel,
                base + item.active_rel,
            ));
            cum_delta += item.inserted.len();
            if let Some(last) = edits.last_mut().filter(|e| e.0 == item.insert_at) {
                last.2.push_str(&item.inserted);
            } else {
                edits.push((item.insert_at, item.insert_at, item.inserted));
            }
        }
        if !self.apply_offset_edits(edits) {
            return false;
        }
        new_byte_ranges.sort_by_key(|&(orig_idx, _, _)| orig_idx);
        let new_sels: Vec<Selection> = {
            let buf = self.buffer.read();
            new_byte_ranges
                .into_iter()
                .map(|(_, a_off, act_off)| {
                    let (al, ac) = buf.offset_to_position(a_off);
                    let (cl, cc) = buf.offset_to_position(act_off);
                    Selection::new(Position::new(al, ac), Position::new(cl, cc))
                })
                .collect()
        };
        self.cursor_state.selections = new_sels;
        true
    }

    /// `workbench.action.editor.nextChange` / `previousChange` (`Alt+F3` / `Shift+Alt+F3`): jump
    /// to the first line of the next or previous contiguous Git gutter change hunk, wrapping.
    pub fn goto_git_change(&mut self, forward: bool) -> bool {
        if self.git_diff_lines.is_empty() {
            return false;
        }
        let mut hunk_starts: Vec<usize> = Vec::new();
        let mut prev_line: Option<usize> = None;
        for &line in self.git_diff_lines.keys() {
            if prev_line.is_none_or(|p| line > p + 1) {
                hunk_starts.push(line);
            }
            prev_line = Some(line);
        }
        if hunk_starts.is_empty() {
            return false;
        }
        let cur_line = self.primary_position().line;
        let target = if forward {
            hunk_starts
                .iter()
                .copied()
                .find(|&l| l > cur_line)
                .unwrap_or(hunk_starts[0])
        } else {
            hunk_starts
                .iter()
                .rev()
                .copied()
                .find(|&l| l < cur_line)
                .unwrap_or(hunk_starts[hunk_starts.len() - 1])
        };
        self.jump_to_position_and_unfold(Position::new(target, 0));
        true
    }

    /// Replace `start_byte..end_byte` as a single undoable edit and move the primary cursor to
    /// the end of the inserted text.
    pub fn replace_byte_range(
        &mut self,
        start_byte: usize,
        end_byte: usize,
        replacement: &str,
    ) -> bool {
        if self.is_read_only || start_byte > end_byte {
            return false;
        }
        self.preferred_visual_col = None;
        self.auto_closed_offsets.clear();
        self.undo_stack.push_undo_stop();
        let end_after = start_byte + replacement.len();
        if !self.apply_offset_edits(vec![(start_byte, end_byte, replacement.to_string())]) {
            return false;
        }
        let (line, col) = self.buffer.read().offset_to_position(end_after);
        self.cursor_state.clear_secondary_cursors();
        *self.cursor_state.primary_mut() = Selection::cursor(Position::new(line, col));
        true
    }

    /// Smallest syntactic range strictly containing `selection`: word, bracket contents,
    /// brackets, line, then the whole document.
    fn expanded_selection(&self, selection: &Selection) -> Selection {
        let start = selection.start();
        let end = selection.end();
        let (word_start, word_end) = self.word_range_at(start);
        let buf = self.buffer.read();
        let text = buf.to_string();
        let from = buf.position_to_offset(start.line, start.column);
        let to = buf.position_to_offset(end.line, end.column);
        let mut candidates: Vec<(usize, usize)> = vec![(
            buf.position_to_offset(word_start.line, word_start.column),
            buf.position_to_offset(word_end.line, word_end.column),
        )];
        let mut probe = (from, to);
        while let Some((open, close)) = enclosing_brackets(&text, probe.0, probe.1) {
            candidates.push((open + 1, close));
            candidates.push((open, close + 1));
            if candidates.len() > 8 {
                break;
            }
            probe = (open, close + 1);
        }
        if let (Some((line_start, _)), Some((last_start, _))) =
            (buf.get_line_offsets(start.line), buf.get_line_offsets(end.line))
        {
            let last_len = buf.get_line_content(end.line).unwrap_or_default().len();
            candidates.push((line_start, last_start + last_len));
        }
        candidates.push((0, text.len()));

        let best = candidates
            .into_iter()
            .filter(|&(a, b)| a <= from && b >= to && (b - a) > (to - from))
            .min_by_key(|&(a, b)| b - a);
        match best {
            Some((a, b)) => {
                let (start_line, start_col) = buf.offset_to_position(a);
                let (end_line, end_col) = buf.offset_to_position(b);
                Selection::new(
                    Position::new(start_line, start_col),
                    Position::new(end_line, end_col),
                )
            }
            None => selection.clone(),
        }
    }

    /// `editor.action.smartSelect.expand`.
    pub fn expand_selection(&mut self) -> bool {
        let before = self.cursor_state.selections.clone();
        let after: Vec<Selection> = before.iter().map(|s| self.expanded_selection(s)).collect();
        if after == before {
            return false;
        }
        self.push_selection_history(before.clone());
        self.expand_history.push((before, after.clone()));
        self.cursor_state.selections = after;
        true
    }

    /// `editor.action.smartSelect.shrink`: undo the last expansion, if the selection is still it.
    pub fn shrink_selection(&mut self) -> bool {
        match self.expand_history.pop() {
            Some((before, after)) if after == self.cursor_state.selections => {
                self.cursor_state.selections = before;
                true
            }
            _ => {
                self.expand_history.clear();
                false
            }
        }
    }

    /// `cursorUndo` (Ctrl+U): return to the previous selections without touching the text.
    pub fn cursor_undo(&mut self) -> bool {
        let current = self.cursor_state.selections.clone();
        while let Some(previous) = self.selection_history.pop() {
            if previous == current {
                continue;
            }
            if self.selection_redo_history.len() >= MAX_SELECTION_HISTORY {
                self.selection_redo_history.remove(0);
            }
            self.selection_redo_history.push(current);
            let buf = self.buffer.read();
            self.cursor_state.selections = previous
                .iter()
                .map(|sel| clamp_selection_to_buffer(&buf, sel))
                .collect();
            return true;
        }
        false
    }

    /// `cursorRedo`: move forward in selection history undone by `cursorUndo`.
    pub fn cursor_redo(&mut self) -> bool {
        let current = self.cursor_state.selections.clone();
        while let Some(next_sels) = self.selection_redo_history.pop() {
            if next_sels == current {
                continue;
            }
            if self.selection_history.len() >= MAX_SELECTION_HISTORY {
                self.selection_history.remove(0);
            }
            self.selection_history.push(current);
            let buf = self.buffer.read();
            self.cursor_state.selections = next_sels
                .iter()
                .map(|sel| clamp_selection_to_buffer(&buf, sel))
                .collect();
            return true;
        }
        false
    }

    /// Rectangular selection between two corners (Shift+Alt+drag), aligned by visual display columns.
    pub fn select_column(&mut self, anchor: Position, target: Position) {
        let (anchor_vis, target_vis) = {
            let buf = self.buffer.read();
            let a_line = buf.get_line_content(anchor.line).unwrap_or_default();
            let t_line = buf.get_line_content(target.line).unwrap_or_default();
            (
                utf16_col_to_display_col(&a_line, anchor.column),
                utf16_col_to_display_col(&t_line, target.column),
            )
        };
        self.select_column_visual(anchor.line, anchor_vis, target.line, target_vis);
    }

    /// Rectangular/box selection using visual display columns (`Ctrl+Shift+Alt+Arrows` & Shift+Alt+drag).
    pub fn select_column_visual(
        &mut self,
        anchor_line: usize,
        anchor_vis_col: usize,
        focus_line: usize,
        focus_vis_col: usize,
    ) {
        let selections: Vec<Selection> = {
            let buf = self.buffer.read();
            let max_line = buf.line_count().saturating_sub(1);
            let a_line = anchor_line.min(max_line);
            let f_line = focus_line.min(max_line);
            let first = a_line.min(f_line);
            let last = a_line.max(f_line);
            let mut selections: Vec<Selection> = (first..=last)
                .map(|line| {
                    let content = buf.get_line_content(line).unwrap_or_default();
                    let a_col = display_col_to_utf16_col(&content, anchor_vis_col);
                    let f_col = display_col_to_utf16_col(&content, focus_vis_col);
                    Selection::new(Position::new(line, a_col), Position::new(line, f_col))
                })
                .collect();
            // The focus row stays the primary cursor (selections[0]).
            if f_line >= a_line {
                selections.reverse();
            }
            selections
        };
        if !selections.is_empty() {
            self.column_select_anchor = Some((anchor_line, anchor_vis_col));
            self.column_select_focus = Some((focus_line, focus_vis_col));
            self.cursor_state.selections = selections;
        }
    }

    /// Incremental visual-column box selection step (`Ctrl+Shift+Alt+Arrows` / PageUp / PageDown).
    pub fn column_select_move(&mut self, delta_line: isize, delta_vis_col: isize) {
        self.preferred_visual_col = None;
        self.auto_closed_offsets.clear();
        self.undo_stack.push_undo_stop();

        let (anchor, focus) = {
            let buf = self.buffer.read();
            let max_line = buf.line_count().saturating_sub(1);
            let (a_line, a_col) = self.column_select_anchor.unwrap_or_else(|| {
                let p = self.cursor_state.primary().anchor;
                let lc = buf.get_line_content(p.line).unwrap_or_default();
                (p.line, utf16_col_to_display_col(&lc, p.column))
            });
            let (f_line, f_col) = self.column_select_focus.unwrap_or_else(|| {
                let p = self.cursor_state.primary().active;
                let lc = buf.get_line_content(p.line).unwrap_or_default();
                (p.line, utf16_col_to_display_col(&lc, p.column))
            });
            let next_line = (f_line as isize + delta_line)
                .clamp(0, max_line as isize) as usize;
            let next_col = (f_col as isize + delta_vis_col).max(0) as usize;
            ((a_line.min(max_line), a_col), (next_line, next_col))
        };
        self.select_column_visual(anchor.0, anchor.1, focus.0, focus.1);
        self.ensure_line_visible(focus.0);
    }

    pub fn column_select_up(&mut self) {
        self.column_select_move(-1, 0);
    }

    pub fn column_select_down(&mut self) {
        self.column_select_move(1, 0);
    }

    pub fn column_select_left(&mut self) {
        self.column_select_move(0, -1);
    }

    pub fn column_select_right(&mut self) {
        self.column_select_move(0, 1);
    }

    pub fn column_select_page_up(&mut self) {
        let step = self.viewport_page_lines() as isize;
        self.column_select_move(-step, 0);
    }

    pub fn column_select_page_down(&mut self) {
        let step = self.viewport_page_lines() as isize;
        self.column_select_move(step, 0);
    }

    // --- Word & CamelCase/Subword Classification, Navigation & Deletion ---

    pub(super) fn classify_word_char(&self, c: char) -> u8 {
        if c.is_whitespace() {
            0 // whitespace
        } else if self.word_separators.contains(c) {
            1 // separator / punctuation
        } else {
            2 // word
        }
    }

    fn prev_word_position_in_buf(&self, buf: &PieceTable, pos: Position) -> Position {
        let Some(line) = buf.get_line_content(pos.line) else {
            return pos;
        };
        let byte_col = utf16_col_to_byte_offset(&line, pos.column).min(line.len());
        if byte_col == 0 {
            if pos.line > 0 {
                let prev_line = pos.line - 1;
                let prev_len = buf
                    .get_line_content(prev_line)
                    .map_or(0, |l| l.chars().map(char::len_utf16).sum());
                return Position::new(prev_line, prev_len);
            }
            return pos;
        }
        let chars: Vec<(usize, char)> = line[..byte_col].char_indices().collect();
        let mut idx = chars.len();
        // Skip trailing whitespace
        while idx > 0 && self.classify_word_char(chars[idx - 1].1) == 0 {
            idx -= 1;
        }
        if idx == 0 {
            return Position::new(pos.line, 0);
        }
        let target_class = self.classify_word_char(chars[idx - 1].1);
        while idx > 0 && self.classify_word_char(chars[idx - 1].1) == target_class {
            idx -= 1;
        }
        let target_byte = chars.get(idx).map_or(0, |&(b, _)| b);
        Position::new(pos.line, byte_offset_to_utf16_col(&line, target_byte))
    }

    fn next_word_position_in_buf(&self, buf: &PieceTable, pos: Position) -> Position {
        let Some(line) = buf.get_line_content(pos.line) else {
            return pos;
        };
        let byte_col = utf16_col_to_byte_offset(&line, pos.column).min(line.len());
        if byte_col >= line.len() {
            if pos.line + 1 < buf.line_count() {
                return Position::new(pos.line + 1, 0);
            }
            return pos;
        }
        let chars: Vec<(usize, char)> = line[byte_col..]
            .char_indices()
            .map(|(i, c)| (byte_col + i, c))
            .collect();
        let mut idx = 0usize;
        // Skip leading whitespace
        while idx < chars.len() && self.classify_word_char(chars[idx].1) == 0 {
            idx += 1;
        }
        if idx >= chars.len() {
            return Position::new(pos.line, byte_offset_to_utf16_col(&line, line.len()));
        }
        let target_class = self.classify_word_char(chars[idx].1);
        while idx < chars.len() && self.classify_word_char(chars[idx].1) == target_class {
            idx += 1;
        }
        let target_byte = chars.get(idx).map_or(line.len(), |&(b, _)| b);
        Position::new(pos.line, byte_offset_to_utf16_col(&line, target_byte))
    }

    /// `cursorWordLeft` / `cursorWordLeftSelect` (`Ctrl+Left` / `Ctrl+Shift+Left`).
    pub fn move_cursor_word_left(&mut self, select: bool) {
        self.preferred_visual_col = None;
        self.auto_closed_offsets.clear();
        self.column_select_anchor = None;
        self.column_select_focus = None;
        self.undo_stack.push_undo_stop();
        let targets: Vec<Position> = {
            let buf = self.buffer.read();
            self.cursor_state
                .selections
                .iter()
                .map(|sel| self.prev_word_position_in_buf(&buf, sel.active))
                .collect()
        };
        for (sel, target) in self.cursor_state.selections.iter_mut().zip(targets) {
            if select {
                sel.active = target;
            } else {
                *sel = Selection::cursor(target);
            }
        }
        self.cursor_state.normalize_and_merge();
    }

    /// `cursorWordRight` / `cursorWordRightSelect` (`Ctrl+Right` / `Ctrl+Shift+Right`).
    pub fn move_cursor_word_right(&mut self, select: bool) {
        self.preferred_visual_col = None;
        self.auto_closed_offsets.clear();
        self.column_select_anchor = None;
        self.column_select_focus = None;
        self.undo_stack.push_undo_stop();
        let targets: Vec<Position> = {
            let buf = self.buffer.read();
            self.cursor_state
                .selections
                .iter()
                .map(|sel| self.next_word_position_in_buf(&buf, sel.active))
                .collect()
        };
        for (sel, target) in self.cursor_state.selections.iter_mut().zip(targets) {
            if select {
                sel.active = target;
            } else {
                *sel = Selection::cursor(target);
            }
        }
        self.cursor_state.normalize_and_merge();
    }

    /// `deleteWordLeft` (`Ctrl+Backspace`) — multi-cursor safe.
    pub fn delete_word_left(&mut self) -> bool {
        if self.is_read_only {
            return false;
        }
        self.preferred_visual_col = None;
        self.auto_closed_offsets.clear();
        self.undo_stack.push_undo_stop();
        self.cursor_state.normalize_and_merge();

        let entries: Vec<(usize, usize, usize, String, bool)> = {
            let buf = self.buffer.read();
            self.cursor_state
                .selections
                .iter()
                .enumerate()
                .map(|(idx, sel)| {
                    if !sel.is_empty() {
                        let s = sel.start();
                        let e = sel.end();
                        let so = buf.position_to_offset(s.line, s.column);
                        let eo = buf.position_to_offset(e.line, e.column);
                        (idx, so.min(eo), so.max(eo), String::new(), eo != so)
                    } else {
                        let cur_off = buf.position_to_offset(sel.active.line, sel.active.column);
                        let prev_pos = self.prev_word_position_in_buf(&buf, sel.active);
                        let prev_off = buf.position_to_offset(prev_pos.line, prev_pos.column);
                        (idx, prev_off, cur_off, String::new(), cur_off > prev_off)
                    }
                })
                .collect()
        };
        self.apply_cursor_edits(entries)
    }

    /// `deleteWordRight` (`Ctrl+Delete`) — multi-cursor safe.
    pub fn delete_word_right(&mut self) -> bool {
        if self.is_read_only {
            return false;
        }
        self.preferred_visual_col = None;
        self.auto_closed_offsets.clear();
        self.undo_stack.push_undo_stop();
        self.cursor_state.normalize_and_merge();

        let entries: Vec<(usize, usize, usize, String, bool)> = {
            let buf = self.buffer.read();
            self.cursor_state
                .selections
                .iter()
                .enumerate()
                .map(|(idx, sel)| {
                    if !sel.is_empty() {
                        let s = sel.start();
                        let e = sel.end();
                        let so = buf.position_to_offset(s.line, s.column);
                        let eo = buf.position_to_offset(e.line, e.column);
                        (idx, so.min(eo), so.max(eo), String::new(), eo != so)
                    } else {
                        let cur_off = buf.position_to_offset(sel.active.line, sel.active.column);
                        let next_pos = self.next_word_position_in_buf(&buf, sel.active);
                        let next_off = buf.position_to_offset(next_pos.line, next_pos.column);
                        (idx, cur_off, next_off, String::new(), next_off > cur_off)
                    }
                })
                .collect()
        };
        self.apply_cursor_edits(entries)
    }

    /// Compute CamelCase / snake_case subword boundary byte offsets within `line`.
    fn subword_boundaries_in_line(&self, line: &str) -> Vec<usize> {
        let chars: Vec<(usize, char)> = line.char_indices().collect();
        let mut bounds = vec![0usize];
        if chars.is_empty() {
            return bounds;
        }

        let is_sep_or_ws = |c: char| c.is_whitespace() || self.word_separators.contains(c);
        for i in 1..chars.len() {
            let prev = chars[i - 1].1;
            let cur = chars[i].1;
            let next = chars.get(i + 1).map(|&(_, c)| c);

            let prev_cls = self.classify_word_char(prev);
            let cur_cls = self.classify_word_char(cur);

            let is_boundary = if prev_cls != cur_cls {
                true
            } else if !is_sep_or_ws(cur) {
                // Underscore boundaries (`snake_case`)
                (prev == '_' && cur != '_')
                    || (prev != '_' && cur == '_')
                    // lower/digit -> Upper (`camelCase`, `v2Beta`)
                    || ((prev.is_lowercase() || prev.is_numeric()) && cur.is_uppercase())
                    // ACRONYM + Word (`XMLHttp` -> split before `H`)
                    || (prev.is_uppercase()
                        && cur.is_uppercase()
                        && next.is_some_and(char::is_lowercase))
                    // letters <-> digits (`foo123`, `123bar`)
                    || (prev.is_alphabetic() && cur.is_numeric())
                    || (prev.is_numeric() && cur.is_alphabetic())
            } else {
                false
            };

            if is_boundary {
                bounds.push(chars[i].0);
            }
        }
        bounds.push(line.len());
        bounds.dedup();
        bounds
    }

    fn prev_word_part_position_in_buf(&self, buf: &PieceTable, pos: Position) -> Position {
        let Some(line) = buf.get_line_content(pos.line) else {
            return pos;
        };
        let byte_col = utf16_col_to_byte_offset(&line, pos.column).min(line.len());
        if byte_col == 0 {
            if pos.line > 0 {
                let prev_line = pos.line - 1;
                let prev_len = buf
                    .get_line_content(prev_line)
                    .map_or(0, |l| l.chars().map(char::len_utf16).sum());
                return Position::new(prev_line, prev_len);
            }
            return pos;
        }
        let bounds = self.subword_boundaries_in_line(&line);
        // Find rightmost boundary strictly less than `byte_col`, skipping whitespace/underscore-only spans
        let mut idx = bounds.partition_point(|&b| b < byte_col);
        while idx > 0 {
            idx -= 1;
            let seg = &line[bounds[idx]..byte_col];
            if !seg.chars().all(|c| c.is_whitespace() || c == '_') {
                return Position::new(pos.line, byte_offset_to_utf16_col(&line, bounds[idx]));
            }
        }
        Position::new(pos.line, 0)
    }

    fn next_word_part_position_in_buf(&self, buf: &PieceTable, pos: Position) -> Position {
        let Some(line) = buf.get_line_content(pos.line) else {
            return pos;
        };
        let byte_col = utf16_col_to_byte_offset(&line, pos.column).min(line.len());
        if byte_col >= line.len() {
            if pos.line + 1 < buf.line_count() {
                return Position::new(pos.line + 1, 0);
            }
            return pos;
        }
        let bounds = self.subword_boundaries_in_line(&line);
        let mut idx = bounds.partition_point(|&b| b <= byte_col);
        while idx < bounds.len() {
            let target = bounds[idx];
            let seg = &line[byte_col..target];
            if !seg.chars().all(|c| c.is_whitespace() || c == '_') {
                return Position::new(pos.line, byte_offset_to_utf16_col(&line, target));
            }
            idx += 1;
        }
        Position::new(pos.line, byte_offset_to_utf16_col(&line, line.len()))
    }

    /// `cursorWordPartLeft` (CamelCase / snake_case subword left).
    pub fn move_cursor_word_part_left(&mut self, select: bool) {
        self.preferred_visual_col = None;
        self.auto_closed_offsets.clear();
        self.column_select_anchor = None;
        self.column_select_focus = None;
        self.undo_stack.push_undo_stop();
        let targets: Vec<Position> = {
            let buf = self.buffer.read();
            self.cursor_state
                .selections
                .iter()
                .map(|sel| self.prev_word_part_position_in_buf(&buf, sel.active))
                .collect()
        };
        for (sel, target) in self.cursor_state.selections.iter_mut().zip(targets) {
            if select {
                sel.active = target;
            } else {
                *sel = Selection::cursor(target);
            }
        }
        self.cursor_state.normalize_and_merge();
    }

    /// `cursorWordPartRight` (CamelCase / snake_case subword right).
    pub fn move_cursor_word_part_right(&mut self, select: bool) {
        self.preferred_visual_col = None;
        self.auto_closed_offsets.clear();
        self.column_select_anchor = None;
        self.column_select_focus = None;
        self.undo_stack.push_undo_stop();
        let targets: Vec<Position> = {
            let buf = self.buffer.read();
            self.cursor_state
                .selections
                .iter()
                .map(|sel| self.next_word_part_position_in_buf(&buf, sel.active))
                .collect()
        };
        for (sel, target) in self.cursor_state.selections.iter_mut().zip(targets) {
            if select {
                sel.active = target;
            } else {
                *sel = Selection::cursor(target);
            }
        }
        self.cursor_state.normalize_and_merge();
    }

    /// `deleteWordPartLeft` (CamelCase / snake_case subword delete left).
    pub fn delete_word_part_left(&mut self) -> bool {
        if self.is_read_only {
            return false;
        }
        self.preferred_visual_col = None;
        self.auto_closed_offsets.clear();
        self.undo_stack.push_undo_stop();
        self.cursor_state.normalize_and_merge();
        let entries: Vec<(usize, usize, usize, String, bool)> = {
            let buf = self.buffer.read();
            self.cursor_state
                .selections
                .iter()
                .enumerate()
                .map(|(idx, sel)| {
                    if !sel.is_empty() {
                        let s = sel.start();
                        let e = sel.end();
                        let so = buf.position_to_offset(s.line, s.column);
                        let eo = buf.position_to_offset(e.line, e.column);
                        (idx, so.min(eo), so.max(eo), String::new(), eo != so)
                    } else {
                        let cur_off = buf.position_to_offset(sel.active.line, sel.active.column);
                        let prev_pos = self.prev_word_part_position_in_buf(&buf, sel.active);
                        let prev_off = buf.position_to_offset(prev_pos.line, prev_pos.column);
                        (idx, prev_off, cur_off, String::new(), cur_off > prev_off)
                    }
                })
                .collect()
        };
        self.apply_cursor_edits(entries)
    }

    /// `deleteWordPartRight` (CamelCase / snake_case subword delete right).
    pub fn delete_word_part_right(&mut self) -> bool {
        if self.is_read_only {
            return false;
        }
        self.preferred_visual_col = None;
        self.auto_closed_offsets.clear();
        self.undo_stack.push_undo_stop();
        self.cursor_state.normalize_and_merge();
        let entries: Vec<(usize, usize, usize, String, bool)> = {
            let buf = self.buffer.read();
            self.cursor_state
                .selections
                .iter()
                .enumerate()
                .map(|(idx, sel)| {
                    if !sel.is_empty() {
                        let s = sel.start();
                        let e = sel.end();
                        let so = buf.position_to_offset(s.line, s.column);
                        let eo = buf.position_to_offset(e.line, e.column);
                        (idx, so.min(eo), so.max(eo), String::new(), eo != so)
                    } else {
                        let cur_off = buf.position_to_offset(sel.active.line, sel.active.column);
                        let next_pos = self.next_word_part_position_in_buf(&buf, sel.active);
                        let next_off = buf.position_to_offset(next_pos.line, next_pos.column);
                        (idx, cur_off, next_off, String::new(), next_off > cur_off)
                    }
                })
                .collect()
        };
        self.apply_cursor_edits(entries)
    }

    // --- Page, Document, Scroll, Line, Bracket, Drag-Drop & Transform Commands ---

    pub(super) fn viewport_page_lines(&self) -> usize {
        let cached = self.last_render_bounds.lock().clone();
        match cached {
            Some((bounds, font))
                if bounds.is_finite_positive()
                    && font.line_height.is_finite()
                    && font.line_height > 0.0 =>
            {
                ((bounds.height() / font.line_height).floor() as usize).max(1)
            }
            _ => 20,
        }
    }

    /// `cursorPageUp` / `cursorPageUpSelect`.
    pub fn move_cursor_page_up(&mut self, select: bool) {
        self.auto_closed_offsets.clear();
        self.column_select_anchor = None;
        self.column_select_focus = None;
        self.undo_stack.push_undo_stop();
        let page = self.viewport_page_lines();
        {
            let buf = self.buffer.read();
            let primary_pos = self.cursor_state.primary().active;
            let desired_vis_col = *self.preferred_visual_col.get_or_insert_with(|| {
                let line = buf.get_line_content(primary_pos.line).unwrap_or_default();
                utf16_col_to_display_col(&line, primary_pos.column)
            });
            for (idx, sel) in self.cursor_state.selections.iter_mut().enumerate() {
                let mut cur_line = sel.active.line;
                let cur_content = buf.get_line_content(cur_line).unwrap_or_default();
                let vis_col = if idx == 0 {
                    desired_vis_col
                } else {
                    utf16_col_to_display_col(&cur_content, sel.active.column)
                };
                for _ in 0..page {
                    if let Some(prev) = self.folding_model.prev_visible_line(cur_line) {
                        cur_line = prev;
                    } else {
                        break;
                    }
                }
                let content = buf.get_line_content(cur_line).unwrap_or_default();
                let target = Position::new(cur_line, display_col_to_utf16_col(&content, vis_col));
                if select {
                    sel.active = target;
                } else {
                    *sel = Selection::cursor(target);
                }
            }
        }
        self.cursor_state.normalize_and_merge();
        self.scroll_viewport_lines(-(page as f32));
        let line = self.primary_position().line;
        self.ensure_line_visible(line);
    }

    /// `cursorPageDown` / `cursorPageDownSelect`.
    pub fn move_cursor_page_down(&mut self, select: bool) {
        self.auto_closed_offsets.clear();
        self.column_select_anchor = None;
        self.column_select_focus = None;
        self.undo_stack.push_undo_stop();
        let page = self.viewport_page_lines();
        {
            let buf = self.buffer.read();
            let line_count = buf.line_count();
            let primary_pos = self.cursor_state.primary().active;
            let desired_vis_col = *self.preferred_visual_col.get_or_insert_with(|| {
                let line = buf.get_line_content(primary_pos.line).unwrap_or_default();
                utf16_col_to_display_col(&line, primary_pos.column)
            });
            for (idx, sel) in self.cursor_state.selections.iter_mut().enumerate() {
                let mut cur_line = sel.active.line;
                let cur_content = buf.get_line_content(cur_line).unwrap_or_default();
                let vis_col = if idx == 0 {
                    desired_vis_col
                } else {
                    utf16_col_to_display_col(&cur_content, sel.active.column)
                };
                for _ in 0..page {
                    if let Some(next) = self.folding_model.next_visible_line(cur_line, line_count) {
                        cur_line = next;
                    } else {
                        break;
                    }
                }
                let content = buf.get_line_content(cur_line).unwrap_or_default();
                let target = Position::new(cur_line, display_col_to_utf16_col(&content, vis_col));
                if select {
                    sel.active = target;
                } else {
                    *sel = Selection::cursor(target);
                }
            }
        }
        self.cursor_state.normalize_and_merge();
        self.scroll_viewport_lines(page as f32);
        let line = self.primary_position().line;
        self.ensure_line_visible(line);
    }

    /// `cursorTop` (`Ctrl+Home` / `Ctrl+Shift+Home`).
    pub fn move_cursor_document_start(&mut self, select: bool) {
        self.preferred_visual_col = None;
        self.auto_closed_offsets.clear();
        self.column_select_anchor = None;
        self.column_select_focus = None;
        self.undo_stack.push_undo_stop();
        let target = Position::new(0, 0);
        if select {
            let anchor = self.cursor_state.primary().anchor;
            self.cursor_state.clear_secondary_cursors();
            *self.cursor_state.primary_mut() = Selection::new(anchor, target);
        } else {
            self.cursor_state.clear_secondary_cursors();
            self.cursor_state.set_primary(target);
        }
        self.ensure_line_visible(0);
    }

    /// `cursorBottom` (`Ctrl+End` / `Ctrl+Shift+End`).
    pub fn move_cursor_document_end(&mut self, select: bool) {
        self.preferred_visual_col = None;
        self.auto_closed_offsets.clear();
        self.column_select_anchor = None;
        self.column_select_focus = None;
        self.undo_stack.push_undo_stop();
        let target = {
            let buf = self.buffer.read();
            let last_line = buf.line_count().saturating_sub(1);
            let last_col = buf
                .get_line_content(last_line)
                .map_or(0, |l| l.chars().map(char::len_utf16).sum());
            Position::new(last_line, last_col)
        };
        if select {
            let anchor = self.cursor_state.primary().anchor;
            self.cursor_state.clear_secondary_cursors();
            *self.cursor_state.primary_mut() = Selection::new(anchor, target);
        } else {
            self.cursor_state.clear_secondary_cursors();
            self.cursor_state.set_primary(target);
        }
        self.ensure_line_visible(target.line);
    }

    /// Scroll viewport vertically by `delta_lines` (`Ctrl+Up` / `Ctrl+Down`) without moving cursor.
    pub fn scroll_viewport_lines(&mut self, delta_lines: f32) {
        if !delta_lines.is_finite() {
            return;
        }
        let base = if self.scroll_top.is_finite() {
            self.scroll_top
        } else {
            0.0
        };
        self.scroll_target = None;
        self.scroll_top = (base + delta_lines).max(0.0);
        self.clamp_scroll_top();
    }

    /// `expandLineSelection` (`Ctrl+L`) — multi-cursor line selection with progressive extension.
    pub fn select_line(&mut self) {
        self.preferred_visual_col = None;
        self.auto_closed_offsets.clear();
        self.undo_stack.push_undo_stop();
        {
            let buf = self.buffer.read();
            let line_count = buf.line_count().max(1);
            let last_line_idx = line_count - 1;
            for sel in &mut self.cursor_state.selections {
                let start = sel.start();
                let end = sel.end();
                let next_end_line = if start.column == 0 && end.column == 0 && end.line > start.line
                {
                    end.line
                } else if end.line > start.line && end.column == 0 {
                    end.line - 1
                } else {
                    end.line
                };
                let new_anchor = Position::new(start.line, 0);
                let new_active = if next_end_line < last_line_idx {
                    Position::new(next_end_line + 1, 0)
                } else {
                    let end_col = buf
                        .get_line_content(last_line_idx)
                        .map_or(0, |l| l.chars().map(char::len_utf16).sum());
                    Position::new(last_line_idx, end_col)
                };
                *sel = Selection::new(new_anchor, new_active);
            }
        }
        self.cursor_state.normalize_and_merge();
    }

    /// `editor.action.insertLineAfter` (`Ctrl+Enter`) — multi-cursor, EOL & indent aware.
    pub fn insert_line_below(&mut self) -> bool {
        if self.is_read_only {
            return false;
        }
        self.preferred_visual_col = None;
        self.auto_closed_offsets.clear();
        self.undo_stack.push_undo_stop();
        self.cursor_state.normalize_and_merge();

        let eol = self.end_of_line().as_str();
        let entries: Vec<(usize, usize, usize, String, bool)> = {
            let buf = self.buffer.read();
            self.cursor_state
                .selections
                .iter()
                .enumerate()
                .map(|(idx, sel)| {
                    let line_idx = sel.active.line;
                    let content = buf.get_line_content(line_idx).unwrap_or_default();
                    let indent: String = content
                        .chars()
                        .take_while(|c| *c == ' ' || *c == '\t')
                        .collect();
                    let line_end_off = buf
                        .get_line_offsets(line_idx)
                        .map_or(buf.len(), |(s, _)| s + content.len());
                    (idx, line_end_off, line_end_off, format!("{eol}{indent}"), true)
                })
                .collect()
        };
        self.apply_cursor_edits(entries)
    }

    /// `editor.action.insertLineBefore` (`Ctrl+Shift+Enter`) — multi-cursor, EOL & indent aware.
    pub fn insert_line_above(&mut self) -> bool {
        if self.is_read_only {
            return false;
        }
        self.preferred_visual_col = None;
        self.auto_closed_offsets.clear();
        self.undo_stack.push_undo_stop();
        self.cursor_state.normalize_and_merge();

        let eol = self.end_of_line().as_str();
        let eol_len = eol.len();
        let entries_and_back: Vec<(usize, usize, usize, String, usize)> = {
            let buf = self.buffer.read();
            self.cursor_state
                .selections
                .iter()
                .enumerate()
                .map(|(idx, sel)| {
                    let line_idx = sel.active.line;
                    let content = buf.get_line_content(line_idx).unwrap_or_default();
                    let indent: String = content
                        .chars()
                        .take_while(|c| *c == ' ' || *c == '\t')
                        .collect();
                    let line_start_off = buf.get_line_offsets(line_idx).map_or(0, |(s, _)| s);
                    // Insert `{indent}{eol}` at line start, then place cursor right before `{eol}`!
                    (
                        idx,
                        line_start_off,
                        line_start_off,
                        format!("{indent}{eol}"),
                        eol_len,
                    )
                })
                .collect()
        };
        let entries: Vec<(usize, usize, usize, String, bool)> = entries_and_back
            .iter()
            .map(|(idx, s, e, txt, _)| (*idx, *s, *e, txt.clone(), true))
            .collect();
        if !self.apply_cursor_edits(entries) {
            return false;
        }
        // Step each cursor back past the inserted EOL so it sits on the newly opened line above.
        {
            let buf = self.buffer.read();
            for sel in &mut self.cursor_state.selections {
                let off = buf.position_to_offset(sel.active.line, sel.active.column);
                let target_off = off.saturating_sub(eol_len);
                let (l, c) = buf.offset_to_position(target_off);
                *sel = Selection::cursor(Position::new(l, c));
            }
        }
        self.cursor_state.normalize_and_merge();
        true
    }

    /// `editor.action.jumpToBracket` (`Ctrl+Shift+\`).
    pub fn jump_to_matching_bracket(&mut self) -> bool {
        let Some((_, partner)) = self.matching_bracket_pair() else {
            return false;
        };
        self.undo_stack.push_undo_stop();
        self.jump_to_position_and_unfold(partner);
        true
    }

    /// Move (or copy when `copy == true`) the primary selection to `target` atomically.
    pub fn drag_drop_selection(&mut self, target: Position, copy: bool) -> bool {
        if self.is_read_only {
            return false;
        }
        let primary = self.cursor_state.primary().clone();
        if primary.is_empty() {
            return false;
        }
        let src_start = primary.start();
        let src_end = primary.end();
        if !copy && target >= src_start && target <= src_end {
            return false;
        }

        let (s_off, e_off, target_off, payload) = {
            let buf = self.buffer.read();
            let so = buf.position_to_offset(src_start.line, src_start.column);
            let eo = buf.position_to_offset(src_end.line, src_end.column);
            let to = buf.position_to_offset(target.line, target.column);
            if eo <= so {
                return false;
            }
            (so, eo, to, buf.get_range(so, eo))
        };

        self.undo_stack.push_undo_stop();
        let edits = if copy {
            vec![(target_off, target_off, payload.clone())]
        } else {
            vec![
                (s_off, e_off, String::new()),
                (target_off, target_off, payload.clone()),
            ]
        };

        if !self.apply_offset_edits(edits) {
            return false;
        }

        let new_start_off = if !copy && target_off > e_off {
            target_off - (e_off - s_off)
        } else {
            target_off
        };
        let new_end_off = new_start_off + payload.len();
        let (ns, ne) = {
            let buf = self.buffer.read();
            let (sl, sc) = buf.offset_to_position(new_start_off.min(buf.len()));
            let (el, ec) = buf.offset_to_position(new_end_off.min(buf.len()));
            (Position::new(sl, sc), Position::new(el, ec))
        };
        self.cursor_state.clear_secondary_cursors();
        *self.cursor_state.primary_mut() = Selection::new(ns, ne);
        true
    }

    /// Queue a format-selection request for the current primary selection (or current line)
    /// and emit `editor.action.formatSelection` through `EditorAction::ExecuteCommand`.
    pub fn request_format_selection(&mut self) -> bool {
        let primary = self.cursor_state.primary();
        let range = if !primary.is_empty() {
            primary.to_range()
        } else {
            let line = primary.active.line;
            let end_col = self
                .buffer
                .read()
                .get_line_content(line)
                .map_or(0, |l| l.chars().map(char::len_utf16).sum());
            Range::new(Position::new(line, 0), Position::new(line, end_col))
        };
        self.pending_format_selection = Some(range);
        self.last_action = Some(EditorAction::ExecuteCommand(
            "editor.action.formatSelection".to_string(),
        ));
        true
    }

    pub(super) fn maybe_trigger_format_on_type(&mut self, ch: char) {
        if self.format_on_type_enabled && self.format_on_type_trigger_chars.contains(&ch) {
            self.pending_format_on_type = Some((self.primary_position(), ch));
            self.last_action = Some(EditorAction::ExecuteCommand(
                "editor.action.formatOnType".to_string(),
            ));
        }
    }

    /// `editor.action.trimTrailingWhitespace` — strip trailing spaces/tabs from every line.
    pub fn trim_trailing_whitespace(&mut self) -> bool {
        if self.is_read_only {
            return false;
        }
        let orig_sels = self.cursor_state.selections.clone();
        let edits: Vec<(usize, usize, String)> = {
            let buf = self.buffer.read();
            let mut out = Vec::new();
            for l in 0..buf.line_count() {
                let Some((ls, _)) = buf.get_line_offsets(l) else {
                    continue;
                };
                let Some(content) = buf.get_line_content(l) else {
                    continue;
                };
                let trimmed_len = content.trim_end_matches([' ', '\t']).len();
                if trimmed_len < content.len() {
                    out.push((ls + trimmed_len, ls + content.len(), String::new()));
                }
            }
            out
        };
        if edits.is_empty() || !self.apply_offset_edits(edits) {
            return false;
        }
        let clamped: Vec<Selection> = {
            let buf = self.buffer.read();
            orig_sels
                .iter()
                .map(|s| clamp_selection_to_buffer(&buf, s))
                .collect()
        };
        self.cursor_state.selections = clamped;
        self.cursor_state.normalize_and_merge();
        true
    }

    /// `files.insertFinalNewline` — ensure non-empty buffers end with the document's EOL.
    pub fn insert_final_newline(&mut self) -> bool {
        if self.is_read_only {
            return false;
        }
        let orig_sels = self.cursor_state.selections.clone();
        let eol = self.end_of_line().as_str().to_string();
        let end_off = {
            let buf = self.buffer.read();
            let len = buf.len();
            if len == 0 || buf.get_byte(len - 1) == Some(b'\n') {
                return false;
            }
            len
        };
        if !self.apply_offset_edits(vec![(end_off, end_off, eol)]) {
            return false;
        }
        let clamped: Vec<Selection> = {
            let buf = self.buffer.read();
            orig_sels
                .iter()
                .map(|s| clamp_selection_to_buffer(&buf, s))
                .collect()
        };
        self.cursor_state.selections = clamped;
        true
    }

    /// `files.trimFinalNewlines` — collapse multiple trailing empty lines down to at most one final newline.
    pub fn trim_final_newlines(&mut self) -> bool {
        if self.is_read_only {
            return false;
        }
        let orig_sels = self.cursor_state.selections.clone();
        let edit = {
            let buf = self.buffer.read();
            let len = buf.len();
            if len == 0 {
                return false;
            }
            let mut cut = len;
            let mut newline_ends: Vec<usize> = Vec::new();
            while cut > 0 {
                if buf.get_byte(cut - 1) == Some(b'\n') {
                    let nl_start = if cut >= 2 && buf.get_byte(cut - 2) == Some(b'\r') {
                        cut - 2
                    } else {
                        cut - 1
                    };
                    newline_ends.push(nl_start);
                    cut = nl_start;
                } else {
                    break;
                }
            }
            // Keep at most one trailing newline (the earliest newline immediately after content).
            if newline_ends.len() <= 1 {
                return false;
            }
            // `newline_ends` is ordered from EOF backward; keep the last element's newline and delete everything after it.
            let Some(&first_nl_start) = newline_ends.last() else {
                return false;
            };
            let keep_end = if first_nl_start + 1 < len
                && buf.get_byte(first_nl_start) == Some(b'\r')
                && buf.get_byte(first_nl_start + 1) == Some(b'\n')
            {
                first_nl_start + 2
            } else {
                first_nl_start + 1
            };
            if keep_end < len {
                Some((keep_end, len, String::new()))
            } else {
                None
            }
        };
        let Some(e) = edit else {
            return false;
        };
        if !self.apply_offset_edits(vec![e]) {
            return false;
        }
        let clamped: Vec<Selection> = {
            let buf = self.buffer.read();
            orig_sels
                .iter()
                .map(|s| clamp_selection_to_buffer(&buf, s))
                .collect()
        };
        self.cursor_state.selections = clamped;
        self.cursor_state.normalize_and_merge();
        true
    }

    /// `editor.action.joinLines` (`Ctrl+J`) — multi-cursor line joining.
    pub fn join_lines(&mut self) -> bool {
        if self.is_read_only {
            return false;
        }
        self.preferred_visual_col = None;
        self.auto_closed_offsets.clear();
        self.undo_stack.push_undo_stop();

        let blocks: Vec<(usize, usize)> = {
            let buf = self.buffer.read();
            let max_line = buf.line_count().saturating_sub(1);
            let raw = self.selected_line_blocks();
            let mut expanded: Vec<(usize, usize)> = Vec::with_capacity(raw.len());
            for (first, last) in raw {
                let target_last = if first == last {
                    (last + 1).min(max_line)
                } else {
                    last.min(max_line)
                };
                if target_last > first {
                    match expanded.last_mut() {
                        Some(prev) if first <= prev.1 => prev.1 = prev.1.max(target_last),
                        _ => expanded.push((first, target_last)),
                    }
                }
            }
            expanded
        };
        if blocks.is_empty() {
            return false;
        }

        let (edits, cursor_targets) = {
            let buf = self.buffer.read();
            let mut edits: Vec<(usize, usize, String)> = Vec::new();
            let mut targets: Vec<(usize, usize)> = Vec::new();
            let mut lines_removed_so_far = 0usize;
            for &(first, last) in &blocks {
                let Some((rs, _)) = buf.get_line_offsets(first) else {
                    continue;
                };
                let last_content = buf.get_line_content(last).unwrap_or_default();
                let Some((last_ls, _)) = buf.get_line_offsets(last) else {
                    continue;
                };
                let re = last_ls + last_content.len();
                let mut joined = buf.get_line_content(first).unwrap_or_default();
                let mut cursor_col_bytes = joined.len();
                for l in (first + 1)..=last {
                    let next = buf.get_line_content(l).unwrap_or_default();
                    let trimmed = next.trim_start_matches([' ', '\t']);
                    if !trimmed.is_empty() {
                        if !joined.is_empty() && !joined.ends_with([' ', '\t']) {
                            joined.push(' ');
                        }
                        cursor_col_bytes = joined.len();
                        joined.push_str(trimmed);
                    }
                }
                let final_line = first - lines_removed_so_far;
                let col_u16 = byte_offset_to_utf16_col(&joined, cursor_col_bytes);
                targets.push((final_line, col_u16));
                lines_removed_so_far += last - first;
                edits.push((rs, re, joined));
            }
            (edits, targets)
        };

        if !self.apply_offset_edits(edits) {
            return false;
        }
        self.cursor_state.selections = cursor_targets
            .into_iter()
            .map(|(l, c)| Selection::cursor(Position::new(l, c)))
            .collect();
        self.cursor_state.normalize_and_merge();
        true
    }

    fn sort_lines_impl(&mut self, descending: bool) -> bool {
        if self.is_read_only {
            return false;
        }
        self.preferred_visual_col = None;
        self.auto_closed_offsets.clear();
        self.undo_stack.push_undo_stop();

        let (start_line, end_line) = {
            let buf = self.buffer.read();
            let max_line = buf.line_count().saturating_sub(1);
            let primary = self.cursor_state.primary();
            if primary.is_empty() || primary.start().line == primary.end().line {
                // Single cursor or single-line selection: sort entire document (ignoring empty trailing line after final EOL)
                let last = if max_line > 0
                    && buf.get_line_content(max_line).is_some_and(|l| l.is_empty())
                {
                    max_line - 1
                } else {
                    max_line
                };
                (0, last)
            } else {
                let (s, e) = self.selected_line_range();
                (s.min(max_line), e.min(max_line))
            }
        };
        if end_line <= start_line {
            return false;
        }

        let eol = self.end_of_line().as_str().to_string();
        let (rs, re, sorted_text, changed) = {
            let buf = self.buffer.read();
            let Some((rs, _)) = buf.get_line_offsets(start_line) else {
                return false;
            };
            let Some((end_ls, _)) = buf.get_line_offsets(end_line) else {
                return false;
            };
            let end_content = buf.get_line_content(end_line).unwrap_or_default();
            let re = end_ls + end_content.len();
            let original: Vec<String> = (start_line..=end_line)
                .map(|l| buf.get_line_content(l).unwrap_or_default())
                .collect();
            let mut sorted = original.clone();
            if descending {
                sorted.sort_by(|a, b| b.cmp(a));
            } else {
                sorted.sort();
            }
            let changed = sorted != original;
            (rs, re, sorted.join(&eol), changed)
        };
        if !changed {
            return false;
        }
        self.apply_offset_edits(vec![(rs, re, sorted_text)])
    }

    /// `editor.action.sortLinesAscending`.
    pub fn sort_lines_ascending(&mut self) -> bool {
        self.sort_lines_impl(false)
    }

    /// `editor.action.sortLinesDescending`.
    pub fn sort_lines_descending(&mut self) -> bool {
        self.sort_lines_impl(true)
    }

    /// `editor.action.removeDuplicateLines` — deduplicate lines preserving first occurrence order.
    pub fn delete_duplicate_lines(&mut self) -> bool {
        if self.is_read_only {
            return false;
        }
        self.preferred_visual_col = None;
        self.auto_closed_offsets.clear();
        self.undo_stack.push_undo_stop();

        let (start_line, end_line) = {
            let buf = self.buffer.read();
            let max_line = buf.line_count().saturating_sub(1);
            let primary = self.cursor_state.primary();
            if primary.is_empty() || primary.start().line == primary.end().line {
                let last = if max_line > 0
                    && buf.get_line_content(max_line).is_some_and(|l| l.is_empty())
                {
                    max_line - 1
                } else {
                    max_line
                };
                (0, last)
            } else {
                let (s, e) = self.selected_line_range();
                (s.min(max_line), e.min(max_line))
            }
        };
        if end_line <= start_line {
            return false;
        }

        let eol = self.end_of_line().as_str().to_string();
        let (rs, re, deduped_text, changed) = {
            let buf = self.buffer.read();
            let Some((rs, _)) = buf.get_line_offsets(start_line) else {
                return false;
            };
            let Some((end_ls, _)) = buf.get_line_offsets(end_line) else {
                return false;
            };
            let end_content = buf.get_line_content(end_line).unwrap_or_default();
            let re = end_ls + end_content.len();
            let mut seen = std::collections::HashSet::new();
            let mut kept = Vec::new();
            let total = end_line - start_line + 1;
            for l in start_line..=end_line {
                let content = buf.get_line_content(l).unwrap_or_default();
                if seen.insert(content.clone()) {
                    kept.push(content);
                }
            }
            let changed = kept.len() < total;
            (rs, re, kept.join(&eol), changed)
        };
        if !changed {
            return false;
        }
        self.apply_offset_edits(vec![(rs, re, deduped_text)])
    }

    /// Transform case (`Upper`/`Lower`/`Title`/`Snake`/`Camel`/`Kebab`) across all selections
    /// (or the word under each empty cursor).
    pub fn transform_case(&mut self, kind: TransformCaseKind) -> bool {
        if self.is_read_only {
            return false;
        }
        self.preferred_visual_col = None;
        self.auto_closed_offsets.clear();
        self.undo_stack.push_undo_stop();
        self.cursor_state.normalize_and_merge();

        // Deduplicate and coalesce/skip overlapping spans (e.g. multiple empty cursors in the same word).
        let targets: Vec<(usize, usize, String)> = {
            let buf = self.buffer.read();
            let mut raw_spans: Vec<(usize, usize)> = Vec::new();
            for sel in &self.cursor_state.selections {
                let (s, e) = if sel.is_empty() {
                    self.word_range_at(sel.active)
                } else {
                    (sel.start(), sel.end())
                };
                let so = buf.position_to_offset(s.line, s.column);
                let eo = buf.position_to_offset(e.line, e.column);
                if eo > so {
                    raw_spans.push((so, eo));
                }
            }
            raw_spans.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| b.1.cmp(&a.1)));
            let mut disjoint: Vec<(usize, usize)> = Vec::with_capacity(raw_spans.len());
            for (so, eo) in raw_spans {
                if let Some(prev) = disjoint.last() {
                    if so < prev.1 {
                        continue;
                    }
                }
                disjoint.push((so, eo));
            }
            let mut out = Vec::new();
            for (so, eo) in disjoint {
                let raw = buf.get_range(so, eo);
                let transformed = apply_case_transform(&raw, kind);
                if transformed != raw {
                    out.push((so, eo, transformed));
                }
            }
            out
        };
        if targets.is_empty() {
            return false;
        }

        // Compute new selection spans preserving selections after transform
        let mut shift: isize = 0;
        let mut new_spans: Vec<(usize, usize)> = Vec::with_capacity(targets.len());
        let mut offset_edits: Vec<(usize, usize, String)> = Vec::with_capacity(targets.len());
        for (so, eo, rep) in targets {
            let new_s = (so as isize + shift).max(0) as usize;
            let new_e = new_s + rep.len();
            new_spans.push((new_s, new_e));
            shift += rep.len() as isize - (eo - so) as isize;
            offset_edits.push((so, eo, rep));
        }

        if !self.apply_offset_edits(offset_edits) {
            return false;
        }
        let new_sels: Vec<Selection> = {
            let buf = self.buffer.read();
            new_spans
                .into_iter()
                .map(|(s, e)| {
                    let (sl, sc) = buf.offset_to_position(s.min(buf.len()));
                    let (el, ec) = buf.offset_to_position(e.min(buf.len()));
                    Selection::new(Position::new(sl, sc), Position::new(el, ec))
                })
                .collect()
        };
        self.cursor_state.selections = new_sels;
        self.cursor_state.normalize_and_merge();
        true
    }

    /// `editor.action.transposeLetters` (`Ctrl+T`) — swap two grapheme clusters around each cursor.
    pub fn transpose_characters(&mut self) -> bool {
        if self.is_read_only {
            return false;
        }
        self.preferred_visual_col = None;
        self.auto_closed_offsets.clear();
        self.undo_stack.push_undo_stop();
        self.cursor_state.normalize_and_merge();

        let entries: Vec<(usize, usize, usize, String, bool)> = {
            let buf = self.buffer.read();
            self.cursor_state
                .selections
                .iter()
                .enumerate()
                .map(|(idx, sel)| {
                    let pos = sel.active;
                    let Some((ls, _)) = buf.get_line_offsets(pos.line) else {
                        return (idx, 0, 0, String::new(), false);
                    };
                    let Some(line) = buf.get_line_content(pos.line) else {
                        return (idx, ls, ls, String::new(), false);
                    };
                    let graphemes: Vec<(usize, &str)> = line.grapheme_indices(true).collect();
                    if graphemes.len() < 2 {
                        let off = buf.position_to_offset(pos.line, pos.column);
                        return (idx, off, off, String::new(), false);
                    }
                    let byte_col = utf16_col_to_byte_offset(&line, pos.column).min(line.len());
                    let g_idx = graphemes
                        .iter()
                        .position(|&(start, _)| start >= byte_col)
                        .unwrap_or(graphemes.len());

                    let (left_i, right_i) = if g_idx == 0 {
                        let off = ls + byte_col;
                        return (idx, off, off, String::new(), false);
                    } else if g_idx >= graphemes.len() {
                        // At EOL: swap last two graphemes of line (VS Code behavior)
                        (graphemes.len() - 2, graphemes.len() - 1)
                    } else {
                        (g_idx - 1, g_idx)
                    };

                    let swap_start = ls + graphemes[left_i].0;
                    let swap_end = ls + graphemes[right_i].0 + graphemes[right_i].1.len();
                    let swapped = format!("{}{}", graphemes[right_i].1, graphemes[left_i].1);
                    (idx, swap_start, swap_end, swapped, true)
                })
                .collect()
        };
        self.apply_cursor_edits(entries)
    }

    /// `editor.action.moveSelectionToNextFindMatch` (`Ctrl+K Ctrl+D`):
    /// skip the most recently added selection and select the next occurrence instead.
    pub fn move_selection_to_next_find_match(&mut self) -> bool {
        if self.cursor_state.selections.len() == 1 && self.cursor_state.primary().is_empty() {
            return self.add_selection_to_next_find_match();
        }
        let primary = self.cursor_state.primary().clone();
        if primary.is_empty() {
            return false;
        }
        let needle = {
            let buf = self.buffer.read();
            let s = primary.start();
            let e = primary.end();
            let so = buf.position_to_offset(s.line, s.column);
            let eo = buf.position_to_offset(e.line, e.column);
            buf.get_range(so.min(eo), so.max(eo))
        };
        if needle.is_empty() {
            return false;
        }

        let Some(last_sel) = self.cursor_state.selections.last().cloned() else {
            return false;
        };
        let search_from = {
            let buf = self.buffer.read();
            let e = last_sel.end();
            buf.position_to_offset(e.line, e.column)
        };

        // Existing selections EXCLUDING the one we are replacing (the last selection)
        let kept_len = self.cursor_state.selections.len() - 1;
        let existing_ranges: Vec<(usize, usize)> = {
            let buf = self.buffer.read();
            self.cursor_state.selections[..kept_len]
                .iter()
                .map(|sel| {
                    let s = sel.start();
                    let e = sel.end();
                    let so = buf.position_to_offset(s.line, s.column);
                    let eo = buf.position_to_offset(e.line, e.column);
                    (so.min(eo), so.max(eo))
                })
                .collect()
        };

        let found = {
            let buf = self.buffer.read();
            let total = buf.len();
            let find_next = |start_at: usize, limit: usize| -> Option<(usize, usize)> {
                let mut cur = start_at.min(limit);
                while cur < limit {
                    let m_start = buf.find_in_range(cur, limit, &needle)?;
                    let m_end = m_start + needle.len();
                    let overlaps = existing_ranges
                        .iter()
                        .any(|&(es, ee)| m_start < ee && es < m_end);
                    if !overlaps {
                        return Some((m_start, m_end));
                    }
                    cur = buf.next_char_boundary(m_start).max(m_start + 1);
                }
                None
            };
            find_next(search_from, total).or_else(|| find_next(0, search_from))
        };

        if let Some((m_start, m_end)) = found {
            let (s_pos, e_pos) = {
                let buf = self.buffer.read();
                let (sl, sc) = buf.offset_to_position(m_start);
                let (el, ec) = buf.offset_to_position(m_end);
                (Position::new(sl, sc), Position::new(el, ec))
            };
            let new_sel = Selection::new(s_pos, e_pos);
            if let Some(last) = self.cursor_state.selections.last_mut() {
                *last = new_sel;
            }
            self.folding_model.unfold_containing(s_pos.line);
            self.folding_model.unfold_containing(e_pos.line);
            self.cursor_state.normalize_and_merge();
            self.ensure_line_visible(s_pos.line);
            true
        } else {
            false
        }
    }

    /// `editor.action.insertCursorAtEndOfEachLineSelected` (`Shift+Alt+I`).
    pub fn add_cursors_to_line_ends(&mut self) -> bool {
        self.preferred_visual_col = None;
        self.auto_closed_offsets.clear();
        self.undo_stack.push_undo_stop();
        let blocks = self.selected_line_blocks();
        if blocks.is_empty() {
            return false;
        }
        let new_sels: Vec<Selection> = {
            let buf = self.buffer.read();
            let max_line = buf.line_count().saturating_sub(1);
            let mut out = Vec::new();
            for (first, last) in blocks {
                for line in first..=last.min(max_line) {
                    let end_col = buf
                        .get_line_content(line)
                        .map_or(0, |l| l.chars().map(char::len_utf16).sum());
                    out.push(Selection::cursor(Position::new(line, end_col)));
                }
            }
            out
        };
        if new_sels.is_empty() {
            return false;
        }
        self.cursor_state.selections = new_sels;
        self.cursor_state.normalize_and_merge();
        true
    }

    /// `editor.action.marker.next` / `prev` (F8 / Shift+F8): jump to the neighbouring problem.
    pub fn goto_marker(&mut self, forward: bool) -> bool {
        let here = self.primary_position();
        let mut starts: Vec<(Position, usize)> = self
            .diagnostics
            .iter()
            .enumerate()
            .map(|(i, d)| (Position::new(d.range.start.line, d.range.start.column), i))
            .collect();
        starts.sort_unstable();
        let found = if forward {
            starts
                .iter()
                .find(|(p, _)| *p > here)
                .or_else(|| starts.first())
        } else {
            starts
                .iter()
                .rev()
                .find(|(p, _)| *p < here)
                .or_else(|| starts.last())
        };
        let Some(&(position, _)) = found else {
            return false;
        };
        self.jump_to_position_and_unfold(position);
        true
    }

    /// `editor.action.nextSelectionMatchFindAction` (`Ctrl+F3`):
    /// uses the primary selection (or selects/seeds the word under an empty cursor),
    /// seeds `find_replace.query`, and moves the selection to the next occurrence,
    /// wrapping around document boundaries.
    pub fn next_selection_match_find(&mut self) -> bool {
        self.selection_match_find(true)
    }

    /// `editor.action.previousSelectionMatchFindAction` (`Ctrl+Shift+F3`):
    /// backward counterpart to [`Self::next_selection_match_find`].
    pub fn previous_selection_match_find(&mut self) -> bool {
        self.selection_match_find(false)
    }

    fn selection_match_find(&mut self, forward: bool) -> bool {
        let before = self.cursor_state.selections.clone();
        let primary = self.cursor_state.primary().clone();
        let was_empty = primary.is_empty();
        let (sel_start, sel_end) = if was_empty {
            let Some((ws, we)) = self.strict_word_range_at(primary.active) else {
                return false;
            };
            (ws, we)
        } else {
            (primary.start(), primary.end())
        };

        let (s_off, e_off, needle) = {
            let buf = self.buffer.read();
            let so = buf.position_to_offset(sel_start.line, sel_start.column);
            let eo = buf.position_to_offset(sel_end.line, sel_end.column);
            let (lo, hi) = if so <= eo { (so, eo) } else { (eo, so) };
            (lo, hi, buf.get_range(lo, hi))
        };
        if needle.is_empty() {
            return false;
        }

        let seeded_query = if self.find_replace.is_regex {
            if needle.contains('\n') {
                needle
                    .replace("\r\n", "\n")
                    .split('\n')
                    .map(regex::escape)
                    .collect::<Vec<_>>()
                    .join(r"\r?\n")
            } else {
                regex::escape(&needle)
            }
        } else {
            needle
        };

        if !self.find_replace.is_visible {
            self.find_replace.find_in_selection = false;
            self.find_replace.selection_scope = None;
        }
        self.find_replace.query = seeded_query;
        self.find_replace
            .find_input
            .select_all(&self.find_replace.query);
        self.find_replace.search_origin_offset = s_off;
        {
            let buf = self.buffer.read();
            self.find_replace.compute_matches(&buf);
        }

        if self.find_replace.matches.is_empty() {
            if was_empty {
                self.push_selection_history(before);
                self.cursor_state.clear_secondary_cursors();
                *self.cursor_state.primary_mut() = Selection::new(sel_start, sel_end);
                self.reveal_range(Range::new(sel_start, sel_end), 0);
                return true;
            }
            return false;
        }

        let target_idx = if forward {
            self.find_replace
                .matches
                .iter()
                .position(|m| m.start_offset >= e_off)
                .unwrap_or(0)
        } else {
            self.find_replace
                .matches
                .iter()
                .rposition(|m| m.end_offset <= s_off)
                .unwrap_or(self.find_replace.matches.len() - 1)
        };

        self.push_selection_history(before);
        self.find_replace.current_match = Some(target_idx);
        self.find_replace.search_origin_offset = self.find_replace.matches[target_idx].start_offset;
        let target_range = self.find_replace.matches[target_idx].range;
        self.jump_to_find_match(target_idx);
        self.reveal_range(target_range, 0);
        true
    }

    /// `editor.action.inPlaceReplace.up` (`Ctrl+Shift+,`): replaces the token under the
    /// primary cursor/selection with the next value (`up = true`, matching VS Code's
    /// `navigateValueSet(..., true)`). Undoable and re-selects the replaced text.
    pub fn in_place_replace_up(&mut self) -> bool {
        self.in_place_replace(true)
    }

    /// `editor.action.inPlaceReplace.down` (`Ctrl+Shift+.`): replaces the token under the
    /// primary cursor/selection with the previous value (`up = false`, matching VS Code's
    /// `navigateValueSet(..., false)`). Undoable and re-selects the replaced text.
    pub fn in_place_replace_down(&mut self) -> bool {
        self.in_place_replace(false)
    }

    /// Replace the token under the primary cursor or current selection using built-in
    /// smart value sets (preserving lowercase / Title / UPPER casing), CSS units, or
    /// integer increment (`up = true`) / decrement (`up = false`).
    pub fn in_place_replace(&mut self, up: bool) -> bool {
        if self.is_read_only {
            return false;
        }
        let Some((start_off, end_off, replacement)) = self.resolve_in_place_replacement(up) else {
            return false;
        };
        self.preferred_visual_col = None;
        self.auto_closed_offsets.clear();
        self.undo_stack.push_undo_stop();
        let new_end_off = start_off + replacement.len();
        if !self.apply_offset_edits(vec![(start_off, end_off, replacement)]) {
            return false;
        }
        let (start_pos, end_pos) = {
            let buf = self.buffer.read();
            let (sl, sc) = buf.offset_to_position(start_off.min(buf.len()));
            let (el, ec) = buf.offset_to_position(new_end_off.min(buf.len()));
            (Position::new(sl, sc), Position::new(el, ec))
        };
        self.cursor_state.clear_secondary_cursors();
        *self.cursor_state.primary_mut() = Selection::new(start_pos, end_pos);
        if let Some(Some(snap)) = self.cursor_undo_snapshots.last_mut() {
            snap.post_sels = self.cursor_state.selections.clone();
        }
        self.reveal_range(Range::new(start_pos, end_pos), 0);
        true
    }

    fn resolve_in_place_replacement(&self, up: bool) -> Option<(usize, usize, String)> {
        let primary = self.cursor_state.primary().clone();
        if !primary.is_empty() {
            let s = primary.start();
            let e = primary.end();
            let (lo, hi, selected) = {
                let buf = self.buffer.read();
                let so = buf.position_to_offset(s.line, s.column);
                let eo = buf.position_to_offset(e.line, e.column);
                let (lo, hi) = if so <= eo { (so, eo) } else { (eo, so) };
                (lo, hi, buf.get_range(lo, hi))
            };
            if let Some(rep) = navigate_in_place_token(&selected, up) {
                return Some((lo, hi, rep));
            }
            if let Some((digits_len, next_num)) = navigate_signed_css_number(&selected, up) {
                return Some((lo, lo + digits_len, next_num));
            }
            // Fall back to the enclosing word only when the selection lies within one word.
            if s.line == e.line {
                if let Some((ws, we)) = self.strict_word_range_at(s) {
                    if ws <= s && e <= we {
                        return self.resolve_in_place_word_at(primary.active, ws, we, up);
                    }
                }
            }
            return None;
        }
        let pos = primary.active;
        let (ws, we) = self.strict_word_range_at(pos)?;
        self.resolve_in_place_word_at(pos, ws, we, up)
    }

    fn resolve_in_place_word_at(
        &self,
        cursor: Position,
        ws: Position,
        we: Position,
        up: bool,
    ) -> Option<(usize, usize, String)> {
        let buf = self.buffer.read();
        let (line_start_off, _) = buf.get_line_offsets(ws.line)?;
        let line_content = buf.get_line_content(ws.line)?;
        let w_start = utf16_col_to_byte_offset(&line_content, ws.column);
        let w_end = utf16_col_to_byte_offset(&line_content, we.column);
        let cursor_byte = utf16_col_to_byte_offset(&line_content, cursor.column);
        let word = line_content.get(w_start..w_end)?;

        if !word.is_empty() && word.bytes().all(|b| b.is_ascii_digit()) {
            let span_start = unary_minus_span_start(&line_content, w_start);
            let num_str = &line_content[span_start..w_end];
            if let Some(rep) = navigate_integer(num_str, up) {
                return Some((line_start_off + span_start, line_start_off + w_end, rep));
            }
        }
        if let Some(rep) = navigate_value_set(word, up) {
            return Some((line_start_off + w_start, line_start_off + w_end, rep));
        }
        if let Some((digits_len, unit)) = split_digits_and_css_unit(word) {
            if cursor_byte > w_start + digits_len {
                if let Some(next_unit) = navigate_css_unit(unit, up) {
                    return Some((
                        line_start_off + w_start + digits_len,
                        line_start_off + w_end,
                        next_unit,
                    ));
                }
            } else {
                let span_start = unary_minus_span_start(&line_content, w_start);
                let num_str = &line_content[span_start..w_start + digits_len];
                if let Some(next_num) = navigate_integer(num_str, up) {
                    return Some((
                        line_start_off + span_start,
                        line_start_off + w_start + digits_len,
                        next_num,
                    ));
                }
            }
        }
        None
    }

    /// `editor.action.setSelectionAnchor` (`Ctrl+K Ctrl+B`): record the primary cursor's
    /// active position as the selection anchor, returning the clamped position.
    pub fn set_selection_anchor(&mut self) -> Position {
        let buf = self.buffer.read();
        let pos = clamp_position_to_buffer(&buf, self.primary_position());
        let off = buf.align_crlf_start(buf.position_to_offset(pos.line, pos.column));
        self.selection_anchor_offset = Some(off);
        let (line, col) = buf.offset_to_position(off);
        Position::new(line, col)
    }

    /// Current selection anchor position (clamped to current buffer bounds), if set.
    pub fn selection_anchor(&self) -> Option<Position> {
        let off = self.selection_anchor_offset?;
        let buf = self.buffer.read();
        let safe = buf.align_crlf_start(buf.floor_char_boundary(off.min(buf.len())));
        let (line, col) = buf.offset_to_position(safe);
        Some(Position::new(line, col))
    }

    /// Returns `true` when a selection anchor is currently active.
    pub fn has_selection_anchor(&self) -> bool {
        self.selection_anchor_offset.is_some()
    }

    /// `editor.action.cancelSelectionAnchor`: clear the active selection anchor.
    /// Returns `true` if an anchor was set.
    pub fn cancel_selection_anchor(&mut self) -> bool {
        self.hovered_selection_anchor = false;
        self.selection_anchor_offset.take().is_some()
    }

    /// `editor.action.selectFromAnchorToCursor`: select from the stored anchor to the
    /// primary cursor's active position (preserving direction), then cancel the anchor
    /// (matching VS Code `anchorSelect.ts`). Returns `false` if no anchor is set.
    pub fn select_from_anchor_to_cursor(&mut self) -> bool {
        let Some(anchor) = self.selection_anchor() else {
            return false;
        };
        let active = {
            let buf = self.buffer.read();
            clamp_position_to_buffer(&buf, self.primary_position())
        };
        let unfolded_anchor = self.folding_model.unfold_containing(anchor.line);
        let unfolded_active = self.folding_model.unfold_containing(active.line);
        if unfolded_anchor || unfolded_active {
            self.bump_folding_layout_epoch();
        }
        let before = self.cursor_state.selections.clone();
        self.push_selection_history(before);
        self.cursor_state.clear_secondary_cursors();
        *self.cursor_state.primary_mut() = Selection::new(anchor, active);
        self.reveal_range(Range::new(anchor.min(active), anchor.max(active)), 0);
        self.cancel_selection_anchor();
        true
    }

    /// `editor.action.goToSelectionAnchor`: move the primary cursor to the stored anchor,
    /// unfolding any collapsed range containing it. Returns `false` if no anchor is set.
    pub fn go_to_selection_anchor(&mut self) -> bool {
        let Some(anchor) = self.selection_anchor() else {
            return false;
        };
        let before = self.cursor_state.selections.clone();
        self.push_selection_history(before);
        self.jump_to_position_and_unfold(anchor);
        true
    }
}

const CSS_UNIT_VALUE_SET: &[&str] = &["px", "em", "rem", "vh", "vw", "pt", "cm", "mm", "%"];

const IN_PLACE_VALUE_SETS: &[&[&str]] = &[
    &["true", "false"],
    &["yes", "no"],
    &["on", "off"],
    &["public", "protected", "private"],
    &["let", "const", "var"],
    &["string", "number", "boolean"],
    &["up", "down"],
    &["left", "right"],
    &["top", "bottom"],
    &["width", "height"],
    &["min", "max"],
    &[
        "monday",
        "tuesday",
        "wednesday",
        "thursday",
        "friday",
        "saturday",
        "sunday",
    ],
    &["mon", "tue", "wed", "thu", "fri", "sat", "sun"],
    &[
        "january",
        "february",
        "march",
        "april",
        "may",
        "june",
        "july",
        "august",
        "september",
        "october",
        "november",
        "december",
    ],
    &[
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ],
    CSS_UNIT_VALUE_SET,
];

fn apply_token_case(original: &str, lowercase_replacement: &str) -> Option<String> {
    if !original.is_ascii() {
        return None;
    }
    let mut alpha_count = 0usize;
    let mut upper_count = 0usize;
    let mut first_is_upper = false;
    for (idx, b) in original.bytes().enumerate() {
        if b.is_ascii_alphabetic() {
            alpha_count += 1;
            if b.is_ascii_uppercase() {
                upper_count += 1;
                if idx == 0 {
                    first_is_upper = true;
                }
            }
        }
    }
    if alpha_count == 0 || upper_count == 0 {
        return Some(lowercase_replacement.to_string());
    }
    if upper_count == alpha_count {
        return Some(lowercase_replacement.to_ascii_uppercase());
    }
    if first_is_upper && upper_count == 1 {
        let mut chars = lowercase_replacement.chars();
        let first = chars.next()?;
        let mut out = String::with_capacity(lowercase_replacement.len());
        out.push(first.to_ascii_uppercase());
        out.push_str(chars.as_str());
        return Some(out);
    }
    None
}

fn cycle_in_set(set: &[&str], token: &str, up: bool) -> Option<String> {
    if !token.is_ascii() || set.len() < 2 {
        return None;
    }
    let idx = set.iter().position(|item| item.eq_ignore_ascii_case(token))?;
    let next_idx = if up {
        (idx + 1) % set.len()
    } else {
        (idx + set.len() - 1) % set.len()
    };
    let next = set[next_idx];
    let cased = apply_token_case(token, next)?;
    (cased != token).then_some(cased)
}

fn navigate_value_set(token: &str, up: bool) -> Option<String> {
    for set in IN_PLACE_VALUE_SETS {
        if let Some(rep) = cycle_in_set(set, token, up) {
            return Some(rep);
        }
    }
    None
}

fn navigate_css_unit(unit: &str, up: bool) -> Option<String> {
    cycle_in_set(CSS_UNIT_VALUE_SET, unit, up)
}

fn navigate_integer(token: &str, up: bool) -> Option<String> {
    if token.is_empty() {
        return None;
    }
    let digits = token.strip_prefix('-').unwrap_or(token);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let value: i128 = token.parse().ok()?;
    let next = if up {
        value.checked_add(1)?
    } else {
        value.checked_sub(1)?
    };
    Some(next.to_string())
}

fn navigate_in_place_token(token: &str, up: bool) -> Option<String> {
    if token.is_empty() || token.contains('\n') || token.contains('\r') {
        return None;
    }
    navigate_value_set(token, up).or_else(|| navigate_integer(token, up))
}

fn split_digits_and_css_unit(token: &str) -> Option<(usize, &str)> {
    let bytes = token.as_bytes();
    let mut digits_len = 0usize;
    while digits_len < bytes.len() && bytes[digits_len].is_ascii_digit() {
        digits_len += 1;
    }
    if digits_len == 0 || digits_len == bytes.len() {
        return None;
    }
    let unit = &token[digits_len..];
    CSS_UNIT_VALUE_SET
        .iter()
        .any(|u| u.eq_ignore_ascii_case(unit))
        .then_some((digits_len, unit))
}

fn navigate_signed_css_number(token: &str, up: bool) -> Option<(usize, String)> {
    let sign_len = usize::from(token.starts_with('-'));
    let (digits_len, _) = split_digits_and_css_unit(&token[sign_len..])?;
    let total_num_len = sign_len + digits_len;
    let next = navigate_integer(&token[..total_num_len], up)?;
    Some((total_num_len, next))
}

fn is_unary_minus_preceder(ch: char) -> bool {
    ch.is_whitespace()
        || matches!(
            ch,
            '(' | '['
                | '{'
                | ','
                | ';'
                | ':'
                | '='
                | '+'
                | '-'
                | '*'
                | '/'
                | '%'
                | '<'
                | '>'
                | '!'
                | '&'
                | '|'
                | '?'
                | '~'
                | '^'
        )
}

fn unary_minus_span_start(line_content: &str, word_start: usize) -> usize {
    if word_start > 0 && line_content.as_bytes()[word_start - 1] == b'-' {
        let preceded_by_unary_ctx = match line_content[..word_start - 1].chars().next_back() {
            None => true,
            Some(ch) => is_unary_minus_preceder(ch),
        };
        if preceded_by_unary_ctx {
            return word_start - 1;
        }
    }
    word_start
}

#[inline]
pub(super) fn adjust_anchor_offset_for_byte_edits(
    anchor: &mut Option<usize>,
    applied_byte_edits: &[(usize, usize, String)],
    buf: &PieceTable,
) {
    let Some(mut off) = *anchor else {
        return;
    };
    for (start, del_len, new_text) in applied_byte_edits {
        let start = *start;
        let del_len = *del_len;
        let ins_len = new_text.len();
        let end = start.saturating_add(del_len);
        if off > end || (off == end && del_len > 0) {
            off = off.saturating_sub(del_len).saturating_add(ins_len);
        } else if off >= start && del_len > 0 {
            off = start;
        }
    }
    *anchor = Some(buf.align_crlf_start(buf.floor_char_boundary(off.min(buf.len()))));
}

#[inline]
pub(super) fn clamp_anchor_offset(anchor: &mut Option<usize>, buf: &PieceTable) {
    if let Some(off) = *anchor {
        *anchor = Some(buf.align_crlf_start(buf.floor_char_boundary(off.min(buf.len()))));
    }
}

fn split_identifier_words(input: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut cur = String::new();
    let chars: Vec<char> = input.chars().collect();
    for i in 0..chars.len() {
        let c = chars[i];
        if !c.is_alphanumeric() {
            if !cur.is_empty() {
                words.push(std::mem::take(&mut cur));
            }
            continue;
        }
        let split_here = if !cur.is_empty() {
            let prev = chars[i - 1];
            let next = chars.get(i + 1).copied();
            ((prev.is_lowercase() || prev.is_numeric()) && c.is_uppercase())
                || (prev.is_uppercase()
                    && c.is_uppercase()
                    && next.is_some_and(char::is_lowercase))
        } else {
            false
        };
        if split_here {
            words.push(std::mem::take(&mut cur));
        }
        cur.push(c);
    }
    if !cur.is_empty() {
        words.push(cur);
    }
    words
}

fn apply_case_transform(input: &str, kind: TransformCaseKind) -> String {
    match kind {
        TransformCaseKind::Upper => input.to_uppercase(),
        TransformCaseKind::Lower => input.to_lowercase(),
        TransformCaseKind::Title => {
            let mut out = String::with_capacity(input.len());
            let mut start_of_word = true;
            for ch in input.chars() {
                if ch.is_alphanumeric() {
                    if start_of_word {
                        for uc in ch.to_uppercase() {
                            out.push(uc);
                        }
                        start_of_word = false;
                    } else {
                        for lc in ch.to_lowercase() {
                            out.push(lc);
                        }
                    }
                } else {
                    out.push(ch);
                    start_of_word = true;
                }
            }
            out
        }
        TransformCaseKind::Snake => split_identifier_words(input)
            .into_iter()
            .map(|w| w.to_lowercase())
            .collect::<Vec<_>>()
            .join("_"),
        TransformCaseKind::Kebab => split_identifier_words(input)
            .into_iter()
            .map(|w| w.to_lowercase())
            .collect::<Vec<_>>()
            .join("-"),
        TransformCaseKind::Camel => {
            let words = split_identifier_words(input);
            let mut out = String::with_capacity(input.len());
            for (idx, w) in words.into_iter().enumerate() {
                let mut chars = w.chars();
                if let Some(first) = chars.next() {
                    if idx == 0 {
                        for lc in first.to_lowercase() {
                            out.push(lc);
                        }
                    } else {
                        for uc in first.to_uppercase() {
                            out.push(uc);
                        }
                    }
                    for rest in chars {
                        for lc in rest.to_lowercase() {
                            out.push(lc);
                        }
                    }
                }
            }
            out
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn editor(text: &str) -> EditorView {
        EditorView::from_str(text)
    }

    fn select(view: &mut EditorView, from: (usize, usize), to: (usize, usize)) {
        *view.cursor_state.primary_mut() = Selection::new(
            Position::new(from.0, from.1),
            Position::new(to.0, to.1),
        );
    }

    #[test]
    fn test_smooth_scroll_eases_to_its_target() {
        let mut view = editor("a");
        view.scroll_target = Some(10.0);
        assert!(view.has_active_smooth_scroll());
        assert!(view.advance_smooth_scroll());
        assert!(view.scroll_top > 0.0 && view.scroll_top < 10.0);
        let mut frames = 0;
        while view.advance_smooth_scroll() {
            frames += 1;
            assert!(frames < 100);
        }
        assert_eq!(view.scroll_top, 10.0);
        assert!(!view.has_active_smooth_scroll());
    }

    #[test]
    fn test_smooth_scroll_dt_is_framerate_independent_and_settles() {
        // 60 Hz (6 frames of 1/60s = 100ms) vs 120 Hz (12 frames of 1/120s = 100ms)
        let mut v60 = editor("a");
        v60.scroll_target = Some(12.0);
        for _ in 0..6 {
            v60.advance_smooth_scroll_dt(1.0 / 60.0);
        }

        let mut v120 = editor("a");
        v120.scroll_target = Some(12.0);
        for _ in 0..12 {
            v120.advance_smooth_scroll_dt(1.0 / 120.0);
        }

        assert!(
            (v60.scroll_top - v120.scroll_top).abs() < 0.02,
            "expected framerate-independent progress: 60Hz={} vs 120Hz={}",
            v60.scroll_top,
            v120.scroll_top
        );

        // Once settled, subsequent steps return false and do not keep animating.
        let mut steps = 0;
        while v120.advance_smooth_scroll_dt(1.0 / 120.0) {
            steps += 1;
            assert!(steps < 200);
        }
        assert!(!v120.has_active_smooth_scroll());
        assert!(!v120.advance_smooth_scroll_dt(1.0 / 120.0));
        assert_eq!(v120.scroll_top, 12.0);
    }

    #[test]
    fn test_delete_lines_middle_and_last_line() {
        let mut view = editor("one\ntwo\nthree");
        view.set_primary_position(Position::new(1, 2));
        assert!(view.delete_lines());
        assert_eq!(view.text(), "one\nthree");
        assert_eq!(view.primary_position(), Position::new(1, 2));
        assert!(view.delete_lines());
        assert_eq!(view.text(), "one");
    }

    #[test]
    fn test_indent_lines_indents_a_single_line_from_its_start() {
        let mut view = editor("a\nb");
        view.set_primary_position(Position::new(0, 1));
        assert!(view.indent_lines());
        let unit = view.indent_unit();
        assert_eq!(view.text(), format!("{unit}a\nb"));
    }

    #[test]
    fn test_select_highlights_and_cursor_undo() {
        let mut view = editor("foo bar foo\nfoo");
        assert!(view.select_highlights());
        assert_eq!(view.cursor_state.selections.len(), 3);
        assert!(view.cursor_undo());
        assert_eq!(view.cursor_state.selections.len(), 1);
    }

    #[test]
    fn test_expand_and_shrink_selection_follow_brackets() {
        let mut view = editor("call(alpha, beta)");
        view.set_primary_position(Position::new(0, 6));
        assert!(view.expand_selection());
        assert_eq!(view.cursor_state.primary().start(), Position::new(0, 5));
        assert_eq!(view.cursor_state.primary().end(), Position::new(0, 10));
        assert!(view.expand_selection());
        assert_eq!(view.cursor_state.primary().end(), Position::new(0, 16));
        assert!(view.shrink_selection());
        assert_eq!(view.cursor_state.primary().end(), Position::new(0, 10));
    }

    #[test]
    fn test_column_selection_covers_each_row() {
        let mut view = editor("abcd\nab\nabcd");
        select(&mut view, (0, 1), (0, 1));
        view.select_column(Position::new(0, 1), Position::new(2, 3));
        assert_eq!(view.cursor_state.selections.len(), 3);
        assert_eq!(view.cursor_state.primary().active, Position::new(2, 3));
    }

    #[test]
    fn test_add_selection_to_previous_find_match_walks_backward_and_wraps() {
        let mut view = editor("foo bar foo baz foo");
        view.set_primary_position(Position::new(0, 9)); // inside middle "foo"
        assert!(view.add_selection_to_previous_find_match());
        assert_eq!(view.cursor_state.selections.len(), 1);
        assert_eq!(view.cursor_state.primary().start(), Position::new(0, 8));
        assert_eq!(view.cursor_state.primary().end(), Position::new(0, 11));

        // Adds first "foo" (0..3)
        assert!(view.add_selection_to_previous_find_match());
        assert_eq!(view.cursor_state.selections.len(), 2);
        assert!(view
            .cursor_state
            .selections
            .iter()
            .any(|s| s.start() == Position::new(0, 0) && s.end() == Position::new(0, 3)));

        // Wraps to last "foo" (16..19)
        assert!(view.add_selection_to_previous_find_match());
        assert_eq!(view.cursor_state.selections.len(), 3);
        assert!(view
            .cursor_state
            .selections
            .iter()
            .any(|s| s.start() == Position::new(0, 16) && s.end() == Position::new(0, 19)));

        // No more un-selected matches
        assert!(!view.add_selection_to_previous_find_match());
    }

    #[test]
    fn test_duplicate_selection_inline_and_empty_line() {
        let mut view = editor("alpha beta");
        select(&mut view, (0, 0), (0, 5));
        assert!(view.duplicate_selection());
        assert_eq!(view.text(), "alphaalpha beta");
        assert_eq!(view.cursor_state.primary().start(), Position::new(0, 5));
        assert_eq!(view.cursor_state.primary().end(), Position::new(0, 10));

        // Multi-cursor inline duplication
        let mut multi = editor("a b c");
        multi.cursor_state.selections = vec![
            Selection::new(Position::new(0, 0), Position::new(0, 1)),
            Selection::new(Position::new(0, 4), Position::new(0, 5)),
        ];
        assert!(multi.duplicate_selection());
        assert_eq!(multi.text(), "aa b cc");

        // Empty cursor falls back to duplicate line down
        let mut empty = editor("one\ntwo");
        empty.set_primary_position(Position::new(0, 1));
        assert!(empty.duplicate_selection());
        assert_eq!(empty.text(), "one\none\ntwo");
    }

    #[test]
    fn test_change_all_occurrences_respects_word_boundaries() {
        let mut view = editor("foo foobar foo barfoo foo");
        view.set_primary_position(Position::new(0, 1));
        assert!(view.change_all_occurrences());
        assert_eq!(view.cursor_state.selections.len(), 3);
    }

    #[test]
    fn test_goto_word_highlight_cycles_forward_and_backward() {
        let mut view = editor("val x = val + value + val");
        view.set_primary_position(Position::new(0, 0));
        assert!(view.has_word_highlights());
        assert!(view.goto_word_highlight(true));
        assert_eq!(view.primary_position(), Position::new(0, 8));
        assert!(view.goto_word_highlight(true));
        assert_eq!(view.primary_position(), Position::new(0, 22));
        assert!(view.goto_word_highlight(true));
        assert_eq!(view.primary_position(), Position::new(0, 0));
        assert!(view.goto_word_highlight(false));
        assert_eq!(view.primary_position(), Position::new(0, 22));

        // O(line_len) has_word_highlights edge cases: whitespace/punctuation vs selection
        let mut ws = editor("   +  hello");
        ws.set_primary_position(Position::new(0, 1));
        assert!(!ws.has_word_highlights());
        select(&mut ws, (0, 0), (0, 3));
        assert!(!ws.has_word_highlights());
        select(&mut ws, (0, 3), (0, 4));
        assert!(ws.has_word_highlights());
        ws.set_primary_position(Position::new(0, 7));
        assert!(ws.has_word_highlights());
    }

    #[test]
    fn test_goto_git_change_jumps_between_hunk_starts() {
        let mut view = editor("0\n1\n2\n3\n4\n5\n6");
        let mut map = BTreeMap::new();
        map.insert(1, GitGutterChangeKind::Modified);
        map.insert(2, GitGutterChangeKind::Modified);
        map.insert(5, GitGutterChangeKind::Added);
        view.set_git_diff_lines(map);
        view.set_primary_position(Position::new(0, 0));
        assert!(view.goto_git_change(true));
        assert_eq!(view.primary_position().line, 1);
        assert!(view.goto_git_change(true));
        assert_eq!(view.primary_position().line, 5);
        assert!(view.goto_git_change(true));
        assert_eq!(view.primary_position().line, 1);
        assert!(view.goto_git_change(false));
        assert_eq!(view.primary_position().line, 5);
    }

    #[test]
    fn test_select_all_and_tab_focus_mode() {
        use rustcode_platform::keybindings::Modifiers;
        use rustcode_platform::render::KeyEvent;

        let mut view = editor("hello\nworld");
        view.select_all();
        assert_eq!(view.cursor_state.primary().start(), Position::new(0, 0));
        assert_eq!(view.cursor_state.primary().end(), Position::new(1, 5));
        assert!(!view.tab_focus_mode);
        assert!(view.toggle_tab_focus_mode());
        let res = view.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Tab, Modifiers::none())),
            Rect::from_xywh(0.0, 0.0, 400.0, 200.0),
        );
        assert_eq!(res, EventResult::Ignored);
        assert_eq!(view.text(), "hello\nworld");
    }

    #[test]
    fn test_selection_match_find_seeds_word_advances_and_wraps() {
        let mut view = editor("alpha beta alpha gamma alpha");
        // Empty cursor inside first "alpha" seeds query and jumps to second "alpha".
        view.set_primary_position(Position::new(0, 2));
        assert!(view.next_selection_match_find());
        assert_eq!(view.find_replace.query, "alpha");
        assert!(!view.find_replace.is_visible);
        assert_eq!(view.cursor_state.primary().start(), Position::new(0, 11));
        assert_eq!(view.cursor_state.primary().end(), Position::new(0, 16));

        // Non-empty selection advances to third "alpha", then wraps back to first.
        assert!(view.next_selection_match_find());
        assert_eq!(view.cursor_state.primary().start(), Position::new(0, 23));
        assert_eq!(view.cursor_state.primary().end(), Position::new(0, 28));
        assert!(view.next_selection_match_find());
        assert_eq!(view.cursor_state.primary().start(), Position::new(0, 0));
        assert_eq!(view.cursor_state.primary().end(), Position::new(0, 5));

        // Previous wraps backwards from first to third, then moves to second.
        assert!(view.previous_selection_match_find());
        assert_eq!(view.cursor_state.primary().start(), Position::new(0, 23));
        assert_eq!(view.cursor_state.primary().end(), Position::new(0, 28));
        assert!(view.previous_selection_match_find());
        assert_eq!(view.cursor_state.primary().start(), Position::new(0, 11));
        assert_eq!(view.cursor_state.primary().end(), Position::new(0, 16));

        // Subsequent find_next / find_prev reuses seeded search state.
        assert!(view.find_next());
        assert_eq!(view.cursor_state.primary().start(), Position::new(0, 23));
    }

    #[test]
    fn test_selection_match_find_single_occurrence_multiline_and_whitespace() {
        // Single occurrence wraps and selects the word under cursor.
        let mut single = editor("unique word");
        single.set_primary_position(Position::new(0, 3));
        assert!(single.next_selection_match_find());
        assert_eq!(single.cursor_state.primary().start(), Position::new(0, 0));
        assert_eq!(single.cursor_state.primary().end(), Position::new(0, 6));

        // Multi-line selection navigates and wraps cleanly.
        let mut multi = editor("foo\nbar\nbaz\nfoo\nbar");
        select(&mut multi, (0, 0), (1, 3));
        assert!(multi.next_selection_match_find());
        assert_eq!(multi.cursor_state.primary().start(), Position::new(3, 0));
        assert_eq!(multi.cursor_state.primary().end(), Position::new(4, 3));
        assert!(multi.previous_selection_match_find());
        assert_eq!(multi.cursor_state.primary().start(), Position::new(0, 0));
        assert_eq!(multi.cursor_state.primary().end(), Position::new(1, 3));

        // Regex mode escapes metacharacters from selected code.
        let mut re_view = editor("fn(a+b) and fn(a+b)");
        re_view.find_replace.is_regex = true;
        select(&mut re_view, (0, 0), (0, 7));
        assert!(re_view.next_selection_match_find());
        assert!(re_view.find_replace.error.is_none());
        assert_eq!(re_view.cursor_state.primary().start(), Position::new(0, 12));
        assert_eq!(re_view.cursor_state.primary().end(), Position::new(0, 19));

        // Empty document and whitespace-only cursor positions return false without panicking.
        let mut empty = editor("");
        assert!(!empty.next_selection_match_find());
        assert!(!empty.previous_selection_match_find());

        let mut ws = editor("   \n   ");
        ws.set_primary_position(Position::new(0, 1));
        assert!(!ws.next_selection_match_find());
        assert!(!ws.previous_selection_match_find());
        assert_eq!(ws.primary_position(), Position::new(0, 1));

        // Off-screen match scrolls into view.
        let mut lines = String::new();
        for i in 0..60 {
            if i == 0 || i == 55 {
                lines.push_str("needle\n");
            } else {
                lines.push_str("filler\n");
            }
        }
        let mut scrolled = editor(&lines);
        scrolled.set_primary_position(Position::new(0, 2));
        assert!(scrolled.next_selection_match_find());
        assert_eq!(scrolled.cursor_state.primary().start().line, 55);
        assert!(scrolled.scroll_top > 0.0);
    }

    #[test]
    fn test_in_place_replace_value_sets_case_direction_and_undo() {
        // Value set direction: up = next value, down = previous value (VS Code navigateValueSet).
        let mut view = editor("public let flag = True; // January Jan Monday");
        view.set_primary_position(Position::new(0, 2)); // "public"
        assert!(view.in_place_replace_up());
        assert!(view.text().starts_with("protected "));
        assert_eq!(view.cursor_state.primary().start(), Position::new(0, 0));
        assert_eq!(view.cursor_state.primary().end(), Position::new(0, 9));

        assert!(view.in_place_replace_up());
        assert!(view.text().starts_with("private "));
        assert!(view.in_place_replace_down());
        assert!(view.text().starts_with("protected "));

        // Undo reverts replacement cleanly and redo restores it with selection.
        assert!(view.undo());
        assert!(view.text().starts_with("private "));
        assert!(view.undo());
        assert!(view.text().starts_with("protected "));
        assert!(view.undo());
        assert!(view.text().starts_with("public "));
        assert!(view.redo());
        assert!(view.text().starts_with("protected "));
        assert_eq!(view.cursor_state.primary().start(), Position::new(0, 0));
        assert_eq!(view.cursor_state.primary().end(), Position::new(0, 9));

        // Title and UPPER case preservation + month/day/boolean cycling.
        let mut title = editor("True FALSE January Jan Monday");
        title.set_primary_position(Position::new(0, 1));
        assert!(title.in_place_replace_up());
        assert!(title.text().starts_with("False "));

        title.set_primary_position(Position::new(0, 7));
        assert!(title.in_place_replace_down());
        assert!(title.text().starts_with("False TRUE "));

        title.set_primary_position(Position::new(0, 13)); // "January"
        assert!(title.in_place_replace_down());
        assert!(title.text().contains("December "));

        let jan_col = title.text().find("Jan").unwrap();
        title.set_primary_position(Position::new(0, jan_col + 1));
        assert!(title.in_place_replace_up());
        assert!(title.text().contains("Feb "));

        let mon_col = title.text().find("Monday").unwrap();
        title.set_primary_position(Position::new(0, mon_col + 1));
        assert!(title.in_place_replace_down());
        assert!(title.text().ends_with("Sunday"));
    }

    #[test]
    fn test_in_place_replace_numbers_css_units_and_guards() {
        let mut nums = editor("let a = 0; let b = -5; width: 10px;");
        nums.set_primary_position(Position::new(0, 8)); // "0"
        assert!(nums.in_place_replace_down());
        assert!(nums.text().starts_with("let a = -1;"));
        assert!(nums.in_place_replace_up());
        assert!(nums.text().starts_with("let a = 0;"));
        assert!(nums.in_place_replace_up());
        assert!(nums.text().starts_with("let a = 1;"));

        // Unary minus on "-5"
        let five_col = nums.text().find('5').unwrap();
        nums.set_primary_position(Position::new(0, five_col));
        assert!(nums.in_place_replace_up());
        assert!(nums.text().contains("let b = -4;"));

        // CSS value: cursor on digits increments number; cursor on unit cycles unit.
        let ten_col = nums.text().find("10px").unwrap();
        nums.set_primary_position(Position::new(0, ten_col + 1));
        assert!(nums.in_place_replace_up());
        assert!(nums.text().contains("width: 11px;"));

        let px_col = nums.text().find("px").unwrap();
        nums.set_primary_position(Position::new(0, px_col + 1));
        assert!(nums.in_place_replace_up());
        assert!(nums.text().contains("width: 11em;"));

        // Unknown token, whitespace, and read-only return false without touching buffer.
        let mut unknown = editor("foobar   true");
        unknown.set_primary_position(Position::new(0, 2));
        assert!(!unknown.in_place_replace_up());
        unknown.set_primary_position(Position::new(0, 7));
        assert!(!unknown.in_place_replace_down());
        unknown.is_read_only = true;
        unknown.set_primary_position(Position::new(0, 10));
        assert!(!unknown.in_place_replace_up());
        assert_eq!(unknown.text(), "foobar   true");
    }

    #[test]
    fn test_editor_view_folding_recursive_toggle_and_all_except() {
        let src = "\
fn outer() {
    if a {
        x();
    }
    if b {
        y();
    }
}
fn other() {
    z();
}";
        let mut view = editor(src);
        {
            let buf = view.buffer.read();
            view.folding_model.compute_from_buffer(&buf, Some("rust"));
        }

        // Toggle fold recursively on outer folds outer + both inner blocks, then unfolds all 3.
        view.set_primary_position(Position::new(0, 0));
        assert_eq!(view.toggle_fold_recursively_at_cursor(), 3);
        assert!(view.folding_model.is_collapsed(0));
        assert!(view.folding_model.is_collapsed(1));
        assert!(view.folding_model.is_collapsed(4));
        assert!(!view.folding_model.is_collapsed(8));

        assert_eq!(view.toggle_fold_recursively_at_cursor(), 3);
        assert!(!view.folding_model.has_collapsed());

        // fold_all_except keeps cursor line (line 2 inside `if a`) and its ancestor (`outer`) open.
        view.set_primary_position(Position::new(2, 8));
        assert_eq!(view.fold_all_except(), 2);
        assert!(!view.folding_model.is_collapsed(0));
        assert!(!view.folding_model.is_collapsed(1));
        assert!(view.folding_model.is_collapsed(4));
        assert!(view.folding_model.is_collapsed(8));
        assert!(!view.folding_model.is_line_hidden(2));

        // unfold_all_except keeps collapsed region at cursor (`if b`) folded, unfolds `other`.
        view.set_primary_position(Position::new(4, 4));
        assert_eq!(view.unfold_all_except(), 1);
        assert!(view.folding_model.is_collapsed(4));
        assert!(!view.folding_model.is_collapsed(8));
    }

    #[test]
    fn test_selection_anchor_tracks_edits_clamps_and_cancels() {
        use rustcode_platform::keybindings::Modifiers;
        use rustcode_platform::render::KeyEvent;

        let mut view = editor("hello world\nsecond line");
        assert!(!view.has_selection_anchor());
        assert_eq!(view.selection_anchor(), None);

        view.set_primary_position(Position::new(0, 6)); // before "world"
        assert_eq!(view.set_selection_anchor(), Position::new(0, 6));
        assert!(view.has_selection_anchor());

        // Inserting strictly before anchor shifts anchor right.
        view.set_primary_position(Position::new(0, 0));
        view.insert_text("XX");
        assert_eq!(view.selection_anchor(), Some(Position::new(0, 8)));

        // Inserting at anchor keeps anchor on the left edge (extends selection forward).
        view.set_primary_position(Position::new(0, 8));
        view.insert_text("NEW ");
        assert_eq!(view.selection_anchor(), Some(Position::new(0, 8)));
        assert!(view.select_from_anchor_to_cursor());
        assert_eq!(view.cursor_state.primary().anchor, Position::new(0, 8));
        assert_eq!(view.cursor_state.primary().active, Position::new(0, 12));
        // Selecting from anchor to cursor immediately cancels the anchor (VS Code parity).
        assert!(!view.has_selection_anchor());
        assert_eq!(view.selection_anchor(), None);
        assert!(!view.select_from_anchor_to_cursor());

        // Re-set anchor at col 8, then deleting a span covering the anchor clamps it to deletion start.
        view.set_primary_position(Position::new(0, 8));
        assert_eq!(view.set_selection_anchor(), Position::new(0, 8));
        assert!(view.replace_byte_range(4, 15, ""));
        assert_eq!(view.selection_anchor(), Some(Position::new(0, 4)));

        // Navigating to anchor moves cursor there without cancelling the anchor.
        view.set_primary_position(Position::new(1, 5));
        assert!(view.go_to_selection_anchor());
        assert_eq!(view.primary_position(), Position::new(0, 4));
        assert_eq!(view.selection_anchor(), Some(Position::new(0, 4)));

        // Reversing selection when cursor is before anchor preserves direction and clears anchor.
        view.set_primary_position(Position::new(0, 1));
        assert!(view.select_from_anchor_to_cursor());
        assert_eq!(view.cursor_state.primary().anchor, Position::new(0, 4));
        assert_eq!(view.cursor_state.primary().active, Position::new(0, 1));
        assert!(!view.has_selection_anchor());

        // Shrinking via undo clamps an anchor placed past the post-undo EOF safely.
        view.set_primary_position(Position::new(1, 11));
        view.insert_text(" trailing text");
        let eof_anchor = view.set_selection_anchor();
        assert_eq!(eof_anchor, Position::new(1, 25));
        assert!(view.undo());
        assert_eq!(view.selection_anchor(), Some(Position::new(1, 11)));

        // Escape cancels active anchor.
        let res = view.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Escape, Modifiers::none())),
            Rect::from_xywh(0.0, 0.0, 400.0, 200.0),
        );
        assert_eq!(res, EventResult::Consumed);
        assert!(!view.has_selection_anchor());
        assert!(!view.cancel_selection_anchor());
    }

    #[test]
    fn selection_anchor_unfolds_on_select_and_clears_on_document_swap() {
        let mut view = editor("fn demo() {\n    let a = 1;\n    let b = 2;\n}\nlet after = 3;\n");
        view.recompute_folding();
        view.set_primary_position(Position::new(1, 4));
        assert_eq!(view.set_selection_anchor(), Position::new(1, 4));
        assert_eq!(view.folding_model.toggle_fold(0), Some(true));
        assert!(view.folding_model.is_collapsed(0));

        view.set_primary_position(Position::new(4, 3));
        assert!(view.select_from_anchor_to_cursor());
        assert!(!view.folding_model.is_collapsed(0));
        assert_eq!(view.cursor_state.primary().anchor, Position::new(1, 4));
        assert_eq!(view.cursor_state.primary().active, Position::new(4, 3));
        assert!(!view.has_selection_anchor());

        // Re-set an anchor before swapping documents to verify set_document clears it.
        view.set_primary_position(Position::new(1, 4));
        assert_eq!(view.set_selection_anchor(), Position::new(1, 4));
        assert!(view.has_selection_anchor());

        let doc_a = std::sync::Arc::new(parking_lot::RwLock::new(
            crate::document::TextDocument::new("alpha beta\n", None, Some("plaintext")),
        ));
        view.set_document(std::sync::Arc::clone(&doc_a));
        assert!(!view.has_selection_anchor());

        view.set_primary_position(Position::new(0, 6));
        assert_eq!(view.set_selection_anchor(), Position::new(0, 6));
        view.set_document(std::sync::Arc::clone(&doc_a));
        assert_eq!(view.selection_anchor(), Some(Position::new(0, 6)));

        let doc_b = std::sync::Arc::new(parking_lot::RwLock::new(
            crate::document::TextDocument::new("gamma\n", None, Some("plaintext")),
        ));
        view.set_document(doc_b);
        assert!(!view.has_selection_anchor());
        assert_eq!(view.selection_anchor(), None);
    }

    #[test]
    fn test_primary_cursor_screen_position_tracks_caret_and_clamps() {
        let mut view = editor("short\nsecond line here\nthird");
        let bounds = Rect::from_xywh(100.0, 50.0, 500.0, 300.0);
        let font = FontMetrics::default_monospace();

        view.set_primary_position(Position::new(0, 0));
        let p0 = view.primary_cursor_screen_position(bounds, &font).unwrap();
        assert!(p0.x > bounds.min_x());
        assert_eq!(p0.y, bounds.min_y() + font.line_height);

        // Moves right with column and down with line, even when unfocused or find widget open.
        view.is_focused = false;
        view.find_replace.is_visible = true;
        view.set_primary_position(Position::new(1, 6));
        let p1 = view.primary_cursor_screen_position(bounds, &font).unwrap();
        assert!(p1.x > p0.x);
        assert!((p1.y - (bounds.min_y() + 2.0 * font.line_height)).abs() < 0.01);

        // Cached variant reads last_render_bounds.
        assert!(view.last_primary_cursor_screen_position().is_none());
        *view.last_render_bounds.lock() = Some((bounds, font.clone()));
        assert_eq!(view.last_primary_cursor_screen_position(), Some(p1));

        // Zero-sized bounds returns None; tiny height clamps y inside bounds.
        assert!(view
            .primary_cursor_screen_position(Rect::zero(), &font)
            .is_none());
        let tiny = Rect::from_xywh(10.0, 20.0, 100.0, 4.0);
        let ptiny = view.primary_cursor_screen_position(tiny, &font).unwrap();
        assert!(ptiny.y <= tiny.max_y());
    }
}
