//! In-editor Find and Replace widget, match engine, text-input editing state,
//! replace escapes, case preservation, history, and layout/rendering helpers.

#![forbid(unsafe_code)]

use crate::cursor::{Position, Range, Selection};
use crate::model::piece_table::PieceTable;
use regex::{Captures, Regex, RegexBuilder};
use rustcode_platform::accessibility::{AccessibleNode, AccessibleRole};
use rustcode_platform::render::{
    render_ime_preedit, FontMetrics, GlyphRun, ImeComposition, KeyCode, KeyEvent, Point, Quad,
    Rect, Rgba, Scene, Shadow, WorkbenchThemeStyles,
};
use std::collections::BTreeMap;

/// Default maximum match count per search (mirrors VS Code's `MATCHES_LIMIT`).
pub const DEFAULT_MAX_FIND_MATCHES: usize = 19_999;
/// Default maximum entries retained in find/replace history stacks.
pub const DEFAULT_MAX_HISTORY: usize = 50;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FindReplaceFocus {
    #[default]
    FindInput,
    ReplaceInput,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FindMatch {
    /// UTF-8 byte offset of match start in `PieceTable`.
    pub start_offset: usize,
    /// UTF-8 byte offset of match end in `PieceTable`.
    pub end_offset: usize,
    /// Line/column range (UTF-16 columns).
    pub range: Range,
}

/// Marker entry generated for minimap & overview-ruler match ticks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FindMatchMarker {
    pub line: usize,
    pub start_col: usize,
    pub end_col: usize,
    pub is_current: bool,
}

/// Legacy click-target enum preserved with its exact variants for exhaustive callers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FindReplaceClickTarget {
    Widget,
    FindInput,
    ReplaceInput,
    MatchCase,
    WholeWord,
    Regex,
    PrevMatch,
    NextMatch,
    Close,
    ReplaceOne,
    ReplaceAll,
}

/// Extended interactive action enum covering all M4.4 Find/Replace controls & shortcuts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FindReplaceAction {
    Widget,
    FindInput,
    ReplaceInput,
    MatchCase,
    WholeWord,
    Regex,
    FindInSelection,
    PreserveCase,
    PrevMatch,
    NextMatch,
    SelectAllMatches,
    Close,
    ReplaceOne,
    ReplaceAll,
    ToggleReplace,
}

/// Outcome returned by `FindReplaceWidget::handle_key_event`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FindReplaceKeyOutcome {
    pub consumed: bool,
    pub query_changed: bool,
    pub replacement_changed: bool,
    pub action: Option<FindReplaceAction>,
}

/// `TextInputState`-compatible editing state (caret, selection, word & kill ops) operating
/// against an external `String` so `FindReplaceWidget::{query, replacement}` remain the
/// single source of truth even when mutated externally.
#[derive(Debug, Clone, Default)]
pub struct FindInputState {
    cursor: usize,
    anchor: usize,
    synced_text: String,
}

impl FindInputState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Synchronize caret/selection if the external `text` changed outside `FindInputState`.
    pub fn sync(&mut self, text: &str) {
        if self.synced_text != text {
            self.cursor = text.len();
            self.anchor = text.len();
            self.synced_text.clear();
            self.synced_text.push_str(text);
        } else {
            self.cursor = clamp_char_boundary(text, self.cursor);
            self.anchor = clamp_char_boundary(text, self.anchor);
        }
    }

    pub fn reset_to_end(&mut self, text: &str) {
        self.cursor = text.len();
        self.anchor = text.len();
        self.synced_text.clear();
        self.synced_text.push_str(text);
    }

    pub fn select_all(&mut self, text: &str) {
        self.sync(text);
        self.anchor = 0;
        self.cursor = text.len();
    }

    pub fn collapse_selection(&mut self, text: &str) {
        self.sync(text);
        self.anchor = self.cursor;
    }

    pub fn cursor(&self, text: &str) -> usize {
        if self.synced_text != text {
            text.len()
        } else {
            clamp_char_boundary(text, self.cursor)
        }
    }

    pub fn selection_range(&self, text: &str) -> (usize, usize) {
        if self.synced_text != text {
            let end = text.len();
            return (end, end);
        }
        let a = clamp_char_boundary(text, self.anchor);
        let c = clamp_char_boundary(text, self.cursor);
        if a <= c { (a, c) } else { (c, a) }
    }

    pub fn has_selection(&self, text: &str) -> bool {
        let (s, e) = self.selection_range(text);
        s < e
    }

    pub fn selected_text<'a>(&self, text: &'a str) -> &'a str {
        let (s, e) = self.selection_range(text);
        &text[s..e]
    }

    pub fn set_cursor(&mut self, text: &str, offset: usize, extend: bool) {
        self.sync(text);
        let clamped = clamp_char_boundary(text, offset);
        self.cursor = clamped;
        if !extend {
            self.anchor = clamped;
        }
    }

    pub fn replace_selection_with(&mut self, text: &mut String, insertion: &str) -> bool {
        self.sync(text);
        let (s, e) = self.selection_range(text);
        if s == e && insertion.is_empty() {
            return false;
        }
        text.replace_range(s..e, insertion);
        let next = s + insertion.len();
        self.cursor = next;
        self.anchor = next;
        self.synced_text.clear();
        self.synced_text.push_str(text);
        true
    }

    pub fn move_left(&mut self, text: &str, extend: bool) {
        self.sync(text);
        if !extend && self.has_selection(text) {
            let (s, _) = self.selection_range(text);
            self.cursor = s;
            self.anchor = s;
            return;
        }
        self.cursor = prev_char_boundary(text, self.cursor);
        if !extend {
            self.anchor = self.cursor;
        }
    }

    pub fn move_right(&mut self, text: &str, extend: bool) {
        self.sync(text);
        if !extend && self.has_selection(text) {
            let (_, e) = self.selection_range(text);
            self.cursor = e;
            self.anchor = e;
            return;
        }
        self.cursor = next_char_boundary(text, self.cursor);
        if !extend {
            self.anchor = self.cursor;
        }
    }

    pub fn move_word_left(&mut self, text: &str, extend: bool) {
        self.sync(text);
        self.cursor = prev_word_boundary(text, self.cursor);
        if !extend {
            self.anchor = self.cursor;
        }
    }

    pub fn move_word_right(&mut self, text: &str, extend: bool) {
        self.sync(text);
        self.cursor = next_word_boundary(text, self.cursor);
        if !extend {
            self.anchor = self.cursor;
        }
    }

    pub fn move_home(&mut self, text: &str, extend: bool) {
        self.sync(text);
        let line_start = text[..self.cursor]
            .rfind('\n')
            .map_or(0, |idx| idx + 1);
        self.cursor = line_start;
        if !extend {
            self.anchor = self.cursor;
        }
    }

    pub fn move_end(&mut self, text: &str, extend: bool) {
        self.sync(text);
        let line_end = text[self.cursor..]
            .find('\n')
            .map_or(text.len(), |rel| self.cursor + rel);
        self.cursor = line_end;
        if !extend {
            self.anchor = self.cursor;
        }
    }

    pub fn backspace(&mut self, text: &mut String) -> bool {
        self.sync(text);
        if self.has_selection(text) {
            return self.replace_selection_with(text, "");
        }
        if self.cursor == 0 {
            return false;
        }
        let prev = prev_char_boundary(text, self.cursor);
        text.replace_range(prev..self.cursor, "");
        self.cursor = prev;
        self.anchor = prev;
        self.synced_text.clear();
        self.synced_text.push_str(text);
        true
    }

    pub fn delete_forward(&mut self, text: &mut String) -> bool {
        self.sync(text);
        if self.has_selection(text) {
            return self.replace_selection_with(text, "");
        }
        if self.cursor >= text.len() {
            return false;
        }
        let next = next_char_boundary(text, self.cursor);
        text.replace_range(self.cursor..next, "");
        self.anchor = self.cursor;
        self.synced_text.clear();
        self.synced_text.push_str(text);
        true
    }

    pub fn delete_word_backward(&mut self, text: &mut String) -> bool {
        self.sync(text);
        if self.has_selection(text) {
            return self.replace_selection_with(text, "");
        }
        if self.cursor == 0 {
            return false;
        }
        let start = prev_word_boundary(text, self.cursor);
        text.replace_range(start..self.cursor, "");
        self.cursor = start;
        self.anchor = start;
        self.synced_text.clear();
        self.synced_text.push_str(text);
        true
    }

    pub fn delete_word_forward(&mut self, text: &mut String) -> bool {
        self.sync(text);
        if self.has_selection(text) {
            return self.replace_selection_with(text, "");
        }
        if self.cursor >= text.len() {
            return false;
        }
        let end = next_word_boundary(text, self.cursor);
        text.replace_range(self.cursor..end, "");
        self.anchor = self.cursor;
        self.synced_text.clear();
        self.synced_text.push_str(text);
        true
    }

    /// Kill from cursor to end of current line (or entire line break if at EOL).
    pub fn kill_to_end(&mut self, text: &mut String) -> bool {
        self.sync(text);
        if self.cursor >= text.len() {
            return false;
        }
        let end = match text[self.cursor..].find('\n') {
            Some(0) => self.cursor + 1,
            Some(rel) => self.cursor + rel,
            None => text.len(),
        };
        text.replace_range(self.cursor..end, "");
        self.anchor = self.cursor;
        self.synced_text.clear();
        self.synced_text.push_str(text);
        true
    }

    /// Kill from start of current line to cursor.
    pub fn kill_to_start(&mut self, text: &mut String) -> bool {
        self.sync(text);
        if self.cursor == 0 {
            return false;
        }
        let start = text[..self.cursor]
            .rfind('\n')
            .map_or(0, |idx| idx + 1);
        let del_start = if start == self.cursor {
            prev_char_boundary(text, self.cursor)
        } else {
            start
        };
        text.replace_range(del_start..self.cursor, "");
        self.cursor = del_start;
        self.anchor = del_start;
        self.synced_text.clear();
        self.synced_text.push_str(text);
        true
    }
}

#[derive(Debug, Clone)]
pub struct FindReplaceLayout {
    pub widget_rect: Rect,
    pub find_input_rect: Rect,
    pub case_rect: Rect,
    pub whole_word_rect: Rect,
    pub regex_rect: Rect,
    pub find_in_selection_rect: Rect,
    pub status_rect: Rect,
    pub prev_rect: Rect,
    pub next_rect: Rect,
    pub close_rect: Rect,
    pub replace_input_rect: Option<Rect>,
    pub preserve_case_rect: Option<Rect>,
    pub replace_one_rect: Option<Rect>,
    pub replace_all_rect: Option<Rect>,
}

