//! Multi-line commit message input state (backed by `TextInputState` helpers),
//! commit message history, subject-line character ruler/counter, selection, clipboard,
//! IME, and word-wrapping helpers for SCM.

use crate::text_input::TextInputState;
use rustcode_platform::os_ux::ClipboardBackend;
use rustcode_platform::render::{FontMetrics, ImeComposition, KeyCode, KeyEvent, Point, Rect};
use std::sync::Arc;

/// Outcome of handling a key event in the SCM commit input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CommitInputKeyOutcome {
    Ignored,
    Consumed,
    SubmitCommit,
    Blur,
}

/// Multi-line cursor, selection, history, character counter, scroll, drag, and IME state
/// for the SCM commit message input.
///
/// The text itself lives on `ScmView::commit_message` so callers and tests that read or mutate
/// `commit_message` directly continue to work without panics; [`Self::sync_external`] detects
/// external string mutations and keeps offsets valid on UTF-8 char boundaries.
pub(crate) struct CommitInputState {
    pub cursor: usize,
    pub selection_anchor: Option<usize>,
    pub scroll_x: f32,
    pub scroll_y: f32,
    pub dragging: bool,
    pub ime_composition: Option<ImeComposition>,
    pub clipboard: Option<Arc<dyn ClipboardBackend>>,
    /// Embedded single-line `TextInputState` mirror kept synchronized with the active line/buffer.
    pub text_input_state: TextInputState,
    /// Commit message history (oldest to newest) navigated with `Up`/`Down` at buffer boundaries.
    pub history: Vec<String>,
    pub history_index: Option<usize>,
    pub draft_before_history: String,
    /// Recommended Git subject line ruler limit (default: 72 chars; soft warning at 50).
    pub subject_limit: usize,
    pub subject_warn_limit: usize,
    last_synced_text: String,
    last_input_rect: Option<Rect>,
    last_font: Option<FontMetrics>,
}

impl Default for CommitInputState {
    fn default() -> Self {
        Self {
            cursor: 0,
            selection_anchor: None,
            scroll_x: 0.0,
            scroll_y: 0.0,
            dragging: false,
            ime_composition: None,
            clipboard: None,
            text_input_state: TextInputState::new(),
            history: Vec::new(),
            history_index: None,
            draft_before_history: String::new(),
            subject_limit: 72,
            subject_warn_limit: 50,
            last_synced_text: String::new(),
            last_input_rect: None,
            last_font: None,
        }
    }
}

impl CommitInputState {
    pub fn sync_external(&mut self, text: &str) {
        if self.last_synced_text != text {
            self.cursor = text.len();
            self.selection_anchor = None;
            self.ime_composition = None;
            self.last_synced_text = text.to_string();
            self.text_input_state.reset_to_end(text);
        } else {
            self.clamp_offsets(text);
        }
    }

    pub fn record_synced(&mut self, text: &str) {
        self.clamp_offsets(text);
        self.last_synced_text = text.to_string();
        self.text_input_state.sync(text);
    }

    pub fn record_commit_history(&mut self, committed_message: &str) {
        let trimmed = committed_message.trim();
        if !trimmed.is_empty()
            && self.history.last().map(String::as_str) != Some(trimmed)
        {
            self.history.push(trimmed.to_string());
            if self.history.len() > 50 {
                self.history.remove(0);
            }
        }
        self.history_index = None;
        self.draft_before_history.clear();
    }

    /// Character count of the commit subject line (first line).
    pub fn subject_char_count(text: &str) -> usize {
        text.split('\n').next().unwrap_or("").chars().count()
    }

    /// Remaining characters before the subject-line ruler limit (negative when exceeded).
    pub fn subject_chars_remaining(&self, text: &str) -> isize {
        self.subject_limit as isize - Self::subject_char_count(text) as isize
    }

    /// Formatted character ruler/counter label for the commit input footer.
    pub fn counter_label(&self, text: &str) -> String {
        let count = Self::subject_char_count(text);
        let lines = text.split('\n').count();
        if lines > 1 {
            format!("{}/{}  ({} lines)", count, self.subject_limit, lines)
        } else {
            format!("{}/{}", count, self.subject_limit)
        }
    }

