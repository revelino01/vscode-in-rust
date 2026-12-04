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
    fn selected_line_blocks(&self) -> Vec<(usize, usize)> {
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
    }

    /// `editor.action.deleteLines` (Ctrl+Shift+K).
    pub fn delete_lines(&mut self) -> bool {
        self.preferred_visual_col = None;
        self.auto_closed_offsets.clear();
        let column = self.primary_position().column;
        let blocks = self.selected_line_blocks();
        let Some(&(target_line, _)) = blocks.first() else {
            return false;
        };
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
        let position = {
            let buf = self.buffer.read();
            let line = target_line.min(buf.line_count().saturating_sub(1));
            let content = buf.get_line_content(line).unwrap_or_default();
            Position::new(line, clamp_utf16_col(&content, column))
        };
        self.cursor_state.clear_secondary_cursors();
        self.cursor_state.set_primary(position);
        true
    }

    /// `editor.action.indentLines`: indent every selected line by one unit.
    pub fn indent_lines(&mut self) -> bool {
        self.preferred_visual_col = None;
        self.auto_closed_offsets.clear();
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
        while let Some(previous) = self.selection_history.pop() {
            if previous == self.cursor_state.selections {
                continue;
            }
            let buf = self.buffer.read();
            self.cursor_state.selections = previous
                .iter()
                .map(|sel| clamp_selection_to_buffer(&buf, sel))
                .collect();
            return true;
        }
        false
    }

    /// Rectangular selection between two corners (Shift+Alt+drag).
    pub fn select_column(&mut self, anchor: Position, target: Position) {
        let selections: Vec<Selection> = {
            let buf = self.buffer.read();
            let first = anchor.line.min(target.line);
            let last = anchor
                .line
                .max(target.line)
                .min(buf.line_count().saturating_sub(1));
            let mut selections: Vec<Selection> = (first..=last)
                .map(|line| {
                    let content = buf.get_line_content(line).unwrap_or_default();
                    Selection::new(
                        Position::new(line, clamp_utf16_col(&content, anchor.column)),
                        Position::new(line, clamp_utf16_col(&content, target.column)),
                    )
                })
                .collect();
            // The row under the pointer is the primary cursor.
            if target.line >= anchor.line {
                selections.reverse();
            }
            selections
        };
        if !selections.is_empty() {
            self.cursor_state.selections = selections;
        }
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
}