#[derive(Debug, Clone)]
pub struct FindReplaceWidget {
    pub is_visible: bool,
    pub show_replace: bool,
    pub query: String,
    pub replacement: String,
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub is_regex: bool,
    pub find_in_selection: bool,
    pub preserve_case: bool,
    pub selection_scope: Option<Range>,
    pub focus: FindReplaceFocus,
    pub matches: Vec<FindMatch>,
    pub current_match: Option<usize>,
    pub error: Option<String>,
    pub search_origin_offset: usize,
    pub ime_composition: Option<ImeComposition>,
    /// Text-input caret/selection state for the Find query box.
    pub find_input: FindInputState,
    /// Text-input caret/selection state for the Replace input box.
    pub replace_input: FindInputState,
    /// Maximum matches collected per `compute_matches` run.
    pub max_matches: usize,
    /// `true` when `compute_matches` stopped early at `max_matches`.
    pub match_limit_reached: bool,
    /// Find query history (oldest -> newest).
    pub find_history: Vec<String>,
    /// Replacement string history (oldest -> newest).
    pub replace_history: Vec<String>,
    pub max_history: usize,
    find_history_cursor: Option<usize>,
    find_history_draft: Option<String>,
    replace_history_cursor: Option<usize>,
    replace_history_draft: Option<String>,
}

impl Default for FindReplaceWidget {
    fn default() -> Self {
        Self {
            is_visible: false,
            show_replace: false,
            query: String::new(),
            replacement: String::new(),
            case_sensitive: false,
            whole_word: false,
            is_regex: false,
            find_in_selection: false,
            preserve_case: false,
            selection_scope: None,
            focus: FindReplaceFocus::FindInput,
            matches: Vec::new(),
            current_match: None,
            error: None,
            search_origin_offset: 0,
            ime_composition: None,
            find_input: FindInputState::new(),
            replace_input: FindInputState::new(),
            max_matches: DEFAULT_MAX_FIND_MATCHES,
            match_limit_reached: false,
            find_history: Vec::new(),
            replace_history: Vec::new(),
            max_history: DEFAULT_MAX_HISTORY,
            find_history_cursor: None,
            find_history_draft: None,
            replace_history_cursor: None,
            replace_history_draft: None,
        }
    }
}

impl FindReplaceWidget {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn open_find(&mut self, prefill: Option<String>, origin_offset: usize) {
        let was_visible = self.is_visible;
        self.is_visible = true;
        self.show_replace = false;
        self.focus = FindReplaceFocus::FindInput;
        self.search_origin_offset = origin_offset;
        self.find_history_cursor = None;
        self.find_history_draft = None;
        if let Some(seed) = prefill {
            self.query = seed;
            self.find_input.select_all(&self.query);
            self.error = None;
        } else if !was_visible {
            self.query.clear();
            self.find_input.reset_to_end(&self.query);
            self.error = None;
            self.matches.clear();
            self.current_match = None;
            self.match_limit_reached = false;
        }
    }

    pub fn open_replace(&mut self, prefill: Option<String>, origin_offset: usize) {
        let was_visible = self.is_visible;
        self.is_visible = true;
        self.show_replace = true;
        self.focus = FindReplaceFocus::FindInput;
        self.search_origin_offset = origin_offset;
        self.find_history_cursor = None;
        self.find_history_draft = None;
        self.replace_history_cursor = None;
        self.replace_history_draft = None;
        if let Some(seed) = prefill {
            self.query = seed;
            self.find_input.select_all(&self.query);
            self.error = None;
        } else if !was_visible {
            self.query.clear();
            self.find_input.reset_to_end(&self.query);
            self.error = None;
            self.matches.clear();
            self.current_match = None;
            self.match_limit_reached = false;
        }
    }

    pub fn close(&mut self) {
        self.push_find_history();
        self.push_replace_history();
        self.is_visible = false;
        self.query.clear();
        self.replacement.clear();
        self.find_input.reset_to_end(&self.query);
        self.replace_input.reset_to_end(&self.replacement);
        self.matches.clear();
        self.current_match = None;
        self.match_limit_reached = false;
        self.find_in_selection = false;
        self.selection_scope = None;
        self.error = None;
        self.focus = FindReplaceFocus::FindInput;
        self.ime_composition = None;
        self.find_history_cursor = None;
        self.find_history_draft = None;
        self.replace_history_cursor = None;
        self.replace_history_draft = None;
    }

    /// Configure the maximum number of matches returned per search.
    pub fn set_max_matches(&mut self, limit: usize) {
        self.max_matches = limit.max(1);
    }

    /// Set or clear Find in Selection (`Alt+L`) with an optional selection range.
    pub fn set_find_in_selection(&mut self, enabled: bool, scope: Option<Range>) {
        self.find_in_selection = enabled && scope.is_some();
        self.selection_scope = if self.find_in_selection { scope } else { None };
    }

    /// Toggle Find in Selection (`Alt+L`) using `selection` when enabling.
    pub fn toggle_find_in_selection(&mut self, selection: Option<Range>) -> bool {
        if self.find_in_selection {
            self.find_in_selection = false;
            self.selection_scope = None;
        } else if let Some(range) = selection.filter(|r| r.start != r.end) {
            self.find_in_selection = true;
            self.selection_scope = Some(range);
        }
        self.find_in_selection
    }

    /// Toggle Preserve Case (`Alt+P`).
    pub fn toggle_preserve_case(&mut self) -> bool {
        self.preserve_case = !self.preserve_case;
        self.preserve_case
    }

    /// Record the current non-empty query into `find_history`.
    pub fn push_find_history(&mut self) {
        push_history_entry(&mut self.find_history, &self.query, self.max_history);
        self.find_history_cursor = None;
        self.find_history_draft = None;
    }

    /// Record the current non-empty replacement into `replace_history`.
    pub fn push_replace_history(&mut self) {
        push_history_entry(&mut self.replace_history, &self.replacement, self.max_history);
        self.replace_history_cursor = None;
        self.replace_history_draft = None;
    }

    /// Navigate backward (older) in history for the currently focused field.
    pub fn history_prev(&mut self) -> bool {
        match self.focus {
            FindReplaceFocus::FindInput => {
                if self.find_history.is_empty() {
                    return false;
                }
                let next_idx = match self.find_history_cursor {
                    None => {
                        self.find_history_draft = Some(self.query.clone());
                        self.find_history.len() - 1
                    }
                    Some(0) => 0,
                    Some(i) => i - 1,
                };
                self.find_history_cursor = Some(next_idx);
                self.query = self.find_history[next_idx].clone();
                self.find_input.reset_to_end(&self.query);
                true
            }
            FindReplaceFocus::ReplaceInput => {
                if self.replace_history.is_empty() {
                    return false;
                }
                let next_idx = match self.replace_history_cursor {
                    None => {
                        self.replace_history_draft = Some(self.replacement.clone());
                        self.replace_history.len() - 1
                    }
                    Some(0) => 0,
                    Some(i) => i - 1,
                };
                self.replace_history_cursor = Some(next_idx);
                self.replacement = self.replace_history[next_idx].clone();
                self.replace_input.reset_to_end(&self.replacement);
                true
            }
        }
    }

    /// Navigate forward (newer / back to draft) in history for the currently focused field.
    pub fn history_next(&mut self) -> bool {
        match self.focus {
            FindReplaceFocus::FindInput => {
                let Some(idx) = self.find_history_cursor else {
                    return false;
                };
                if idx + 1 < self.find_history.len() {
                    let next = idx + 1;
                    self.find_history_cursor = Some(next);
                    self.query = self.find_history[next].clone();
                } else {
                    self.find_history_cursor = None;
                    self.query = self.find_history_draft.take().unwrap_or_default();
                }
                self.find_input.reset_to_end(&self.query);
                true
            }
            FindReplaceFocus::ReplaceInput => {
                let Some(idx) = self.replace_history_cursor else {
                    return false;
                };
                if idx + 1 < self.replace_history.len() {
                    let next = idx + 1;
                    self.replace_history_cursor = Some(next);
                    self.replacement = self.replace_history[next].clone();
                } else {
                    self.replace_history_cursor = None;
                    self.replacement = self.replace_history_draft.take().unwrap_or_default();
                }
                self.replace_input.reset_to_end(&self.replacement);
                true
            }
        }
    }

    /// Returns ranges for every match (for `Alt+Enter` select-all-matches).
    pub fn all_match_ranges(&self) -> Vec<Range> {
        self.matches.iter().map(|m| m.range).collect()
    }

    /// Returns multi-cursor `Selection`s covering every match (`Alt+Enter`).
    pub fn select_all_matches_selections(&self) -> Vec<Selection> {
        self.matches
            .iter()
            .map(|m| Selection::new(m.range.start, m.range.end))
            .collect()
    }

    /// Generates detailed markers for minimap / overview ruler rendering.
    pub fn match_markers(&self) -> Vec<FindMatchMarker> {
        self.matches
            .iter()
            .enumerate()
            .map(|(idx, m)| FindMatchMarker {
                line: m.range.start.line,
                start_col: m.range.start.column,
                end_col: m.range.end.column,
                is_current: self.current_match == Some(idx),
            })
            .collect()
    }

    /// Generates deduplicated `(line_idx, is_current)` pairs sorted by line for minimap/scrollbar ticks.
    pub fn match_marker_lines(&self) -> Vec<(usize, bool)> {
        let mut by_line: BTreeMap<usize, bool> = BTreeMap::new();
        for (idx, m) in self.matches.iter().enumerate() {
            let is_cur = self.current_match == Some(idx);
            let entry = by_line.entry(m.range.start.line).or_insert(false);
            *entry = *entry || is_cur;
        }
        by_line.into_iter().collect()
    }