    pub fn set_layout(&mut self, input_rect: Rect, font: &FontMetrics) {
        self.last_input_rect = Some(input_rect);
        self.last_font = Some(font.clone());
    }

    pub fn clamp_offsets(&mut self, text: &str) {
        self.cursor = clamp_char_boundary(text, self.cursor);
        if let Some(anchor) = self.selection_anchor {
            let clamped = clamp_char_boundary(text, anchor);
            if clamped == self.cursor {
                self.selection_anchor = None;
            } else {
                self.selection_anchor = Some(clamped);
            }
        }
    }

    pub fn effective_cursor(&self, text: &str) -> usize {
        if self.last_synced_text != text {
            text.len()
        } else {
            clamp_char_boundary(text, self.cursor)
        }
    }

    pub fn selection_range(&self, text: &str) -> Option<(usize, usize)> {
        if self.last_synced_text != text {
            return None;
        }
        let anchor = clamp_char_boundary(text, self.selection_anchor?);
        let cursor = clamp_char_boundary(text, self.cursor);
        if anchor == cursor {
            None
        } else if anchor < cursor {
            Some((anchor, cursor))
        } else {
            Some((cursor, anchor))
        }
    }

    pub fn clear_selection(&mut self) {
        self.selection_anchor = None;
    }

    pub fn select_all(&mut self, text: &str) {
        self.sync_external(text);
        if text.is_empty() {
            self.cursor = 0;
            self.selection_anchor = None;
        } else {
            self.selection_anchor = Some(0);
            self.cursor = text.len();
        }
    }

    pub fn reset_after_commit(&mut self) {
        self.cursor = 0;
        self.selection_anchor = None;
        self.scroll_x = 0.0;
        self.scroll_y = 0.0;
        self.dragging = false;
        self.ime_composition = None;
        self.history_index = None;
        self.draft_before_history.clear();
        self.last_synced_text.clear();
        self.text_input_state.reset_to_end("");
    }

    /// Returns `(line_index, byte_start_of_line, byte_offset_within_line)` for `byte_offset`.
    pub fn line_col_for_offset(text: &str, byte_offset: usize) -> (usize, usize, usize) {
        let clamped = clamp_char_boundary(text, byte_offset);
        let prefix = &text[..clamped];
        let line_idx = prefix.matches('\n').count();
        let line_start = prefix.rfind('\n').map_or(0, |i| i + 1);
        (line_idx, line_start, clamped.saturating_sub(line_start))
    }

    pub fn handle_mouse_down(
        &mut self,
        text: &str,
        pos: Point,
        input_rect: Rect,
        click_count: u32,
        shift: bool,
    ) {
        self.sync_external(text);
        self.ime_composition = None;
        let idx = self.hit_test_byte_offset(text, pos, input_rect);
        if click_count >= 3 {
            self.select_all(text);
            self.dragging = false;
            return;
        }
        if click_count == 2 {
            let (start, end) = word_bounds_at(text, idx);
            if start < end {
                self.selection_anchor = Some(start);
                self.cursor = end;
            } else {
                self.selection_anchor = None;
                self.cursor = idx;
            }
            self.dragging = false;
            return;
        }
        if shift {
            if self.selection_anchor.is_none() {
                self.selection_anchor = Some(self.cursor);
            }
            self.cursor = idx;
        } else {
            self.selection_anchor = None;
            self.cursor = idx;
        }
        self.dragging = true;
        self.clamp_offsets(text);
        self.ensure_cursor_visible(text, input_rect);
    }

    pub fn handle_mouse_move(&mut self, text: &str, pos: Point) -> bool {
        if !self.dragging {
            return false;
        }
        let Some(input_rect) = self.last_input_rect else {
            return false;
        };
        self.sync_external(text);
        let idx = self.hit_test_byte_offset(text, pos, input_rect);
        if self.selection_anchor.is_none() && idx != self.cursor {
            self.selection_anchor = Some(self.cursor);
        }
        self.cursor = idx;
        self.clamp_offsets(text);
        self.ensure_cursor_visible(text, input_rect);
        true
    }

    pub fn handle_mouse_up(&mut self) -> bool {
        if self.dragging {
            self.dragging = false;
            true
        } else {
            false
        }
    }