    /// Full keyboard event handler for the Find/Replace widget supporting:
    /// - `TextInputState`-compatible editing (Left/Right, Ctrl+Left/Right, Home/End, Shift select,
    ///   Ctrl+A, Backspace, Delete, Ctrl+Backspace, Ctrl+Delete, Ctrl+K kill to end, Ctrl+U kill to start)
    /// - Multiline input (`Ctrl+Enter` or `Shift+Enter` inserts `\n` into active input)
    /// - Option toggles (`Alt+C` Match Case, `Alt+W` Whole Word, `Alt+R` Regex,
    ///   `Alt+L` Find in Selection, `Alt+P` Preserve Case)
    /// - `Alt+Enter` Select All Matches
    /// - History navigation (`Alt+Up`/`Alt+Down`, or `Up`/`Down` when single-line)
    /// - `Enter` / `Shift+Enter` next/prev match or replace, `Tab` switch inputs, `Escape` close.
    pub fn handle_key_event(&mut self, key: &KeyEvent) -> FindReplaceKeyOutcome {
        if !self.is_visible {
            return FindReplaceKeyOutcome::default();
        }
        let mut outcome = FindReplaceKeyOutcome {
            consumed: true,
            ..FindReplaceKeyOutcome::default()
        };
        let ctrl_or_meta = key.modifiers.ctrl || key.modifiers.meta;

        // Alt shortcuts
        if key.modifiers.alt && !ctrl_or_meta {
            match key.key {
                KeyCode::Char('c') | KeyCode::Char('C') => {
                    self.case_sensitive = !self.case_sensitive;
                    outcome.query_changed = true;
                    outcome.action = Some(FindReplaceAction::MatchCase);
                    return outcome;
                }
                KeyCode::Char('w') | KeyCode::Char('W') => {
                    self.whole_word = !self.whole_word;
                    outcome.query_changed = true;
                    outcome.action = Some(FindReplaceAction::WholeWord);
                    return outcome;
                }
                KeyCode::Char('r') | KeyCode::Char('R') => {
                    self.is_regex = !self.is_regex;
                    outcome.query_changed = true;
                    outcome.action = Some(FindReplaceAction::Regex);
                    return outcome;
                }
                KeyCode::Char('l') | KeyCode::Char('L') => {
                    self.find_in_selection = !self.find_in_selection;
                    outcome.query_changed = true;
                    outcome.action = Some(FindReplaceAction::FindInSelection);
                    return outcome;
                }
                KeyCode::Char('p') | KeyCode::Char('P') => {
                    self.preserve_case = !self.preserve_case;
                    outcome.action = Some(FindReplaceAction::PreserveCase);
                    return outcome;
                }
                KeyCode::Enter => {
                    self.push_find_history();
                    outcome.action = Some(FindReplaceAction::SelectAllMatches);
                    return outcome;
                }
                KeyCode::ArrowUp => {
                    if self.history_prev() {
                        match self.focus {
                            FindReplaceFocus::FindInput => outcome.query_changed = true,
                            FindReplaceFocus::ReplaceInput => outcome.replacement_changed = true,
                        }
                    }
                    return outcome;
                }
                KeyCode::ArrowDown => {
                    if self.history_next() {
                        match self.focus {
                            FindReplaceFocus::FindInput => outcome.query_changed = true,
                            FindReplaceFocus::ReplaceInput => outcome.replacement_changed = true,
                        }
                    }
                    return outcome;
                }
                _ => {}
            }
        }

        // `Ctrl+Alt+Enter` (`Cmd+Alt+Enter` on macOS) is Replace All, as in VS Code, from
        // either input while the replace row is shown.
        if key.key == KeyCode::Enter && ctrl_or_meta && key.modifiers.alt {
            if self.show_replace {
                self.push_replace_history();
                outcome.action = Some(FindReplaceAction::ReplaceAll);
            }
            return outcome;
        }

        // Multiline newline insertion (`Ctrl+Enter`)
        if key.key == KeyCode::Enter && ctrl_or_meta && !key.modifiers.alt {
            let changed = self.insert_into_active("\n");
            if changed {
                match self.focus {
                    FindReplaceFocus::FindInput => outcome.query_changed = true,
                    FindReplaceFocus::ReplaceInput => outcome.replacement_changed = true,
                }
            }
            return outcome;
        }

        match &key.key {
            KeyCode::Escape => {
                self.close();
                outcome.action = Some(FindReplaceAction::Close);
            }
            KeyCode::Tab => {
                if self.show_replace {
                    self.focus = match self.focus {
                        FindReplaceFocus::FindInput => FindReplaceFocus::ReplaceInput,
                        FindReplaceFocus::ReplaceInput => FindReplaceFocus::FindInput,
                    };
                }
            }
            KeyCode::Enter => match self.focus {
                FindReplaceFocus::FindInput => {
                    self.push_find_history();
                    outcome.action = Some(if key.modifiers.shift {
                        FindReplaceAction::PrevMatch
                    } else {
                        FindReplaceAction::NextMatch
                    });
                }
                FindReplaceFocus::ReplaceInput => {
                    self.push_replace_history();
                    outcome.action = Some(if key.modifiers.shift {
                        FindReplaceAction::ReplaceAll
                    } else {
                        FindReplaceAction::ReplaceOne
                    });
                }
            },
            KeyCode::ArrowUp => {
                let is_multiline = match self.focus {
                    FindReplaceFocus::FindInput => self.query.contains('\n'),
                    FindReplaceFocus::ReplaceInput => self.replacement.contains('\n'),
                };
                if !is_multiline && self.history_prev() {
                    match self.focus {
                        FindReplaceFocus::FindInput => outcome.query_changed = true,
                        FindReplaceFocus::ReplaceInput => outcome.replacement_changed = true,
                    }
                }
            }
            KeyCode::ArrowDown => {
                let is_multiline = match self.focus {
                    FindReplaceFocus::FindInput => self.query.contains('\n'),
                    FindReplaceFocus::ReplaceInput => self.replacement.contains('\n'),
                };
                if !is_multiline && self.history_next() {
                    match self.focus {
                        FindReplaceFocus::FindInput => outcome.query_changed = true,
                        FindReplaceFocus::ReplaceInput => outcome.replacement_changed = true,
                    }
                }
            }
            KeyCode::ArrowLeft => {
                let extend = key.modifiers.shift;
                match self.focus {
                    FindReplaceFocus::FindInput => {
                        if ctrl_or_meta {
                            self.find_input.move_word_left(&self.query, extend);
                        } else {
                            self.find_input.move_left(&self.query, extend);
                        }
                    }
                    FindReplaceFocus::ReplaceInput => {
                        if ctrl_or_meta {
                            self.replace_input.move_word_left(&self.replacement, extend);
                        } else {
                            self.replace_input.move_left(&self.replacement, extend);
                        }
                    }
                }
            }
            KeyCode::ArrowRight => {
                let extend = key.modifiers.shift;
                match self.focus {
                    FindReplaceFocus::FindInput => {
                        if ctrl_or_meta {
                            self.find_input.move_word_right(&self.query, extend);
                        } else {
                            self.find_input.move_right(&self.query, extend);
                        }
                    }
                    FindReplaceFocus::ReplaceInput => {
                        if ctrl_or_meta {
                            self.replace_input.move_word_right(&self.replacement, extend);
                        } else {
                            self.replace_input.move_right(&self.replacement, extend);
                        }
                    }
                }
            }
            KeyCode::Home => {
                let extend = key.modifiers.shift;
                match self.focus {
                    FindReplaceFocus::FindInput => self.find_input.move_home(&self.query, extend),
                    FindReplaceFocus::ReplaceInput => {
                        self.replace_input.move_home(&self.replacement, extend)
                    }
                }
            }
            KeyCode::End => {
                let extend = key.modifiers.shift;
                match self.focus {
                    FindReplaceFocus::FindInput => self.find_input.move_end(&self.query, extend),
                    FindReplaceFocus::ReplaceInput => {
                        self.replace_input.move_end(&self.replacement, extend)
                    }
                }
            }
            KeyCode::Backspace => {
                let changed = match self.focus {
                    FindReplaceFocus::FindInput => {
                        if ctrl_or_meta {
                            self.find_input.delete_word_backward(&mut self.query)
                        } else {
                            self.find_input.backspace(&mut self.query)
                        }
                    }
                    FindReplaceFocus::ReplaceInput => {
                        if ctrl_or_meta {
                            self.replace_input.delete_word_backward(&mut self.replacement)
                        } else {
                            self.replace_input.backspace(&mut self.replacement)
                        }
                    }
                };
                if changed {
                    match self.focus {
                        FindReplaceFocus::FindInput => outcome.query_changed = true,
                        FindReplaceFocus::ReplaceInput => outcome.replacement_changed = true,
                    }
                }
            }
            KeyCode::Delete => {
                let changed = match self.focus {
                    FindReplaceFocus::FindInput => {
                        if ctrl_or_meta {
                            self.find_input.delete_word_forward(&mut self.query)
                        } else {
                            self.find_input.delete_forward(&mut self.query)
                        }
                    }
                    FindReplaceFocus::ReplaceInput => {
                        if ctrl_or_meta {
                            self.replace_input.delete_word_forward(&mut self.replacement)
                        } else {
                            self.replace_input.delete_forward(&mut self.replacement)
                        }
                    }
                };
                if changed {
                    match self.focus {
                        FindReplaceFocus::FindInput => outcome.query_changed = true,
                        FindReplaceFocus::ReplaceInput => outcome.replacement_changed = true,
                    }
                }
            }
            KeyCode::Char('a') | KeyCode::Char('A') if ctrl_or_meta => match self.focus {
                FindReplaceFocus::FindInput => self.find_input.select_all(&self.query),
                FindReplaceFocus::ReplaceInput => self.replace_input.select_all(&self.replacement),
            },
            KeyCode::Char('k') | KeyCode::Char('K') if ctrl_or_meta => {
                let changed = match self.focus {
                    FindReplaceFocus::FindInput => self.find_input.kill_to_end(&mut self.query),
                    FindReplaceFocus::ReplaceInput => {
                        self.replace_input.kill_to_end(&mut self.replacement)
                    }
                };
                if changed {
                    match self.focus {
                        FindReplaceFocus::FindInput => outcome.query_changed = true,
                        FindReplaceFocus::ReplaceInput => outcome.replacement_changed = true,
                    }
                }
            }
            KeyCode::Char('u') | KeyCode::Char('U') if ctrl_or_meta => {
                let changed = match self.focus {
                    FindReplaceFocus::FindInput => self.find_input.kill_to_start(&mut self.query),
                    FindReplaceFocus::ReplaceInput => {
                        self.replace_input.kill_to_start(&mut self.replacement)
                    }
                };
                if changed {
                    match self.focus {
                        FindReplaceFocus::FindInput => outcome.query_changed = true,
                        FindReplaceFocus::ReplaceInput => outcome.replacement_changed = true,
                    }
                }
            }
            KeyCode::Space if !ctrl_or_meta && !key.modifiers.alt => {
                if self.insert_into_active(" ") {
                    match self.focus {
                        FindReplaceFocus::FindInput => outcome.query_changed = true,
                        FindReplaceFocus::ReplaceInput => outcome.replacement_changed = true,
                    }
                }
            }
            KeyCode::Char(c) if !ctrl_or_meta && !key.modifiers.alt => {
                let s = match &key.text {
                    Some(t) if !t.is_empty() => t.clone(),
                    _ => {
                        if key.modifiers.shift {
                            c.to_ascii_uppercase().to_string()
                        } else {
                            c.to_string()
                        }
                    }
                };
                if self.insert_into_active(&s) {
                    match self.focus {
                        FindReplaceFocus::FindInput => outcome.query_changed = true,
                        FindReplaceFocus::ReplaceInput => outcome.replacement_changed = true,
                    }
                }
            }
            _ => {
                outcome.consumed = false;
            }
        }

        outcome
    }