    pub fn handle_ime_preedit(
        &mut self,
        text: &str,
        preedit: String,
        cursor: Option<(usize, usize)>,
    ) {
        self.sync_external(text);
        if preedit.is_empty() {
            self.ime_composition = None;
        } else {
            self.ime_composition = Some(ImeComposition::new(preedit, cursor));
        }
    }

    pub fn handle_ime_commit(&mut self, text: &mut String, committed: &str) {
        self.sync_external(text);
        self.ime_composition = None;
        let sanitized = sanitize_commit_paste(committed);
        if !sanitized.is_empty() {
            self.insert_str(text, &sanitized);
        }
    }

    fn navigate_history(&mut self, text: &mut String, older: bool) -> bool {
        if self.history.is_empty() {
            return false;
        }
        if older {
            let next = match self.history_index {
                None => {
                    self.draft_before_history = text.clone();
                    self.history.len() - 1
                }
                Some(0) => 0,
                Some(i) => i - 1,
            };
            self.history_index = Some(next);
            *text = self.history[next].clone();
            self.cursor = text.len();
            self.selection_anchor = None;
            self.record_synced(text);
            true
        } else if let Some(i) = self.history_index {
            if i + 1 < self.history.len() {
                self.history_index = Some(i + 1);
                *text = self.history[i + 1].clone();
            } else {
                self.history_index = None;
                *text = std::mem::take(&mut self.draft_before_history);
            }
            self.cursor = text.len();
            self.selection_anchor = None;
            self.record_synced(text);
            true
        } else {
            false
        }
    }

    fn move_vertical(&mut self, text: &mut String, up: bool, shift: bool) -> bool {
        let lines: Vec<(usize, &str)> = {
            let mut v = Vec::new();
            let mut offset = 0usize;
            for part in text.split('\n') {
                v.push((offset, part));
                offset += part.len() + 1;
            }
            v
        };
        let (cur_line, cur_line_start, col_bytes) = Self::line_col_for_offset(text, self.cursor);
        let cur_chars = text[cur_line_start..cur_line_start + col_bytes]
            .chars()
            .count();

        if up {
            if cur_line == 0 {
                if !shift {
                    return self.navigate_history(text, true);
                }
                self.move_cursor(text, 0, shift);
                return true;
            }
            let (prev_start, prev_str) = lines[cur_line - 1];
            let byte_in_line = prev_str
                .char_indices()
                .nth(cur_chars)
                .map(|(b, _)| b)
                .unwrap_or(prev_str.len());
            self.move_cursor(text, prev_start + byte_in_line, shift);
            true
        } else {
            if cur_line + 1 >= lines.len() {
                if !shift {
                    return self.navigate_history(text, false);
                }
                self.move_cursor(text, text.len(), shift);
                return true;
            }
            let (next_start, next_str) = lines[cur_line + 1];
            let byte_in_line = next_str
                .char_indices()
                .nth(cur_chars)
                .map(|(b, _)| b)
                .unwrap_or(next_str.len());
            self.move_cursor(text, next_start + byte_in_line, shift);
            true
        }
    }

    pub fn handle_key_down(&mut self, text: &mut String, key: &KeyEvent) -> CommitInputKeyOutcome {
        self.sync_external(text);

        let primary_mod = key.modifiers.ctrl || key.modifiers.meta;

        // Ctrl+Enter / Cmd+Enter submits commit
        if primary_mod && !key.modifiers.alt && key.key == KeyCode::Enter {
            self.ime_composition = None;
            return CommitInputKeyOutcome::SubmitCommit;
        }

        // Clipboard and selection shortcuts (Ctrl/Cmd + A/C/X/V)
        if primary_mod && !key.modifiers.alt {
            match key.key {
                KeyCode::Char('a') | KeyCode::Char('A') => {
                    self.select_all(text);
                    return CommitInputKeyOutcome::Consumed;
                }
                KeyCode::Char('c') | KeyCode::Char('C') => {
                    if let Some((start, end)) = self.selection_range(text) {
                        self.write_clipboard(&text[start..end]);
                    }
                    return CommitInputKeyOutcome::Consumed;
                }
                KeyCode::Char('x') | KeyCode::Char('X') => {
                    if let Some((start, end)) = self.selection_range(text) {
                        let copied = text[start..end].to_string();
                        self.write_clipboard(&copied);
                        self.delete_selection(text);
                        self.record_synced(text);
                        self.ensure_visible_if_known(text);
                    }
                    return CommitInputKeyOutcome::Consumed;
                }
                KeyCode::Char('v') | KeyCode::Char('V') => {
                    if let Some(pasted) = self.read_clipboard() {
                        let sanitized = sanitize_commit_paste(&pasted);
                        if !sanitized.is_empty() {
                            self.insert_str(text, &sanitized);
                        }
                    }
                    return CommitInputKeyOutcome::Consumed;
                }
                KeyCode::Backspace => {
                    self.ime_composition = None;
                    if !self.delete_selection(text) && self.cursor > 0 {
                        let prev = prev_word_boundary(text, self.cursor);
                        text.drain(prev..self.cursor);
                        self.cursor = prev;
                    }
                    self.record_synced(text);
                    self.ensure_visible_if_known(text);
                    return CommitInputKeyOutcome::Consumed;
                }
                KeyCode::Delete => {
                    self.ime_composition = None;
                    if !self.delete_selection(text) && self.cursor < text.len() {
                        let next = next_word_boundary(text, self.cursor);
                        text.drain(self.cursor..next);
                    }
                    self.record_synced(text);
                    self.ensure_visible_if_known(text);
                    return CommitInputKeyOutcome::Consumed;
                }
                KeyCode::ArrowLeft => {
                    let target = prev_word_boundary(text, self.cursor);
                    self.move_cursor(text, target, key.modifiers.shift);
                    return CommitInputKeyOutcome::Consumed;
                }
                KeyCode::ArrowRight => {
                    let target = next_word_boundary(text, self.cursor);
                    self.move_cursor(text, target, key.modifiers.shift);
                    return CommitInputKeyOutcome::Consumed;
                }
                KeyCode::ArrowUp => {
                    self.navigate_history(text, true);
                    return CommitInputKeyOutcome::Consumed;
                }
                KeyCode::ArrowDown => {
                    self.navigate_history(text, false);
                    return CommitInputKeyOutcome::Consumed;
                }
                _ => return CommitInputKeyOutcome::Ignored,
            }
        }

        match key.key {
            KeyCode::Enter if !key.modifiers.alt => {
                // Multi-line commit message newline
                self.insert_str(text, "\n");
                CommitInputKeyOutcome::Consumed
            }
            KeyCode::ArrowUp if !key.modifiers.alt => {
                self.move_vertical(text, true, key.modifiers.shift);
                CommitInputKeyOutcome::Consumed
            }
            KeyCode::ArrowDown if !key.modifiers.alt => {
                self.move_vertical(text, false, key.modifiers.shift);
                CommitInputKeyOutcome::Consumed
            }
            KeyCode::Escape => {
                self.ime_composition = None;
                if self.selection_anchor.is_some() {
                    self.selection_anchor = None;
                    CommitInputKeyOutcome::Consumed
                } else {
                    CommitInputKeyOutcome::Blur
                }
            }
            KeyCode::Backspace => {
                self.ime_composition = None;
                if !self.delete_selection(text) && self.cursor > 0 {
                    let prev = prev_char_boundary(text, self.cursor);
                    text.drain(prev..self.cursor);
                    self.cursor = prev;
                }
                self.history_index = None;
                self.record_synced(text);
                self.ensure_visible_if_known(text);
                CommitInputKeyOutcome::Consumed
            }
            KeyCode::Delete => {
                self.ime_composition = None;
                if !self.delete_selection(text) && self.cursor < text.len() {
                    let next = next_char_boundary(text, self.cursor);
                    text.drain(self.cursor..next);
                }
                self.history_index = None;
                self.record_synced(text);
                self.ensure_visible_if_known(text);
                CommitInputKeyOutcome::Consumed
            }
            KeyCode::ArrowLeft => {
                let target = if !key.modifiers.shift {
                    if let Some((start, _)) = self.selection_range(text) {
                        start
                    } else {
                        prev_char_boundary(text, self.cursor)
                    }
                } else {
                    prev_char_boundary(text, self.cursor)
                };
                self.move_cursor(text, target, key.modifiers.shift);
                CommitInputKeyOutcome::Consumed
            }
            KeyCode::ArrowRight => {
                let target = if !key.modifiers.shift {
                    if let Some((_, end)) = self.selection_range(text) {
                        end
                    } else {
                        next_char_boundary(text, self.cursor)
                    }
                } else {
                    next_char_boundary(text, self.cursor)
                };
                self.move_cursor(text, target, key.modifiers.shift);
                CommitInputKeyOutcome::Consumed
            }
            KeyCode::Home => {
                let (_, line_start, _) = Self::line_col_for_offset(text, self.cursor);
                self.move_cursor(text, line_start, key.modifiers.shift);
                CommitInputKeyOutcome::Consumed
            }
            KeyCode::End => {
                let clamped = clamp_char_boundary(text, self.cursor);
                let line_end = text[clamped..]
                    .find('\n')
                    .map_or(text.len(), |rel| clamped + rel);
                self.move_cursor(text, line_end, key.modifiers.shift);
                CommitInputKeyOutcome::Consumed
            }
            KeyCode::Space if !key.modifiers.alt => {
                self.insert_str(text, " ");
                CommitInputKeyOutcome::Consumed
            }
            KeyCode::Char(c) if !key.modifiers.alt => {
                if let Some(ref inserted) = key.text {
                    let sanitized = sanitize_commit_paste(inserted);
                    if !sanitized.is_empty() {
                        self.insert_str(text, &sanitized);
                        return CommitInputKeyOutcome::Consumed;
                    }
                }
                let ch = if key.modifiers.shift {
                    c.to_uppercase().to_string()
                } else {
                    c.to_string()
                };
                self.insert_str(text, &ch);
                CommitInputKeyOutcome::Consumed
            }
            _ => {
                if !key.modifiers.alt {
                    if let Some(ref inserted) = key.text {
                        let sanitized = sanitize_commit_paste(inserted);
                        if !sanitized.is_empty() {
                            self.insert_str(text, &sanitized);
                            return CommitInputKeyOutcome::Consumed;
                        }
                    }
                }
                CommitInputKeyOutcome::Ignored
            }
        }
    }