    /// Insert arbitrary (possibly multiline) text at the active field's cursor/selection.
    pub fn insert_into_active(&mut self, text: &str) -> bool {
        match self.focus {
            FindReplaceFocus::FindInput => {
                self.find_history_cursor = None;
                self.find_input.replace_selection_with(&mut self.query, text)
            }
            FindReplaceFocus::ReplaceInput => {
                self.replace_history_cursor = None;
                self.replace_input
                    .replace_selection_with(&mut self.replacement, text)
            }
        }
    }

    pub fn set_ime_preedit(&mut self, text: String, cursor: Option<(usize, usize)>) {
        if text.is_empty() {
            self.ime_composition = None;
        } else {
            self.ime_composition = Some(ImeComposition::new(text, cursor));
        }
    }

    pub fn clear_ime_preedit(&mut self) {
        self.ime_composition = None;
    }

    /// Commit IME text into whichever field is currently focused, returning `true` when the
    /// search query changed so the caller can recompute matches.
    pub fn commit_ime(&mut self, text: &str) -> bool {
        self.ime_composition = None;
        if text.is_empty() {
            return false;
        }
        match self.focus {
            FindReplaceFocus::FindInput => {
                self.find_input.replace_selection_with(&mut self.query, text);
                true
            }
            FindReplaceFocus::ReplaceInput => {
                self.replace_input
                    .replace_selection_with(&mut self.replacement, text);
                false
            }
        }
    }

    pub fn ime_cursor_area(&self, editor_bounds: Rect, font: &FontMetrics) -> Option<Rect> {
        if !self.is_visible || !editor_bounds.is_finite_positive() || !font.is_finite() {
            return None;
        }
        let layout = self.compute_layout(editor_bounds, font);
        let (rect, text, cursor_byte) = match self.focus {
            FindReplaceFocus::FindInput => (
                layout.find_input_rect,
                self.query.as_str(),
                self.find_input.cursor(&self.query),
            ),
            FindReplaceFocus::ReplaceInput => (
                layout.replace_input_rect.unwrap_or(layout.find_input_rect),
                self.replacement.as_str(),
                self.replace_input.cursor(&self.replacement),
            ),
        };
        if !rect.is_finite_positive() {
            return None;
        }
        let prefix = &text[..cursor_byte.min(text.len())];
        let last_line = prefix.rsplit('\n').next().unwrap_or(prefix);
        let base_w = font.line_full_width(last_line, 4);
        let preedit_w = self
            .ime_composition
            .as_ref()
            .filter(|c| !c.text.is_empty())
            .map_or(0.0, |c| {
                let (_, end) = c.selection_range();
                font.line_prefix_width(&c.text, end, 4)
            });
        let caret_x = (rect.min_x() + 4.0 + base_w + preedit_w)
            .clamp(rect.min_x(), (rect.max_x() - 2.0).max(rect.min_x()));
        Some(Rect::from_xywh(
            caret_x,
            rect.min_y(),
            font.char_width.max(2.0),
            rect.height().max(font.line_height),
        ))
    }

    pub fn status_text(&self) -> String {
        if self.error.is_some() {
            return "Invalid regex".to_string();
        }
        if self.matches.is_empty() {
            return "No results".to_string();
        }
        let idx = self
            .current_match
            .unwrap_or(0)
            .min(self.matches.len() - 1);
        if self.match_limit_reached {
            format!("{} of {}+", idx + 1, self.matches.len())
        } else {
            format!("{} of {}", idx + 1, self.matches.len())
        }
    }

    pub fn build_regex(&self) -> Result<Regex, String> {
        let pattern = if self.is_regex {
            self.query.clone()
        } else if self.query.contains('\n') {
            // Multiline literal search matches both LF and CRLF line breaks cleanly.
            let normalized = self.query.replace("\r\n", "\n");
            normalized
                .split('\n')
                .map(regex::escape)
                .collect::<Vec<_>>()
                .join(r"\r?\n")
        } else {
            regex::escape(&self.query)
        };
        RegexBuilder::new(&pattern)
            .case_insensitive(!self.case_sensitive)
            .multi_line(true)
            .crlf(true)
            .build()
            .map_err(|e| format!("Invalid regex: {}", e))
    }

    pub fn compute_matches(&mut self, buf: &PieceTable) {
        self.matches.clear();
        self.current_match = None;
        self.match_limit_reached = false;
        self.error = None;

        if self.query.is_empty() {
            return;
        }

        let re = match self.build_regex() {
            Ok(r) => r,
            Err(err) => {
                self.error = Some(err);
                return;
            }
        };

        let text = buf.to_string();
        let (scope_start, scope_end) = if self.find_in_selection {
            if let Some(scope) = self.selection_scope {
                let s = buf
                    .position_to_offset(scope.start.line, scope.start.column)
                    .min(text.len());
                let e = buf
                    .position_to_offset(scope.end.line, scope.end.column)
                    .min(text.len());
                if s <= e { (s, e) } else { (e, s) }
            } else {
                (0, text.len())
            }
        } else {
            (0, text.len())
        };
        let mut scope_start = scope_start.min(text.len());
        while scope_start > 0 && !text.is_char_boundary(scope_start) {
            scope_start -= 1;
        }
        let mut scope_end = scope_end.min(text.len());
        while scope_end > 0 && !text.is_char_boundary(scope_end) {
            scope_end -= 1;
        }
        let scope_end = scope_end.max(scope_start);
        let search_haystack = &text[..scope_end];

        let limit = self.max_matches.max(1);
        let mut pos = scope_start;
        while pos <= scope_end {
            let Some(m) = re.find_at(search_haystack, pos) else {
                break;
            };
            let start = m.start();
            let end = m.end();

            if !self.whole_word || passes_whole_word(&text, start, end) {
                if self.matches.len() >= limit {
                    self.match_limit_reached = true;
                    break;
                }
                let (sl, sc) = buf.offset_to_position(start);
                let (el, ec) = buf.offset_to_position(end);
                self.matches.push(FindMatch {
                    start_offset: start,
                    end_offset: end,
                    range: Range::new(Position::new(sl, sc), Position::new(el, ec)),
                });
            }

            if end > start {
                pos = end;
            } else {
                if start >= scope_end {
                    break;
                }
                pos = advance_past_zero_width(&text, start);
            }
        }

        if !self.matches.is_empty() {
            let idx = self
                .matches
                .iter()
                .position(|m| m.start_offset >= self.search_origin_offset)
                .unwrap_or(0);
            self.current_match = Some(idx);
        }
    }

    pub fn next_match(&mut self) -> Option<usize> {
        if self.matches.is_empty() {
            self.current_match = None;
            return None;
        }
        let next = match self.current_match {
            Some(i) => (i + 1) % self.matches.len(),
            None => 0,
        };
        self.current_match = Some(next);
        self.search_origin_offset = self.matches[next].start_offset;
        Some(next)
    }

    pub fn prev_match(&mut self) -> Option<usize> {
        if self.matches.is_empty() {
            self.current_match = None;
            return None;
        }
        let prev = match self.current_match {
            Some(0) | None => self.matches.len() - 1,
            Some(i) => i - 1,
        };
        self.current_match = Some(prev);
        self.search_origin_offset = self.matches[prev].start_offset;
        Some(prev)
    }

    pub fn current_match_item(&self) -> Option<&FindMatch> {
        self.current_match.and_then(|idx| self.matches.get(idx))
    }

    /// Computes replacement string for `m`, supporting:
    /// - Regex escapes (`\n`, `\r`, `\t`, `\uXXXX`, `\u{...}`, `\u`/`\l`/`\U`/`\L`/`\E`, `\$`, `\\`)
    /// - Regex captures (`$0`, `$&`, `$1`..`$9`, `${1}`, `$<name>`, `$$`)
    /// - Preserve Case (`Alt+P`) for both literal and regex replacements.
    pub fn compute_replacement_for_match(&self, text: &str, m: &FindMatch) -> String {
        let matched = text.get(m.start_offset..m.end_offset).unwrap_or("");
        let raw = if self.is_regex {
            if let Ok(re) = self.build_regex() {
                if let Some(caps) = re.captures(matched) {
                    expand_replace_template(&self.replacement, matched, Some(&caps), true)
                } else {
                    expand_replace_template(&self.replacement, matched, None, true)
                }
            } else {
                self.replacement.clone()
            }
        } else {
            self.replacement.clone()
        };

        if self.preserve_case {
            apply_preserve_case(matched, &raw)
        } else {
            raw
        }
    }