    pub fn insert_str(&mut self, text: &mut String, inserted: &str) {
        self.sync_external(text);
        self.ime_composition = None;
        self.history_index = None;
        self.delete_selection(text);
        let pos = clamp_char_boundary(text, self.cursor);
        text.insert_str(pos, inserted);
        self.cursor = pos + inserted.len();
        self.selection_anchor = None;
        self.record_synced(text);
        self.ensure_visible_if_known(text);
    }

    fn delete_selection(&mut self, text: &mut String) -> bool {
        if let Some((start, end)) = self.selection_range(text) {
            text.drain(start..end);
            self.cursor = start;
            self.selection_anchor = None;
            true
        } else {
            false
        }
    }

    fn move_cursor(&mut self, text: &str, target: usize, extend_selection: bool) {
        self.ime_composition = None;
        let target = clamp_char_boundary(text, target);
        if extend_selection {
            if self.selection_anchor.is_none() {
                self.selection_anchor = Some(self.cursor);
            }
            self.cursor = target;
            if self.selection_anchor == Some(self.cursor) {
                self.selection_anchor = None;
            }
        } else {
            self.cursor = target;
            self.selection_anchor = None;
        }
        self.ensure_visible_if_known(text);
    }

    fn read_clipboard(&self) -> Option<String> {
        self.clipboard.as_ref()?.read_text().ok()
    }

    fn write_clipboard(&self, content: &str) {
        if let Some(cb) = &self.clipboard {
            let _ = cb.write_text(content);
        }
    }

    /// Computes horizontal scroll offset for the active line so the cursor stays visible.
    pub fn compute_scroll_x(
        &self,
        text: &str,
        font: &FontMetrics,
        font_size: f32,
        inner_w: f32,
    ) -> f32 {
        if inner_w <= 1.0 {
            return 0.0;
        }
        let cursor = self.effective_cursor(text);
        let (_, line_start, col_bytes) = Self::line_col_for_offset(text, cursor);
        let line_end = text[line_start..]
            .find('\n')
            .map_or(text.len(), |rel| line_start + rel);
        let active_line = &text[line_start..line_end];
        let cursor_w = font.text_width_sized(&active_line[..col_bytes.min(active_line.len())], font_size);
        let total_w = font.text_width_sized(active_line, font_size);
        let max_scroll = (total_w - inner_w + 4.0).max(0.0);
        let mut scroll = self.scroll_x.clamp(0.0, max_scroll);
        if cursor_w < scroll {
            scroll = (cursor_w - 8.0).max(0.0);
        } else if cursor_w > scroll + inner_w - 4.0 {
            scroll = (cursor_w - inner_w + 8.0).clamp(0.0, max_scroll);
        }
        scroll
    }

    fn ensure_visible_if_known(&mut self, text: &str) {
        if let Some(rect) = self.last_input_rect {
            self.ensure_cursor_visible(text, rect);
        }
    }

    fn ensure_cursor_visible(&mut self, text: &str, input_rect: Rect) {
        if let Some(font) = self.last_font.clone() {
            let inner_w = (input_rect.width() - 16.0).max(1.0);
            let font_size = font.font_size * 0.9;
            self.scroll_x = self.compute_scroll_x(text, &font, font_size, inner_w);
            let line_h = (font.line_height * 0.95).max(16.0);
            let (cur_line, _, _) = Self::line_col_for_offset(text, self.effective_cursor(text));
            let inner_h = (input_rect.height() - 12.0).max(line_h);
            let cursor_y = cur_line as f32 * line_h;
            if cursor_y < self.scroll_y {
                self.scroll_y = cursor_y;
            } else if cursor_y + line_h > self.scroll_y + inner_h {
                self.scroll_y = (cursor_y + line_h - inner_h).max(0.0);
            }
        }
    }

    fn hit_test_byte_offset(&self, text: &str, pos: Point, input_rect: Rect) -> usize {
        if text.is_empty() {
            return 0;
        }
        let font = self
            .last_font
            .clone()
            .unwrap_or_else(FontMetrics::default_monospace);
        let font_size = font.font_size * 0.9;
        let line_h = (font.line_height * 0.95).max(16.0);

        let lines: Vec<(usize, &str)> = {
            let mut v = Vec::new();
            let mut offset = 0usize;
            for part in text.split('\n') {
                v.push((offset, part));
                offset += part.len() + 1;
            }
            v
        };
        let rel_y = (pos.y - (input_rect.min_y() + 4.0) + self.scroll_y).max(0.0);
        let line_idx = ((rel_y / line_h).floor() as usize).min(lines.len().saturating_sub(1));
        let (line_start, line_str) = lines[line_idx];

        let inner_w = (input_rect.width() - 16.0).max(1.0);
        let scroll = self.compute_scroll_x(text, &font, font_size, inner_w);
        let rel_x = (pos.x - (input_rect.min_x() + 8.0) + scroll).max(0.0);

        let mut best_idx = 0usize;
        let mut prev_w = 0.0f32;
        for (idx, ch) in line_str.char_indices() {
            let end = idx + ch.len_utf8();
            let w = font.text_width_sized(&line_str[..end], font_size);
            let mid = (prev_w + w) * 0.5;
            if rel_x < mid {
                return line_start + best_idx;
            }
            best_idx = end;
            prev_w = w;
        }
        line_start + line_str.len()
    }
}

/// Sanitize pasted or IME-committed text for the multi-line commit message input.
/// Strips trailing CR/LF, normalizes internal CRLF/CR to `\n`, converts tabs to spaces,
/// and strips non-newline control characters.
pub(crate) fn sanitize_commit_paste(raw: &str) -> String {
    let trimmed_end = raw.trim_end_matches(['\r', '\n']);
    let mut out = String::with_capacity(trimmed_end.len());
    let mut prev_was_cr = false;
    for ch in trimmed_end.chars() {
        match ch {
            '\r' => {
                out.push('\n');
                prev_was_cr = true;
            }
            '\n' => {
                if !prev_was_cr {
                    out.push('\n');
                }
                prev_was_cr = false;
            }
            '\t' => {
                out.push(' ');
                prev_was_cr = false;
            }
            c if c.is_control() => {
                prev_was_cr = false;
            }
            c => {
                out.push(c);
                prev_was_cr = false;
            }
        }
    }
    out
}