    pub fn compute_layout(&self, editor_bounds: Rect, font: &FontMetrics) -> FindReplaceLayout {
        if !editor_bounds.is_finite_positive() {
            let z = Rect::zero();
            return FindReplaceLayout {
                widget_rect: z,
                find_input_rect: z,
                case_rect: z,
                whole_word_rect: z,
                regex_rect: z,
                find_in_selection_rect: z,
                status_rect: z,
                prev_rect: z,
                next_rect: z,
                close_rect: z,
                replace_input_rect: None,
                preserve_case_rect: None,
                replace_one_rect: None,
                replace_all_rect: None,
            };
        }

        let pad = 6.0f32
            .min(editor_bounds.width() * 0.05)
            .min(editor_bounds.height() * 0.05);
        let avail_w = (editor_bounds.width() - pad * 2.0).max(0.0);
        let widget_w = 468.0f32.min(avail_w);
        let widget_x = (editor_bounds.max_x() - widget_w - pad).max(editor_bounds.min_x());

        let inner_pad = 6.0f32.min(widget_w * 0.05);
        let base_line_h = if font.line_height.is_finite() && font.line_height > 0.0 {
            font.line_height
        } else {
            18.0
        };
        let find_lines = (self.query.split('\n').count()).clamp(1, 4);
        let rep_lines = (self.replacement.split('\n').count()).clamp(1, 4);
        let row1_desired_h = if find_lines == 1 {
            26.0f32
        } else {
            (find_lines as f32 * base_line_h + 8.0).min(110.0)
        };
        let row2_desired_h = if rep_lines == 1 {
            26.0f32
        } else {
            (rep_lines as f32 * base_line_h + 8.0).min(110.0)
        };
        let row_gap = 4.0f32;
        let desired_h = inner_pad * 2.0
            + if self.show_replace {
                row1_desired_h + row2_desired_h + row_gap
            } else {
                row1_desired_h
            };
        let widget_h = desired_h.min(editor_bounds.height()).max(0.0);
        let widget_y = (editor_bounds.min_y() + 4.0)
            .min((editor_bounds.max_y() - widget_h).max(editor_bounds.min_y()));
        let widget_rect =
            Rect::from_xywh(widget_x, widget_y, widget_w, widget_h).clamp_to_bounds(editor_bounds);

        let content_min_x = widget_rect.min_x() + inner_pad;
        let content_max_x = (widget_rect.max_x() - inner_pad).max(content_min_x);
        let row1_y = widget_rect.min_y() + inner_pad;
        let row1_h = row1_desired_h.min((widget_rect.max_y() - row1_y).max(0.0));
        let btn_h = 26.0f32.min(row1_h);

        // Row 1 right-to-left: [FindInput] [Aa] [ab] [.*] [≡] [status] [↑] [↓] [✕]
        let btn_w = 22.0f32;
        let toggle_w = 24.0f32;
        let status_w = 74.0f32;
        let gap = 3.0f32;

        let mut cursor_right = content_max_x;
        let mut alloc_right = |w: f32| -> Rect {
            let r_max = cursor_right;
            let r_min = (r_max - w).max(content_min_x);
            cursor_right = (r_min - gap).max(content_min_x);
            Rect::from_xywh(r_min, row1_y, (r_max - r_min).max(0.0), btn_h)
                .clamp_to_bounds(widget_rect)
        };

        let close_rect = alloc_right(btn_w);
        let next_rect = alloc_right(btn_w);
        let prev_rect = alloc_right(btn_w);
        let status_rect = alloc_right(status_w);
        let find_in_selection_rect = alloc_right(toggle_w);
        let regex_rect = alloc_right(toggle_w);
        let whole_word_rect = alloc_right(toggle_w);
        let case_rect = alloc_right(toggle_w);
        let find_input_rect = Rect::from_xywh(
            content_min_x,
            row1_y,
            (cursor_right - content_min_x).max(0.0),
            row1_h,
        )
        .clamp_to_bounds(widget_rect);

        let (replace_input_rect, preserve_case_rect, replace_one_rect, replace_all_rect) =
            if self.show_replace {
                let row2_y = (row1_y + row1_h + row_gap).min(widget_rect.max_y());
                let row2_h = row2_desired_h.min((widget_rect.max_y() - row2_y).max(0.0));
                let r2_btn_h = 26.0f32.min(row2_h);
                let mut r2_right = content_max_x;
                let mut alloc_r2 = |w: f32| -> Rect {
                    let r_max = r2_right;
                    let r_min = (r_max - w).max(content_min_x);
                    r2_right = (r_min - gap).max(content_min_x);
                    Rect::from_xywh(r_min, row2_y, (r_max - r_min).max(0.0), r2_btn_h)
                        .clamp_to_bounds(widget_rect)
                };
                let rep_all = alloc_r2(84.0);
                let rep_one = alloc_r2(64.0);
                let pres_case = alloc_r2(toggle_w);
                let rep_in = Rect::from_xywh(
                    content_min_x,
                    row2_y,
                    (r2_right - content_min_x).max(0.0),
                    row2_h,
                )
                .clamp_to_bounds(widget_rect);
                (Some(rep_in), Some(pres_case), Some(rep_one), Some(rep_all))
            } else {
                (None, None, None, None)
            };

        FindReplaceLayout {
            widget_rect,
            find_input_rect,
            case_rect,
            whole_word_rect,
            regex_rect,
            find_in_selection_rect,
            status_rect,
            prev_rect,
            next_rect,
            close_rect,
            replace_input_rect,
            preserve_case_rect,
            replace_one_rect,
            replace_all_rect,
        }
    }

    /// Extended hit-test returning `FindReplaceAction` (including `FindInSelection` and `PreserveCase`).
    pub fn hit_test_action(
        &self,
        pos: Point,
        editor_bounds: Rect,
        font: &FontMetrics,
    ) -> Option<FindReplaceAction> {
        if !self.is_visible || !pos.x.is_finite() || !pos.y.is_finite() {
            return None;
        }
        let layout = self.compute_layout(editor_bounds, font);
        if !layout.widget_rect.contains(pos) {
            return None;
        }
        if layout.close_rect.contains(pos) {
            return Some(FindReplaceAction::Close);
        }
        if layout.next_rect.contains(pos) {
            return Some(FindReplaceAction::NextMatch);
        }
        if layout.prev_rect.contains(pos) {
            return Some(FindReplaceAction::PrevMatch);
        }
        if layout.find_in_selection_rect.contains(pos) {
            return Some(FindReplaceAction::FindInSelection);
        }
        if layout.regex_rect.contains(pos) {
            return Some(FindReplaceAction::Regex);
        }
        if layout.whole_word_rect.contains(pos) {
            return Some(FindReplaceAction::WholeWord);
        }
        if layout.case_rect.contains(pos) {
            return Some(FindReplaceAction::MatchCase);
        }
        if layout.find_input_rect.contains(pos) {
            return Some(FindReplaceAction::FindInput);
        }
        if layout.replace_all_rect.is_some_and(|r| r.contains(pos)) {
            return Some(FindReplaceAction::ReplaceAll);
        }
        if layout.replace_one_rect.is_some_and(|r| r.contains(pos)) {
            return Some(FindReplaceAction::ReplaceOne);
        }
        if layout.preserve_case_rect.is_some_and(|r| r.contains(pos)) {
            return Some(FindReplaceAction::PreserveCase);
        }
        if layout.replace_input_rect.is_some_and(|r| r.contains(pos)) {
            return Some(FindReplaceAction::ReplaceInput);
        }
        Some(FindReplaceAction::Widget)
    }

    pub fn hit_test(
        &self,
        pos: Point,
        editor_bounds: Rect,
        font: &FontMetrics,
    ) -> Option<FindReplaceClickTarget> {
        self.hit_test_action(pos, editor_bounds, font).map(|act| match act {
            FindReplaceAction::Close => FindReplaceClickTarget::Close,
            FindReplaceAction::NextMatch => FindReplaceClickTarget::NextMatch,
            FindReplaceAction::PrevMatch => FindReplaceClickTarget::PrevMatch,
            FindReplaceAction::Regex => FindReplaceClickTarget::Regex,
            FindReplaceAction::WholeWord => FindReplaceClickTarget::WholeWord,
            FindReplaceAction::MatchCase => FindReplaceClickTarget::MatchCase,
            FindReplaceAction::FindInput => FindReplaceClickTarget::FindInput,
            FindReplaceAction::ReplaceAll => FindReplaceClickTarget::ReplaceAll,
            FindReplaceAction::ReplaceOne => FindReplaceClickTarget::ReplaceOne,
            FindReplaceAction::ReplaceInput => FindReplaceClickTarget::ReplaceInput,
            FindReplaceAction::Widget
            | FindReplaceAction::FindInSelection
            | FindReplaceAction::PreserveCase
            | FindReplaceAction::SelectAllMatches
            | FindReplaceAction::ToggleReplace => FindReplaceClickTarget::Widget,
        })
    }