/// Word-wraps `text` into lines fitting within `max_width` pixels using `font` at `font_size`.
pub(crate) fn wrap_text_lines(
    text: &str,
    max_width: f32,
    font: &FontMetrics,
    font_size: f32,
) -> Vec<String> {
    if max_width <= 8.0 {
        return vec![text.to_string()];
    }
    let fits = |s: &str| font.text_width_sized(s, font_size) <= max_width;
    let mut lines = Vec::new();
    for paragraph in text.split('\n') {
        if paragraph.is_empty() {
            lines.push(String::new());
            continue;
        }
        let mut current = String::new();
        for word in paragraph.split_whitespace() {
            let candidate = if current.is_empty() {
                word.to_string()
            } else {
                format!("{current} {word}")
            };
            if fits(&candidate) {
                current = candidate;
                continue;
            }
            if !current.is_empty() {
                lines.push(std::mem::take(&mut current));
            }
            if fits(word) {
                current = word.to_string();
            } else {
                for ch in word.chars() {
                    current.push(ch);
                    if !fits(&current) && current.chars().count() > 1 {
                        current.pop();
                        lines.push(std::mem::replace(&mut current, ch.to_string()));
                    }
                }
            }
        }
        if !current.is_empty() {
            lines.push(current);
        }
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

fn clamp_char_boundary(text: &str, mut idx: usize) -> usize {
    if idx >= text.len() {
        return text.len();
    }
    while idx > 0 && !text.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

fn prev_char_boundary(text: &str, idx: usize) -> usize {
    let idx = clamp_char_boundary(text, idx);
    if idx == 0 {
        return 0;
    }
    text[..idx]
        .char_indices()
        .next_back()
        .map(|(i, _)| i)
        .unwrap_or(0)
}

fn next_char_boundary(text: &str, idx: usize) -> usize {
    let idx = clamp_char_boundary(text, idx);
    if idx >= text.len() {
        return text.len();
    }
    let ch = text[idx..].chars().next().unwrap();
    idx + ch.len_utf8()
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn prev_word_boundary(text: &str, idx: usize) -> usize {
    let idx = clamp_char_boundary(text, idx);
    let prefix = &text[..idx];
    let mut iter = prefix.char_indices().rev().peekable();
    while let Some(&(_, ch)) = iter.peek() {
        if is_word_char(ch) {
            break;
        }
        iter.next();
    }
    let mut boundary = 0usize;
    for (i, ch) in iter {
        if !is_word_char(ch) {
            boundary = i + ch.len_utf8();
            break;
        }
    }
    boundary
}

fn next_word_boundary(text: &str, idx: usize) -> usize {
    let idx = clamp_char_boundary(text, idx);
    let suffix = &text[idx..];
    let mut iter = suffix.char_indices().peekable();
    while let Some(&(_, ch)) = iter.peek() {
        if is_word_char(ch) {
            break;
        }
        iter.next();
    }
    while let Some(&(i, ch)) = iter.peek() {
        if !is_word_char(ch) {
            return idx + i;
        }
        iter.next();
    }
    text.len()
}

fn word_bounds_at(text: &str, idx: usize) -> (usize, usize) {
    let idx = clamp_char_boundary(text, idx);
    if text.is_empty() {
        return (0, 0);
    }
    let probe = if idx < text.len() {
        idx
    } else {
        prev_char_boundary(text, idx)
    };
    let Some(ch) = text[probe..].chars().next() else {
        return (idx, idx);
    };
    let want_word = is_word_char(ch);
    let mut start = probe;
    for (i, c) in text[..probe].char_indices().rev() {
        if is_word_char(c) == want_word {
            start = i;
        } else {
            break;
        }
    }
    let mut end = probe + ch.len_utf8();
    for (rel, c) in text[end..].char_indices() {
        if is_word_char(c) == want_word {
            end = probe + ch.len_utf8() + rel + c.len_utf8();
        } else {
            break;
        }
    }
    (start, end)
}