    pub fn render(
        &self,
        editor_bounds: Rect,
        theme: &WorkbenchThemeStyles,
        font: &FontMetrics,
        scene: &mut Scene,
    ) {
        if !self.is_visible || !editor_bounds.is_finite_positive() || !font.is_finite() {
            return;
        }

        let layout = self.compute_layout(editor_bounds, font);
        if !layout.widget_rect.is_finite_positive() {
            return;
        }

        scene.push_shadow(Shadow {
            bounds: layout.widget_rect,
            offset: Point::new(0.0, 4.0),
            blur: 10.0,
            spread: 0.0,
            color: Rgba::new(0.0, 0.0, 0.0, 0.35),
        });

        scene.push_quad(
            Quad::new(layout.widget_rect)
                .with_background(theme.widgets.widget_bg)
                .with_border(theme.widgets.widget_border, 1.0)
                .with_corner_radius(4.0),
        );
        theme.push_contrast_outline(scene, layout.widget_rect, false);

        let active_preedit = self.ime_composition.as_ref().filter(|c| !c.text.is_empty());
        let draw_input = |scene: &mut Scene,
                          rect: Rect,
                          text: &str,
                          input_state: &FindInputState,
                          focused: bool,
                          preedit: Option<&ImeComposition>| {
            if !rect.is_finite_positive() {
                return;
            }
            let border = if focused {
                theme.activity_bar_active_border
            } else {
                theme.widgets.input_border
            };
            scene.push_quad(
                Quad::new(rect)
                    .with_background(theme.widgets.input_bg)
                    .with_border(border, 1.0)
                    .with_corner_radius(2.0),
            );
            if focused {
                theme.push_contrast_outline(scene, rect, true);
            }
            if rect.width() > 6.0 && rect.height() > 4.0 {
                let text_x = rect.min_x() + 4.0;
                let avail_w = (rect.max_x() - text_x - 2.0).max(0.0);
                let is_multi = text.contains('\n');
                let base_y = if is_multi {
                    rect.min_y() + 4.0
                } else {
                    rect.min_y() + ((rect.height() - font.line_height) / 2.0).max(0.0)
                };

                let (sel_start, sel_end) = input_state.selection_range(text);
                let cursor_off = input_state.cursor(text);

                // Render lines (up to 4 visible lines for multiline find/replace)
                let mut byte_cursor = 0usize;
                for (line_idx, line) in text.split('\n').take(4).enumerate() {
                    let ly = base_y + line_idx as f32 * font.line_height;
                    let lh = font.line_height.min((rect.max_y() - ly).max(0.0));
                    if lh <= 0.0 || avail_w <= 0.0 {
                        break;
                    }
                    let line_start_byte = byte_cursor;
                    let line_end_byte = byte_cursor + line.len();

                    // Selection highlight within this line
                    if focused && sel_start < sel_end && sel_end > line_start_byte && sel_start < line_end_byte {
                        let s_rel = sel_start.saturating_sub(line_start_byte).min(line.len());
                        let e_rel = sel_end.saturating_sub(line_start_byte).min(line.len());
                        if line.is_char_boundary(s_rel) && line.is_char_boundary(e_rel) && e_rel > s_rel {
                            let sx = text_x + font.line_prefix_width(line, s_rel, 4);
                            let ex = text_x + font.line_prefix_width(line, e_rel, 4);
                            let sw = (ex - sx).clamp(0.0, (rect.max_x() - sx).max(0.0));
                            if sw > 0.0 {
                                scene.push_finite_quad(
                                    Quad::new(Rect::from_xywh(sx, ly, sw, lh))
                                        .with_background(theme.editor_selection),
                                );
                            }
                        }
                    }

                    let text_w = font.line_full_width(line, 4).min(avail_w);
                    if !line.is_empty() && text_w > 0.0 {
                        scene.push_text(
                            GlyphRun::new(
                                line.to_string(),
                                Point::new(text_x, ly),
                                Rect::from_xywh(text_x, ly, text_w, lh),
                                theme.command_palette_fg,
                                font.font_size,
                            )
                            .with_font_metrics(font),
                        );
                    }

                    // Caret / IME preedit on cursor line
                    if focused && cursor_off >= line_start_byte && cursor_off <= line_end_byte {
                        let rel = cursor_off - line_start_byte;
                        let cx = text_x + font.line_prefix_width(line, rel.min(line.len()), 4);
                        if let Some(comp) = preedit {
                            let clip =
                                Rect::from_xywh(text_x, rect.min_y(), avail_w, rect.height());
                            render_ime_preedit(
                                scene,
                                comp,
                                cx,
                                ly,
                                clip,
                                font,
                                theme.command_palette_fg,
                                theme.command_palette_fg,
                                theme.editor_cursor,
                            );
                        } else if cx <= rect.max_x() - 1.0 {
                            scene.push_finite_quad(
                                Quad::new(Rect::from_xywh(cx, ly, 1.5, lh))
                                    .with_background(theme.editor_cursor),
                            );
                        }
                    }

                    byte_cursor = line_end_byte + 1;
                }
            }
        };

        let draw_button = |scene: &mut Scene, rect: Rect, label: &str, active: bool| {
            if !rect.is_finite_positive() {
                return;
            }
            let (bg, border) = if active {
                (
                    theme.chrome.option_active_bg,
                    theme.chrome.option_active_border,
                )
            } else {
                (
                    theme.widgets.button_secondary_bg,
                    theme.widgets.widget_border,
                )
            };
            scene.push_quad(
                Quad::new(rect)
                    .with_background(bg)
                    .with_border(border, 1.0)
                    .with_corner_radius(2.0),
            );
            if rect.width() > 4.0 && rect.height() > 4.0 {
                let btn_font_size = font.font_size * 0.85;
                let label_w = font
                    .text_width_sized(label, btn_font_size)
                    .min((rect.width() - 4.0).max(0.0));
                let lx = rect.min_x() + ((rect.width() - label_w) / 2.0).max(1.0);
                let ly = rect.min_y() + ((rect.height() - font.line_height) / 2.0).max(0.0);
                let lh = font.line_height.min((rect.max_y() - ly).max(0.0));
                if label_w > 0.0 && lh > 0.0 {
                    scene.push_text(
                        GlyphRun::new(
                            label.to_string(),
                            Point::new(lx, ly),
                            Rect::from_xywh(lx, ly, label_w, lh),
                            if active {
                                theme.chrome.option_active_fg
                            } else {
                                theme.widgets.widget_fg
                            },
                            btn_font_size,
                        )
                        .with_font_metrics(font),
                    );
                }
            }
        };

        draw_input(
            scene,
            layout.find_input_rect,
            &self.query,
            &self.find_input,
            self.focus == FindReplaceFocus::FindInput,
            active_preedit,
        );
        draw_button(scene, layout.case_rect, "Aa", self.case_sensitive);
        draw_button(scene, layout.whole_word_rect, "ab", self.whole_word);
        draw_button(scene, layout.regex_rect, ".*", self.is_regex);
        draw_button(
            scene,
            layout.find_in_selection_rect,
            "≡",
            self.find_in_selection,
        );

        if layout.status_rect.is_finite_positive() && layout.status_rect.width() > 4.0 {
            let status = self.status_text();
            let status_color = if self.error.is_some() {
                theme.editor_error_foreground
            } else {
                theme.command_palette_fg
            };
            let sx = layout.status_rect.min_x() + 2.0;
            let sy = layout.status_rect.min_y()
                + ((layout.status_rect.height() - font.line_height) / 2.0).max(0.0);
            let status_size = font.font_size * 0.85;
            let sw = font
                .text_width_sized(&status, status_size)
                .min((layout.status_rect.max_x() - sx).max(0.0));
            let sh = font
                .line_height
                .min((layout.status_rect.max_y() - sy).max(0.0));
            if sw > 0.0 && sh > 0.0 {
                scene.push_text(
                    GlyphRun::new(
                        status,
                        Point::new(sx, sy),
                        Rect::from_xywh(sx, sy, sw, sh),
                        status_color,
                        status_size,
                    )
                    .with_font_metrics(font),
                );
            }
        }

        draw_button(scene, layout.prev_rect, "↑", false);
        draw_button(scene, layout.next_rect, "↓", false);
        draw_button(scene, layout.close_rect, "✕", false);

        if self.show_replace {
            if let Some(rep_in) = layout.replace_input_rect {
                draw_input(
                    scene,
                    rep_in,
                    &self.replacement,
                    &self.replace_input,
                    self.focus == FindReplaceFocus::ReplaceInput,
                    active_preedit,
                );
            }
            if let Some(pres) = layout.preserve_case_rect {
                draw_button(scene, pres, "AB", self.preserve_case);
            }
            if let Some(rep_all) = layout.replace_all_rect {
                draw_button(scene, rep_all, "Replace All", false);
            }
            if let Some(rep_one) = layout.replace_one_rect {
                draw_button(scene, rep_one, "Replace", false);
            }
        }
    }

    pub fn accessibility_node(
        &self,
        editor_id: &str,
        editor_bounds: Rect,
        font: &FontMetrics,
    ) -> AccessibleNode {
        let layout = self.compute_layout(editor_bounds, font);
        let mut dialog = AccessibleNode::new(
            format!("{}-find", editor_id),
            AccessibleRole::Dialog,
            "Find and Replace",
            layout.widget_rect,
        );

        dialog.add_child(
            AccessibleNode::new(
                format!("{}-find-input", editor_id),
                AccessibleRole::TextInput,
                "Find",
                layout.find_input_rect,
            )
            .with_value(self.query.clone())
            .with_focused(self.focus == FindReplaceFocus::FindInput)
            .with_action("input"),
        );

        dialog.add_child(
            AccessibleNode::new(
                format!("{}-find-case", editor_id),
                AccessibleRole::Button,
                "Match Case",
                layout.case_rect,
            )
            .with_selected(self.case_sensitive)
            .with_action("press"),
        );
        dialog.add_child(
            AccessibleNode::new(
                format!("{}-find-word", editor_id),
                AccessibleRole::Button,
                "Whole Word",
                layout.whole_word_rect,
            )
            .with_selected(self.whole_word)
            .with_action("press"),
        );
        dialog.add_child(
            AccessibleNode::new(
                format!("{}-find-regex", editor_id),
                AccessibleRole::Button,
                "Use Regular Expression",
                layout.regex_rect,
            )
            .with_selected(self.is_regex)
            .with_action("press"),
        );
        dialog.add_child(
            AccessibleNode::new(
                format!("{}-find-in-selection", editor_id),
                AccessibleRole::Button,
                "Find in Selection",
                layout.find_in_selection_rect,
            )
            .with_selected(self.find_in_selection)
            .with_action("press"),
        );
        dialog.add_child(AccessibleNode::new(
            format!("{}-find-status", editor_id),
            AccessibleRole::StaticText,
            self.status_text(),
            layout.status_rect,
        ));
        dialog.add_child(
            AccessibleNode::new(
                format!("{}-find-prev", editor_id),
                AccessibleRole::Button,
                "Previous Match",
                layout.prev_rect,
            )
            .with_action("press"),
        );
        dialog.add_child(
            AccessibleNode::new(
                format!("{}-find-next", editor_id),
                AccessibleRole::Button,
                "Next Match",
                layout.next_rect,
            )
            .with_action("press"),
        );
        dialog.add_child(
            AccessibleNode::new(
                format!("{}-find-close", editor_id),
                AccessibleRole::Button,
                "Close",
                layout.close_rect,
            )
            .with_action("press"),
        );

        if self.show_replace {
            if let Some(rep_in) = layout.replace_input_rect {
                dialog.add_child(
                    AccessibleNode::new(
                        format!("{}-replace-input", editor_id),
                        AccessibleRole::TextInput,
                        "Replace Input",
                        rep_in,
                    )
                    .with_value(self.replacement.clone())
                    .with_focused(self.focus == FindReplaceFocus::ReplaceInput)
                    .with_action("input"),
                );
            }
            if let Some(pres) = layout.preserve_case_rect {
                dialog.add_child(
                    AccessibleNode::new(
                        format!("{}-preserve-case", editor_id),
                        AccessibleRole::Button,
                        "Preserve Case",
                        pres,
                    )
                    .with_selected(self.preserve_case)
                    .with_action("press"),
                );
            }
            if let Some(rep_one) = layout.replace_one_rect {
                dialog.add_child(
                    AccessibleNode::new(
                        format!("{}-replace-one", editor_id),
                        AccessibleRole::Button,
                        "Replace",
                        rep_one,
                    )
                    .with_action("press"),
                );
            }
            if let Some(rep_all) = layout.replace_all_rect {
                dialog.add_child(
                    AccessibleNode::new(
                        format!("{}-replace-all", editor_id),
                        AccessibleRole::Button,
                        "Replace All",
                        rep_all,
                    )
                    .with_action("press"),
                );
            }
        }

        dialog
    }
}

// ===========================================================================
// Replace Escapes & Preserve Case Engine
// ===========================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CaseMod {
    None,
    UpperNext,
    LowerNext,
    UpperAll,
    LowerAll,
}

fn push_with_case(out: &mut String, text: &str, mode: &mut CaseMod) {
    for ch in text.chars() {
        match *mode {
            CaseMod::None => out.push(ch),
            CaseMod::UpperNext => {
                for u in ch.to_uppercase() {
                    out.push(u);
                }
                *mode = CaseMod::None;
            }
            CaseMod::LowerNext => {
                for l in ch.to_lowercase() {
                    out.push(l);
                }
                *mode = CaseMod::None;
            }
            CaseMod::UpperAll => {
                for u in ch.to_uppercase() {
                    out.push(u);
                }
            }
            CaseMod::LowerAll => {
                for l in ch.to_lowercase() {
                    out.push(l);
                }
            }
        }
    }
}

/// Expands VS Code regex replacement templates supporting:
/// - `\n`, `\r`, `\t`, `\\`, `\$`
/// - `\uXXXX` (4 hex digits) and `\u{...}` Unicode code point escapes
/// - `\u` (uppercase next char), `\l` (lowercase next char), `\U` (uppercase until `\E`),
///   `\L` (lowercase until `\E`), `\E` (end case transform)
/// - `$&` / `$0`, `$1`..`$9`, `${1}` / `$<name>`, `$$` capture substitutions.
pub fn expand_replace_template(
    template: &str,
    matched: &str,
    caps: Option<&Captures<'_>>,
    is_regex: bool,
) -> String {
    if !is_regex {
        return template.to_string();
    }
    let bytes = template.as_bytes();
    let mut out = String::with_capacity(template.len());
    let mut mode = CaseMod::None;
    let mut i = 0usize;

    while i < bytes.len() {
        let ch = template[i..].chars().next().unwrap_or('\0');
        if ch == '\\' && i + 1 < bytes.len() {
            let next = template[i + 1..].chars().next().unwrap_or('\0');
            match next {
                'n' => {
                    push_with_case(&mut out, "\n", &mut mode);
                    i += 2;
                    continue;
                }
                'r' => {
                    push_with_case(&mut out, "\r", &mut mode);
                    i += 2;
                    continue;
                }
                't' => {
                    push_with_case(&mut out, "\t", &mut mode);
                    i += 2;
                    continue;
                }
                '\\' => {
                    push_with_case(&mut out, "\\", &mut mode);
                    i += 2;
                    continue;
                }
                '$' => {
                    push_with_case(&mut out, "$", &mut mode);
                    i += 2;
                    continue;
                }
                'u' => {
                    // Check `\u{HEX}` first, then `\uXXXX`, else VS Code uppercase-next modifier `\u`
                    if i + 2 < bytes.len() && bytes[i + 2] == b'{' {
                        if let Some(close_rel) = template[i + 3..].find('}') {
                            let hex = &template[i + 3..i + 3 + close_rel];
                            if !hex.is_empty() && hex.len() <= 6 {
                                if let Some(cp) = u32::from_str_radix(hex, 16)
                                    .ok()
                                    .and_then(char::from_u32)
                                {
                                    let mut buf = [0u8; 4];
                                    push_with_case(&mut out, cp.encode_utf8(&mut buf), &mut mode);
                                    i = i + 3 + close_rel + 1;
                                    continue;
                                }
                            }
                        }
                    } else if i + 6 <= bytes.len()
                        && bytes[i + 2..i + 6].iter().all(|b| b.is_ascii_hexdigit())
                    {
                        if let Some(cp) = std::str::from_utf8(&bytes[i + 2..i + 6])
                            .ok()
                            .and_then(|hex| u32::from_str_radix(hex, 16).ok())
                            .and_then(char::from_u32)
                        {
                            let mut buf = [0u8; 4];
                            push_with_case(&mut out, cp.encode_utf8(&mut buf), &mut mode);
                            i += 6;
                            continue;
                        }
                    }
                    mode = CaseMod::UpperNext;
                    i += 2;
                    continue;
                }
                'l' => {
                    mode = CaseMod::LowerNext;
                    i += 2;
                    continue;
                }
                'U' => {
                    mode = CaseMod::UpperAll;
                    i += 2;
                    continue;
                }
                'L' => {
                    mode = CaseMod::LowerAll;
                    i += 2;
                    continue;
                }
                'E' => {
                    mode = CaseMod::None;
                    i += 2;
                    continue;
                }
                _ => {
                    push_with_case(&mut out, "\\", &mut mode);
                    i += 1;
                    continue;
                }
            }
        }

        if ch == '$' && i + 1 < bytes.len() {
            let next_b = bytes[i + 1];
            match next_b {
                b'$' => {
                    push_with_case(&mut out, "$", &mut mode);
                    i += 2;
                    continue;
                }
                b'&' | b'0' => {
                    let full = caps.and_then(|c| c.get(0)).map_or(matched, |m| m.as_str());
                    push_with_case(&mut out, full, &mut mode);
                    i += 2;
                    continue;
                }
                b'1'..=b'9' => {
                    let idx = (next_b - b'0') as usize;
                    if let Some(val) = caps.and_then(|c| c.get(idx)).map(|m| m.as_str()) {
                        push_with_case(&mut out, val, &mut mode);
                    }
                    i += 2;
                    continue;
                }
                b'{' => {
                    if let Some(close_rel) = template[i + 2..].find('}') {
                        let name = &template[i + 2..i + 2 + close_rel];
                        if let Some(c) = caps {
                            let val = if let Ok(num) = name.parse::<usize>() {
                                c.get(num).map(|m| m.as_str())
                            } else {
                                c.name(name).map(|m| m.as_str())
                            };
                            if let Some(v) = val {
                                push_with_case(&mut out, v, &mut mode);
                            }
                        }
                        i = i + 2 + close_rel + 1;
                        continue;
                    }
                }
                b'<' => {
                    if let Some(close_rel) = template[i + 2..].find('>') {
                        let name = &template[i + 2..i + 2 + close_rel];
                        if let Some(v) = caps.and_then(|c| c.name(name)).map(|m| m.as_str()) {
                            push_with_case(&mut out, v, &mut mode);
                        }
                        i = i + 2 + close_rel + 1;
                        continue;
                    }
                }
                _ => {}
            }
        }

        let len = ch.len_utf8();
        push_with_case(&mut out, &template[i..i + len], &mut mode);
        i += len;
    }

    out
}

/// Applies VS Code's Preserve Case (`Alt+P`) transformation to `replacement` based on the
/// letter casing pattern of `matched`.
pub fn apply_preserve_case(matched: &str, replacement: &str) -> String {
    if matched.is_empty() || replacement.is_empty() {
        return replacement.to_string();
    }
    let alpha_chars: Vec<char> = matched.chars().filter(|c| c.is_alphabetic()).collect();
    if alpha_chars.is_empty() {
        return replacement.to_string();
    }

    let all_upper = alpha_chars.iter().all(|c| c.is_uppercase());
    let all_lower = alpha_chars.iter().all(|c| c.is_lowercase());

    if all_upper && (alpha_chars.len() > 1 || replacement.chars().count() == 1) {
        return replacement.to_uppercase();
    }
    if all_lower {
        return replacement.to_lowercase();
    }

    let first_upper = alpha_chars[0].is_uppercase();
    let rest_all_lower = alpha_chars[1..].iter().all(|c| c.is_lowercase());
    let mut chars = replacement.chars();
    let Some(first_rep) = chars.next() else {
        return String::new();
    };
    let rest_rep = chars.as_str();

    if first_upper && rest_all_lower {
        format!("{}{}", first_rep.to_uppercase(), rest_rep.to_lowercase())
    } else if first_upper {
        format!("{}{}", first_rep.to_uppercase(), rest_rep)
    } else {
        format!("{}{}", first_rep.to_lowercase(), rest_rep)
    }
}

fn push_history_entry(history: &mut Vec<String>, entry: &str, max_len: usize) {
    if entry.is_empty() || max_len == 0 {
        return;
    }
    if let Some(pos) = history.iter().position(|e| e == entry) {
        history.remove(pos);
    }
    history.push(entry.to_string());
    if history.len() > max_len {
        let drop_n = history.len() - max_len;
        history.drain(0..drop_n);
    }
}

fn clamp_char_boundary(s: &str, offset: usize) -> usize {
    let mut o = offset.min(s.len());
    while o > 0 && !s.is_char_boundary(o) {
        o -= 1;
    }
    o
}

fn prev_char_boundary(s: &str, offset: usize) -> usize {
    let o = clamp_char_boundary(s, offset);
    if o == 0 {
        return 0;
    }
    s[..o]
        .char_indices()
        .next_back()
        .map_or(0, |(idx, _)| idx)
}

fn next_char_boundary(s: &str, offset: usize) -> usize {
    let o = clamp_char_boundary(s, offset);
    if o >= s.len() {
        return s.len();
    }
    o + s[o..].chars().next().map_or(0, char::len_utf8)
}

fn prev_word_boundary(s: &str, offset: usize) -> usize {
    let mut o = clamp_char_boundary(s, offset);
    while o > 0 {
        let prev = prev_char_boundary(s, o);
        if s[prev..o].chars().next().is_some_and(|c| !c.is_whitespace()) {
            break;
        }
        o = prev;
    }
    if o == 0 {
        return 0;
    }
    let last_is_word = s[prev_char_boundary(s, o)..o]
        .chars()
        .next()
        .is_some_and(is_word_char);
    while o > 0 {
        let prev = prev_char_boundary(s, o);
        let ch = s[prev..o].chars().next().unwrap_or(' ');
        if ch.is_whitespace() || is_word_char(ch) != last_is_word {
            break;
        }
        o = prev;
    }
    o
}

fn next_word_boundary(s: &str, offset: usize) -> usize {
    let mut o = clamp_char_boundary(s, offset);
    while o < s.len() {
        let next = next_char_boundary(s, o);
        if s[o..next].chars().next().is_some_and(|c| !c.is_whitespace()) {
            break;
        }
        o = next;
    }
    if o >= s.len() {
        return s.len();
    }
    let first_is_word = s[o..].chars().next().is_some_and(is_word_char);
    while o < s.len() {
        let next = next_char_boundary(s, o);
        let ch = s[o..next].chars().next().unwrap_or(' ');
        if ch.is_whitespace() || is_word_char(ch) != first_is_word {
            break;
        }
        o = next;
    }
    o
}

/// Advances past a zero-width match at `offset` in `text` without splitting `\r\n`
/// or multi-byte UTF-8 characters. Returns `text.len() + 1` when `offset >= text.len()`
/// so `search_origin_offset` wraps around to match `0`.
pub(crate) fn advance_past_zero_width(text: &str, offset: usize) -> usize {
    if offset >= text.len() {
        return text.len().saturating_add(1);
    }
    let mut safe = offset;
    while safe > 0 && !text.is_char_boundary(safe) {
        safe -= 1;
    }
    if text[safe..].starts_with("\r\n") {
        safe + 2
    } else {
        let step = text[safe..].chars().next().map_or(1, |c| c.len_utf8());
        safe + step
    }
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn passes_whole_word(text: &str, start: usize, end: usize) -> bool {
    let Some(matched) = text.get(start..end) else {
        return false;
    };
    if matched.is_empty() {
        return false;
    }
    let starts_word = matched.chars().next().is_some_and(is_word_char);
    let ends_word = matched.chars().next_back().is_some_and(is_word_char);
    if starts_word && text[..start].chars().next_back().is_some_and(is_word_char) {
        return false;
    }
    if ends_word && text[end..].chars().next().is_some_and(is_word_char) {
        return false;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustcode_platform::keybindings::Modifiers;

    #[test]
    fn test_find_replace_case_whole_word_and_regex() {
        let buf = PieceTable::from_str("Foo foo foobar f123 f99\n");
        let mut widget = FindReplaceWidget::new();
        widget.open_find(Some("foo".to_string()), 0);
        widget.compute_matches(&buf);
        assert_eq!(widget.matches.len(), 3);
        assert_eq!(widget.status_text(), "1 of 3");

        widget.case_sensitive = true;
        widget.compute_matches(&buf);
        assert_eq!(widget.matches.len(), 2);
        assert_eq!(widget.status_text(), "1 of 2");

        widget.whole_word = true;
        widget.compute_matches(&buf);
        assert_eq!(widget.matches.len(), 1);
        assert_eq!(widget.status_text(), "1 of 1");

        widget.case_sensitive = false;
        widget.whole_word = false;
        widget.is_regex = true;
        widget.query = "f[0-9]+".to_string();
        widget.compute_matches(&buf);
        assert_eq!(widget.matches.len(), 2);
    }

    #[test]
    fn test_find_replace_zero_width_regex_and_invalid_regex() {
        let buf = PieceTable::from_str("🚀 café\r\nabc\r\n");
        let mut widget = FindReplaceWidget::new();
        widget.open_find(None, 0);
        widget.is_regex = true;

        for pat in ["^", "$", ".*", "a*"] {
            widget.query = pat.to_string();
            widget.compute_matches(&buf);
            assert!(widget.error.is_none(), "pat={pat}");
            assert!(!widget.matches.is_empty(), "pat={pat}");
            let raw = buf.to_string();
            for m in &widget.matches {
                assert!(raw.is_char_boundary(m.start_offset));
                assert!(raw.is_char_boundary(m.end_offset));
                if m.start_offset > 0 && m.start_offset < raw.len() {
                    assert!(
                        !(raw.as_bytes()[m.start_offset - 1] == b'\r'
                            && raw.as_bytes()[m.start_offset] == b'\n'),
                        "match split CRLF for pat={pat} at {}",
                        m.start_offset
                    );
                }
            }
        }

        for bad in ["[unclosed(", "(?=a)", "(?invalid"] {
            widget.query = bad.to_string();
            widget.compute_matches(&buf);
            assert!(widget.error.is_some(), "expected error for {bad}");
            assert!(widget.matches.is_empty(), "expected no matches for {bad}");
            assert_eq!(widget.status_text(), "Invalid regex");
        }
    }

    #[test]
    fn test_find_replace_utf16_and_crlf_positions() {
        let buf = PieceTable::from_str("🚀 café\r\nhello 🚀 world\r\n");
        let mut widget = FindReplaceWidget::new();
        widget.open_find(Some("café".to_string()), 0);
        widget.compute_matches(&buf);
        assert_eq!(widget.matches.len(), 1);
        let m = &widget.matches[0];
        assert_eq!(m.range.start, Position::new(0, 3));
        assert_eq!(m.range.end, Position::new(0, 7));
    }

    #[test]
    fn test_find_replace_tiny_viewport_finite_non_negative_rects() {
        let mut widget = FindReplaceWidget::new();
        widget.open_replace(Some("x".to_string()), 0);
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();
        let tiny_bounds = Rect::from_xywh(0.0, 0.0, 100.0, 90.0);
        let mut scene = Scene::new();
        widget.render(tiny_bounds, &theme, &font, &mut scene);

        for quad in scene.quads() {
            assert!(
                quad.bounds.origin.x.is_finite()
                    && quad.bounds.origin.y.is_finite()
                    && quad.bounds.width().is_finite()
                    && quad.bounds.height().is_finite()
                    && quad.bounds.width() >= 0.0
                    && quad.bounds.height() >= 0.0
            );
        }
        for run in scene.glyph_runs() {
            assert!(
                run.origin.x.is_finite()
                    && run.origin.y.is_finite()
                    && run.bounds.width().is_finite()
                    && run.bounds.height().is_finite()
                    && run.bounds.width() >= 0.0
                    && run.bounds.height() >= 0.0
            );
        }
    }

    #[test]
    fn test_find_replace_ime_preedit_commit_and_cursor_area() {
        let mut widget = FindReplaceWidget::new();
        widget.open_find(None, 0);
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();
        let editor_bounds = Rect::from_xywh(0.0, 0.0, 800.0, 600.0);

        let base_area = widget.ime_cursor_area(editor_bounds, &font).unwrap();
        widget.set_ime_preedit("nihao".to_string(), Some((0, 2)));
        let comp_area = widget.ime_cursor_area(editor_bounds, &font).unwrap();
        assert!(comp_area.min_x() > base_area.min_x());

        let mut scene = Scene::new();
        widget.render(editor_bounds, &theme, &font, &mut scene);
        assert!(scene.contains_text("nihao"));
        assert!(widget.query.is_empty());

        assert!(widget.commit_ime("你好"));
        assert_eq!(widget.query, "你好");
        assert!(widget.ime_composition.is_none());
    }

    #[test]
    fn test_find_in_selection_preserve_case_multiline_and_escapes() {
        let text = "Foo bar\r\nfoo BAR\r\nFOO baz\r\nfoo end\r\n";
        let buf = PieceTable::from_str(text);
        let mut widget = FindReplaceWidget::new();
        widget.open_replace(Some("foo".into()), 0);
        widget.replacement = "qux".into();
        widget.preserve_case = true;

        // Restrict search to lines 1..2 via Find in Selection (Alt+L)
        let scope = Range::new(Position::new(1, 0), Position::new(2, 7));
        widget.set_find_in_selection(true, Some(scope));
        widget.compute_matches(&buf);
        assert_eq!(widget.matches.len(), 2);
        assert_eq!(
            widget.compute_replacement_for_match(text, &widget.matches[0]),
            "qux"
        );
        assert_eq!(
            widget.compute_replacement_for_match(text, &widget.matches[1]),
            "QUX"
        );

        // Title case preservation
        assert_eq!(apply_preserve_case("Foo", "barBaz"), "Barbaz");
        assert_eq!(apply_preserve_case("FooBar", "helloWorld"), "HelloWorld");
        assert_eq!(apply_preserve_case("fooBar", "HelloWorld"), "helloWorld");

        // Regex replace escapes: \n, \r, \t, \u0041, \u{1F680}, \U..\E, \$, \\, $1, $&
        widget.set_find_in_selection(false, None);
        widget.preserve_case = false;
        widget.is_regex = true;
        widget.query = r"(\w+)\s+(\w+)".into();
        widget.replacement = r"\u$1\t\U$2\E\n\u0041\u{1F680}\$\\[$&]".into();
        let sample = "hello world";
        let sample_buf = PieceTable::from_str(sample);
        widget.compute_matches(&sample_buf);
        assert_eq!(widget.matches.len(), 1);
        let rep = widget.compute_replacement_for_match(sample, &widget.matches[0]);
        assert_eq!(rep, "Hello\tWORLD\nA🚀$\\[hello world]");

        // Multiline literal find across CRLF buffer
        widget.is_regex = false;
        widget.query = "bar\nfoo".into();
        widget.compute_matches(&buf);
        assert_eq!(widget.matches.len(), 2);
        assert_eq!(widget.matches[0].range.start.line, 0);
        assert_eq!(widget.matches[0].range.end.line, 1);
        widget.case_sensitive = true;
        widget.compute_matches(&buf);
        assert_eq!(widget.matches.len(), 1);
        assert_eq!(widget.matches[0].range.start.line, 0);
        assert_eq!(widget.matches[0].range.end.line, 1);
    }

    #[test]
    fn test_find_input_editing_history_limits_alt_enter_and_markers() {
        let mut widget = FindReplaceWidget::new();
        widget.open_replace(None, 0);

        // TextInputState editing: insert, word move, Ctrl+Backspace, kill
        widget.insert_into_active("alpha beta gamma");
        assert_eq!(widget.query, "alpha beta gamma");
        let ctrl = Modifiers {
            ctrl: true,
            ..Modifiers::none()
        };
        let out = widget.handle_key_event(&KeyEvent::new(KeyCode::Backspace, ctrl));
        assert!(out.consumed && out.query_changed);
        assert_eq!(widget.query, "alpha beta ");

        widget.handle_key_event(&KeyEvent::new(KeyCode::Home, Modifiers::none()));
        widget.handle_key_event(&KeyEvent::new(KeyCode::ArrowRight, ctrl));
        let kill_out = widget.handle_key_event(&KeyEvent::new(KeyCode::Char('k'), ctrl));
        assert!(kill_out.query_changed);
        assert_eq!(widget.query, "alpha");

        // History push and Up/Down navigation
        widget.push_find_history();
        widget.query = "second".into();
        widget.find_input.reset_to_end(&widget.query);
        widget.push_find_history();
        widget.query = "draft".into();
        widget.find_input.reset_to_end(&widget.query);
        assert!(widget.history_prev());
        assert_eq!(widget.query, "second");
        assert!(widget.history_prev());
        assert_eq!(widget.query, "alpha");
        assert!(widget.history_next());
        assert_eq!(widget.query, "second");
        assert!(widget.history_next());
        assert_eq!(widget.query, "draft");

        // Match limits, Alt+Enter select all matches, and minimap markers
        let buf = PieceTable::from_str("x\nx\nx\nx\nx\n");
        widget.query = "x".into();
        widget.set_max_matches(3);
        widget.compute_matches(&buf);
        assert_eq!(widget.matches.len(), 3);
        assert!(widget.match_limit_reached);
        assert_eq!(widget.status_text(), "1 of 3+");
        assert_eq!(widget.select_all_matches_selections().len(), 3);
        assert_eq!(widget.match_marker_lines(), vec![(0, true), (1, false), (2, false)]);

        let alt = Modifiers {
            alt: true,
            ..Modifiers::none()
        };
        let sel_all = widget.handle_key_event(&KeyEvent::new(KeyCode::Enter, alt));
        assert_eq!(sel_all.action, Some(FindReplaceAction::SelectAllMatches));

        // Hand-test bug E1: Ctrl+Alt+Enter is Replace All; Enter in the replace box replaces one.
        widget.show_replace = true;
        let ctrl_alt = Modifiers {
            ctrl: true,
            alt: true,
            ..Modifiers::none()
        };
        for focus in [FindReplaceFocus::FindInput, FindReplaceFocus::ReplaceInput] {
            widget.focus = focus;
            let all = widget.handle_key_event(&KeyEvent::new(KeyCode::Enter, ctrl_alt));
            assert_eq!(all.action, Some(FindReplaceAction::ReplaceAll));
        }
        widget.focus = FindReplaceFocus::ReplaceInput;
        let one = widget.handle_key_event(&KeyEvent::new(KeyCode::Enter, Modifiers::none()));
        assert_eq!(one.action, Some(FindReplaceAction::ReplaceOne));
    }

    #[test]
    fn test_expand_replace_template_non_ascii_u_escape_and_find_in_selection_regex() {
        // Non-ASCII bytes inside `\uXXXX` lookahead must NEVER panic on char boundaries
        assert_eq!(expand_replace_template(r"\u12🚀", "x", None, true), "12🚀");
        assert_eq!(expand_replace_template(r"\u123é", "x", None, true), "123é");
        assert_eq!(expand_replace_template(r"\u0041🚀", "x", None, true), "A🚀");

        // Find-in-Selection must match within scope_start..scope_end rather than breaking early
        // when a greedy regex against the full buffer would overshoot `scope_end`.
        let text = "foo aaa foobar zzz bar";
        let buf = PieceTable::from_str(text);
        let mut widget = FindReplaceWidget::new();
        widget.is_regex = true;
        widget.query = "foo.*bar".into();
        // Selection covers `"foo aaa foobar"` (cols 0..14); full-text `foo.*bar` reaches col 22!
        widget.set_find_in_selection(
            true,
            Some(Range::new(Position::new(0, 0), Position::new(0, 14))),
        );
        widget.compute_matches(&buf);
        assert_eq!(widget.matches.len(), 1);
        assert_eq!(widget.matches[0].start_offset, 0);
        assert_eq!(widget.matches[0].end_offset, 14);
    }
}
