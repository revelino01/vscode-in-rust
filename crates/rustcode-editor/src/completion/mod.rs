//! UTF-16-safe Autocomplete UI widget, `completionItem/resolve` hook, `additionalTextEdits`,
//! `commitCharacters`, `quickSuggestions`, snippet expansion, fuzzy matching, and popover rendering.

#![forbid(unsafe_code)]

use crate::cursor::{CursorState, Position, Range};
use crate::model::piece_table::PieceTable;
use crate::model::undo_redo::{TextEdit, UndoRedoStack};
use crate::model::utf16_col_to_byte_offset;
use parking_lot::Mutex;
use rustcode_platform::render::{
    codicon, Edges, FontMetrics, GlyphRun, Point, Quad, Rect, Rgba, Scene, WorkbenchThemeStyles,
    CODICON_FONT_FAMILY,
};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CompletionItemKind {
    Text,
    Method,
    Function,
    Constructor,
    Field,
    Variable,
    Class,
    Interface,
    Module,
    Property,
    Keyword,
    Snippet,
    Struct,
    Enum,
    Constant,
    File,
    Reference,
}

impl CompletionItemKind {
    pub fn badge_symbol(&self) -> &'static str {
        match self {
            Self::Method => "m",
            Self::Function => "f",
            Self::Constructor => "c",
            Self::Field => "p",
            Self::Variable => "v",
            Self::Class => "C",
            Self::Interface => "I",
            Self::Module => "M",
            Self::Property => "p",
            Self::Keyword => "k",
            Self::Snippet => "s",
            Self::Struct => "S",
            Self::Enum => "E",
            Self::Constant => "K",
            Self::File => "F",
            Self::Reference => "r",
            Self::Text => "t",
        }
    }

    /// Codicon shown for this kind in the suggest widget.
    pub fn codicon_name(&self) -> &'static str {
        match self {
            Self::Method | Self::Function | Self::Constructor => "symbol-method",
            Self::Field => "symbol-field",
            Self::Variable => "symbol-variable",
            Self::Class => "symbol-class",
            Self::Interface => "symbol-interface",
            Self::Module => "symbol-namespace",
            Self::Property => "symbol-property",
            Self::Keyword => "symbol-keyword",
            Self::Snippet => "symbol-snippet",
            Self::Struct => "symbol-structure",
            Self::Enum => "symbol-enum",
            Self::Constant => "symbol-constant",
            Self::File => "symbol-file",
            Self::Reference => "references",
            Self::Text => "symbol-text",
        }
    }

    pub fn badge_color(&self) -> Rgba {
        match self {
            Self::Method | Self::Function => Rgba::new(0.86, 0.58, 0.35, 1.0),
            Self::Keyword => Rgba::new(0.77, 0.53, 0.75, 1.0),
            Self::Variable | Self::Field => Rgba::new(0.40, 0.75, 0.85, 1.0),
            Self::Struct | Self::Class => Rgba::new(0.30, 0.78, 0.69, 1.0),
            Self::Snippet => Rgba::new(0.90, 0.45, 0.45, 1.0),
            _ => Rgba::new(0.60, 0.60, 0.60, 1.0),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompletionItem {
    pub label: String,
    pub kind: Option<CompletionItemKind>,
    pub detail: Option<String>,
    pub documentation: Option<String>,
    pub insert_text: Option<String>,
    pub filter_text: Option<String>,
    pub sort_text: Option<String>,
    /// Where the text this item replaces starts, when that is before the word being typed
    /// (the start of an LSP `textEdit` range, such as a whole Emmet abbreviation `ul>li*3`).
    /// Filtering then uses all the text from here to the cursor, and committing replaces it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replace_start: Option<Position>,
    /// Command to run once the item is inserted (LSP `CompletionItem.command`), such as
    /// `editor.action.triggerSuggest` to list a CSS property's values right away.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
}

impl CompletionItem {
    pub fn new(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            kind: None,
            detail: None,
            documentation: None,
            insert_text: None,
            filter_text: None,
            sort_text: None,
            replace_start: None,
            command: None,
        }
    }

    pub fn with_kind(mut self, kind: CompletionItemKind) -> Self {
        self.kind = Some(kind);
        self
    }

    pub fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    pub fn with_doc(mut self, doc: impl Into<String>) -> Self {
        self.documentation = Some(doc.into());
        self
    }

    pub fn with_insert_text(mut self, insert_text: impl Into<String>) -> Self {
        self.insert_text = Some(insert_text.into());
        self
    }

    pub fn effective_insert_text(&self) -> &str {
        self.insert_text.as_deref().unwrap_or(&self.label)
    }

    pub fn effective_filter_text(&self) -> &str {
        self.filter_text.as_deref().unwrap_or(&self.label)
    }
}

/// An LSP `TextEdit` applied alongside a completion (`additionalTextEdits`, e.g. auto-imports).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompletionTextEdit {
    pub range: Range,
    pub new_text: String,
}

/// Extended LSP 3.17 completion metadata attached to a `CompletionItem` without breaking
/// struct-literal construction sites of `CompletionItem`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CompletionItemExtras {
    pub additional_text_edits: Vec<CompletionTextEdit>,
    pub commit_characters: Vec<char>,
    pub is_snippet: bool,
    pub preselect: bool,
    pub deprecated: bool,
    pub resolved: bool,
    pub data: Option<serde_json::Value>,
}

/// Payload returned by a `completionItem/resolve` hook to enrich a selected completion item.
#[derive(Debug, Clone, Default)]
pub struct ResolvedCompletionItem {
    pub detail: Option<String>,
    pub documentation: Option<String>,
    pub insert_text: Option<String>,
    pub additional_text_edits: Vec<CompletionTextEdit>,
    pub commit_characters: Vec<char>,
}

/// Synchronous resolve callback wired to LSP `completionItem/resolve` cache or provider.
pub type CompletionResolveHook =
    Arc<dyn Fn(&CompletionItem, Option<&serde_json::Value>) -> Option<ResolvedCompletionItem> + Send + Sync>;

/// VS Code `editor.quickSuggestions` settings governing automatic suggestion triggering.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuickSuggestionsConfig {
    pub other: bool,
    pub comments: bool,
    pub strings: bool,
    pub min_word_len: usize,
}

impl Default for QuickSuggestionsConfig {
    fn default() -> Self {
        Self {
            other: true,
            comments: false,
            strings: false,
            min_word_len: 1,
        }
    }
}

/// Evaluates whether quick suggestions should automatically trigger at `utf16_col` on `line_content`.
pub fn should_trigger_quick_suggest(
    line_content: &str,
    utf16_col: usize,
    in_comment: bool,
    in_string: bool,
    cfg: &QuickSuggestionsConfig,
) -> bool {
    let allowed = if in_comment {
        cfg.comments
    } else if in_string {
        cfg.strings
    } else {
        cfg.other
    };
    if !allowed {
        return false;
    }
    let byte_pos = utf16_col_to_byte_offset(line_content, utf16_col);
    let prefix = &line_content[..byte_pos];
    let word_chars = prefix
        .chars()
        .rev()
        .take_while(|c| c.is_alphanumeric() || *c == '_')
        .count();
    word_chars >= cfg.min_word_len.max(1)
}

#[derive(Debug, Clone, Default)]
pub struct CompletionList {
    pub is_incomplete: bool,
    pub items: Vec<CompletionItem>,
}

/// Parses snippet tabstops like `$0`, `$1`, `${1:default}` into expanded plain text
/// and the UTF-8 byte offset where the cursor should land.
pub fn expand_snippet(template: &str) -> (String, usize) {
    let mut expanded = String::new();
    let mut cursor_offset = None;
    let mut chars = template.chars().peekable();

    while let Some(c) = chars.next() {
        if c == '$' {
            if let Some(&next) = chars.peek() {
                if next == '$' {
                    chars.next();
                    expanded.push('$');
                    continue;
                } else if next.is_ascii_digit() {
                    let _ = chars.next();
                    if cursor_offset.is_none() || next == '0' {
                        cursor_offset = Some(expanded.len());
                    }
                    continue;
                } else if next == '{' {
                    chars.next();
                    let mut placeholder = String::new();
                    for inner in chars.by_ref() {
                        if inner == '}' {
                            break;
                        }
                        placeholder.push(inner);
                    }
                    let text = if let Some((_, def)) = placeholder.split_once(':') {
                        def
                    } else if let Some((_, choices)) = placeholder.split_once('|') {
                        let choices_trimmed = choices.strip_suffix('|').unwrap_or(choices);
                        choices_trimmed.split(',').next().unwrap_or("")
                    } else if placeholder.chars().all(|ch| ch.is_ascii_digit()) {
                        ""
                    } else {
                        &placeholder
                    };
                    if cursor_offset.is_none() || placeholder.starts_with('0') {
                        cursor_offset = Some(expanded.len());
                    }
                    expanded.push_str(text);
                    continue;
                }
            }
        }
        expanded.push(c);
    }

    let final_cursor = cursor_offset.unwrap_or(expanded.len());
    (expanded, final_cursor)
}

/// Computes a fuzzy match score for `candidate` against `query`.
/// Returns `Some(score)` if matches, or `None` if it does not match.
pub fn fuzzy_match(candidate: &str, query: &str) -> Option<i32> {
    if query.is_empty() {
        return Some(100);
    }

    if candidate.starts_with(query) {
        return Some(1000 + (100 - (candidate.len() as i32 - query.len() as i32)).max(0));
    }

    let query_chars_count = query.chars().count();
    let cand_prefix: String = candidate.chars().take(query_chars_count).collect();
    if cand_prefix.eq_ignore_ascii_case(query) {
        return Some(800 + (100 - (candidate.len() as i32 - query.len() as i32)).max(0));
    }

    let mut score = 500;
    let mut cand_chars = candidate.chars().enumerate();
    let mut prev_char: Option<char> = None;
    let mut prev_idx: Option<usize> = None;

    for q in query.chars() {
        let q_lower = q.to_ascii_lowercase();
        let mut matched = false;
        for (idx, c) in cand_chars.by_ref() {
            let is_boundary = idx == 0
                || prev_char == Some('_')
                || prev_char == Some(' ')
                || (prev_char.is_some_and(|p| p.is_lowercase()) && c.is_uppercase());
            prev_char = Some(c);

            if c.to_ascii_lowercase() == q_lower {
                if c == q {
                    score += 10;
                }
                if let Some(prev) = prev_idx {
                    if idx == prev + 1 {
                        score += 30;
                    }
                }
                if is_boundary {
                    score += 25;
                }
                prev_idx = Some(idx);
                matched = true;
                break;
            }
        }
        if !matched {
            return None;
        }
    }

    score -= (candidate.len() as i32 - query.len() as i32).clamp(0, 100);
    Some(score)
}

/// The Autocomplete Popover Widget.
pub struct AutocompleteWidget {
    pub is_visible: bool,
    pub all_items: Vec<CompletionItem>,
    pub filtered_items: Vec<(CompletionItem, i32)>,
    pub selected_index: usize,
    pub scroll_offset: usize,
    pub max_visible: usize,
    pub trigger_position: Position,
    pub trigger_char: Option<char>,
    pub filter_query: String,
    pub show_documentation: bool,
    pub last_bounds: Mutex<Option<Rect>>,
    pub last_doc_bounds: Mutex<Option<Rect>>,
    /// Quick-suggestions auto-trigger settings (`editor.quickSuggestions`).
    pub quick_suggestions: QuickSuggestionsConfig,
    /// Optional default commit characters when an item does not declare its own.
    pub default_commit_characters: Vec<char>,
    /// Extended metadata keyed by item label (`additionalTextEdits`, `commitCharacters`, `data`, etc.).
    item_extras: HashMap<String, CompletionItemExtras>,
    resolve_hook: Option<CompletionResolveHook>,
    /// Text of the trigger line before `trigger_position`, for items whose `replace_start`
    /// lies before it.
    anchor_line_prefix: String,
}

impl Default for AutocompleteWidget {
    fn default() -> Self {
        Self::new()
    }
}

impl AutocompleteWidget {
    pub fn new() -> Self {
        Self {
            is_visible: false,
            all_items: Vec::new(),
            filtered_items: Vec::new(),
            selected_index: 0,
            scroll_offset: 0,
            max_visible: 8,
            trigger_position: Position::new(0, 0),
            trigger_char: None,
            filter_query: String::new(),
            show_documentation: true,
            last_bounds: Mutex::new(None),
            last_doc_bounds: Mutex::new(None),
            quick_suggestions: QuickSuggestionsConfig::default(),
            default_commit_characters: Vec::new(),
            item_extras: HashMap::new(),
            resolve_hook: None,
            anchor_line_prefix: String::new(),
        }
    }

    /// Give the widget the trigger line's text before `trigger_position`, so items that
    /// replace more than the typed word (`replace_start`) filter on all of it, and refilter.
    pub fn set_anchor_line_prefix(&mut self, prefix: impl Into<String>) {
        self.anchor_line_prefix = prefix.into();
        if self.is_visible || !self.all_items.is_empty() {
            let query = self.filter_query.clone();
            self.update_filter(&query);
        }
    }

    /// The text `item` is filtered on: the typed word, or for an item whose `replace_start` is
    /// before the word, everything from there to the cursor.
    fn query_for_item<'a>(&'a self, item: &CompletionItem, query: &'a str) -> Cow<'a, str> {
        let Some(start) = item.replace_start else {
            return Cow::Borrowed(query);
        };
        if start.line != self.trigger_position.line
            || start.column >= self.trigger_position.column
        {
            return Cow::Borrowed(query);
        }
        let prefix = &self.anchor_line_prefix;
        let from = utf16_col_to_byte_offset(prefix, start.column).min(prefix.len());
        Cow::Owned(format!("{}{}", &prefix[from..], query))
    }

    /// Register a `completionItem/resolve` hook invoked automatically when items are selected.
    pub fn set_resolve_hook(&mut self, hook: CompletionResolveHook) {
        self.resolve_hook = Some(hook);
    }

    /// Attach extended LSP metadata (`additionalTextEdits`, `commitCharacters`, `data`, etc.)
    /// to an item identified by `label`.
    pub fn set_item_extras(&mut self, label: impl Into<String>, extras: CompletionItemExtras) {
        self.item_extras.insert(label.into(), extras);
    }

    /// Read extended metadata for an item by label.
    pub fn item_extras(&self, label: &str) -> Option<&CompletionItemExtras> {
        self.item_extras.get(label)
    }

    /// Show completion items together with their extended LSP metadata.
    pub fn show_with_extras(
        &mut self,
        items: Vec<(CompletionItem, CompletionItemExtras)>,
        pos: Position,
        trigger_char: Option<char>,
    ) {
        self.item_extras.clear();
        let mut plain = Vec::with_capacity(items.len());
        for (item, extras) in items {
            self.item_extras.insert(item.label.clone(), extras);
            plain.push(item);
        }
        self.show(plain, pos, trigger_char);
    }

    pub fn show(
        &mut self,
        items: Vec<CompletionItem>,
        pos: Position,
        trigger_char: Option<char>,
    ) {
        self.all_items = items;
        self.trigger_position = pos;
        self.trigger_char = trigger_char;
        self.anchor_line_prefix.clear();
        self.filter_query.clear();
        self.selected_index = 0;
        self.scroll_offset = 0;
        self.update_filter("");
        self.is_visible = !self.filtered_items.is_empty();
        if self.is_visible {
            self.resolve_selected();
        }
    }

    pub fn hide(&mut self) {
        self.is_visible = false;
        self.anchor_line_prefix.clear();
        self.all_items.clear();
        self.filtered_items.clear();
        self.item_extras.clear();
        self.filter_query.clear();
        self.selected_index = 0;
        self.scroll_offset = 0;
        *self.last_bounds.lock() = None;
        *self.last_doc_bounds.lock() = None;
    }

    pub fn update_filter(&mut self, query: &str) {
        self.filter_query = query.to_string();
        let mut matches = Vec::new();

        for item in &self.all_items {
            let filter_text = item.effective_filter_text();
            let item_query = self.query_for_item(item, query);
            if let Some(mut score) = fuzzy_match(filter_text, &item_query) {
                if self
                    .item_extras
                    .get(&item.label)
                    .is_some_and(|e| e.preselect)
                {
                    score += 500;
                }
                matches.push((item.clone(), score));
            }
        }

        matches.sort_by(|a, b| {
            b.1.cmp(&a.1).then_with(|| {
                let sort_a = a.0.sort_text.as_deref().unwrap_or(&a.0.label);
                let sort_b = b.0.sort_text.as_deref().unwrap_or(&b.0.label);
                sort_a.cmp(sort_b)
            })
        });

        self.filtered_items = matches;
        self.is_visible = !self.filtered_items.is_empty();
        if self.filtered_items.is_empty() {
            self.selected_index = 0;
            self.scroll_offset = 0;
        } else {
            self.selected_index = self.selected_index.min(self.filtered_items.len() - 1);
            self.adjust_scroll();
            self.resolve_selected();
        }
    }

    pub fn select_next(&mut self) {
        if self.filtered_items.is_empty() {
            return;
        }
        self.selected_index = (self.selected_index + 1) % self.filtered_items.len();
        self.adjust_scroll();
        self.resolve_selected();
    }

    pub fn select_prev(&mut self) {
        if self.filtered_items.is_empty() {
            return;
        }
        if self.selected_index == 0 {
            self.selected_index = self.filtered_items.len() - 1;
        } else {
            self.selected_index -= 1;
        }
        self.adjust_scroll();
        self.resolve_selected();
    }

    /// Invokes the registered `completionItem/resolve` hook on the currently selected item
    /// if not already resolved, merging `detail`, `documentation`, `insert_text`,
    /// `additional_text_edits`, and `commit_characters`.
    pub fn resolve_selected(&mut self) -> bool {
        let Some(hook) = self.resolve_hook.as_ref().cloned() else {
            return false;
        };
        let Some((item, _)) = self.filtered_items.get(self.selected_index) else {
            return false;
        };
        let label = item.label.clone();
        if self
            .item_extras
            .get(&label)
            .is_some_and(|e| e.resolved)
        {
            return false;
        }
        let data = self
            .item_extras
            .get(&label)
            .and_then(|e| e.data.clone());
        let Some(resolved) = hook(item, data.as_ref()) else {
            return false;
        };

        if let Some((filt_item, _)) = self.filtered_items.get_mut(self.selected_index) {
            if let Some(d) = resolved.detail.clone() {
                filt_item.detail = Some(d);
            }
            if let Some(doc) = resolved.documentation.clone() {
                filt_item.documentation = Some(doc);
            }
            if let Some(ins) = resolved.insert_text.clone() {
                filt_item.insert_text = Some(ins);
            }
        }
        for orig in &mut self.all_items {
            if orig.label == label {
                if let Some(d) = resolved.detail.clone() {
                    orig.detail = Some(d);
                }
                if let Some(doc) = resolved.documentation.clone() {
                    orig.documentation = Some(doc);
                }
                if let Some(ins) = resolved.insert_text.clone() {
                    orig.insert_text = Some(ins);
                }
            }
        }
        let entry = self.item_extras.entry(label).or_default();
        if !resolved.additional_text_edits.is_empty() {
            entry.additional_text_edits = resolved.additional_text_edits;
        }
        if !resolved.commit_characters.is_empty() {
            entry.commit_characters = resolved.commit_characters;
        }
        entry.resolved = true;
        true
    }

    /// Returns `true` if typing `ch` should commit the currently selected completion item.
    pub fn is_commit_character(&self, ch: char) -> bool {
        if !self.is_visible {
            return false;
        }
        let Some(sel) = self.selected_item() else {
            return false;
        };
        if let Some(extras) = self.item_extras.get(&sel.label) {
            if !extras.commit_characters.is_empty() {
                return extras.commit_characters.contains(&ch);
            }
        }
        self.default_commit_characters.contains(&ch)
    }

    fn adjust_scroll(&mut self) {
        if self.selected_index < self.scroll_offset {
            self.scroll_offset = self.selected_index;
        } else if self.selected_index >= self.scroll_offset + self.max_visible {
            self.scroll_offset = self.selected_index - self.max_visible + 1;
        }
    }

    pub fn selected_item(&self) -> Option<&CompletionItem> {
        self.filtered_items
            .get(self.selected_index)
            .map(|(item, _)| item)
    }

    /// Commits the currently selected item into the piece table buffer (UTF-16-safe),
    /// applying any `additionalTextEdits` (such as auto-imports) and updating undo history.
    pub fn commit(
        &mut self,
        buffer: &mut PieceTable,
        cursor_state: &mut CursorState,
        undo_stack: &mut UndoRedoStack,
    ) -> Option<CompletionItem> {
        self.commit_internal(buffer, cursor_state, undo_stack, None, None, false)
            .map(|(item, _)| item)
    }

    /// Commits the currently selected item and appends the triggering commit character `ch`
    /// (e.g. `.`, `(`, `;`) after the inserted completion.
    pub fn commit_with_character(
        &mut self,
        ch: char,
        buffer: &mut PieceTable,
        cursor_state: &mut CursorState,
        undo_stack: &mut UndoRedoStack,
    ) -> Option<CompletionItem> {
        self.commit_internal(buffer, cursor_state, undo_stack, Some(ch), None, false)
            .map(|(item, _)| item)
    }

    /// Commits the currently selected item with full [`crate::snippets::SnippetContext`]
    /// expansion, returning a live [`crate::snippets::SnippetSession`] whenever the committed
    /// item contains interactive tabstops, mirrors, or choices.
    pub fn commit_with_snippet_context(
        &mut self,
        buffer: &mut PieceTable,
        cursor_state: &mut CursorState,
        undo_stack: &mut UndoRedoStack,
        commit_char: Option<char>,
        snippet_ctx: Option<&crate::snippets::SnippetContext>,
        use_crlf: bool,
    ) -> Option<(CompletionItem, Option<crate::snippets::SnippetSession>)> {
        self.commit_internal(
            buffer,
            cursor_state,
            undo_stack,
            commit_char,
            snippet_ctx,
            use_crlf,
        )
    }

    fn commit_internal(
        &mut self,
        buffer: &mut PieceTable,
        cursor_state: &mut CursorState,
        undo_stack: &mut UndoRedoStack,
        commit_char: Option<char>,
        snippet_ctx: Option<&crate::snippets::SnippetContext>,
        use_crlf: bool,
    ) -> Option<(CompletionItem, Option<crate::snippets::SnippetSession>)> {
        self.resolve_selected();
        let item = self.selected_item()?.clone();
        let extras = self.item_extras.get(&item.label).cloned().unwrap_or_default();
        let current_pos = cursor_state.primary().active;

        // UTF-16 column range on the trigger line; an item may replace from further back
        // (its `textEdit` start, such as a whole Emmet abbreviation).
        let replace_start_pos = if current_pos.line == self.trigger_position.line {
            let anchor = item
                .replace_start
                .filter(|s| s.line == current_pos.line)
                .map_or(self.trigger_position.column, |s| s.column);
            Position::new(current_pos.line, anchor.min(current_pos.column))
        } else {
            current_pos
        };

        let start_offset =
            buffer.position_to_offset(replace_start_pos.line, replace_start_pos.column);
        let end_offset = buffer.position_to_offset(current_pos.line, current_pos.column);

        let raw_insert = item.effective_insert_text();
        let is_snippet = extras.is_snippet || item.kind == Some(CompletionItemKind::Snippet);
        let has_snippet_syntax = is_snippet || raw_insert.contains('$');

        let mut expanded_for_session: Option<crate::snippets::ExpandedSnippet> = None;
        let (mut inserted_text, mut cursor_rel_offset) = if has_snippet_syntax {
            if let Some(ctx) = snippet_ctx {
                let mut exp = crate::snippets::expand_snippet_with_context(raw_insert, ctx);
                if use_crlf {
                    crate::snippets::convert_expanded_snippet_to_crlf(&mut exp);
                }
                let needs_live_session = exp.tabstops.iter().any(|g| {
                    g.index != 0
                        || !g.choices.is_empty()
                        || g.sites.len() > 1
                        || g.sites.iter().any(|s| s.end > s.start)
                });
                let cursor_off = exp
                    .tabstops
                    .first()
                    .and_then(|g| g.sites.first())
                    .map(|s| s.end)
                    .unwrap_or(exp.text.len());
                let text = exp.text.clone();
                if needs_live_session && commit_char.is_none() {
                    expanded_for_session = Some(exp);
                }
                (text, cursor_off)
            } else {
                expand_snippet(raw_insert)
            }
        } else {
            let s = raw_insert.to_string();
            let len = s.len();
            (s, len)
        };

        if let Some(ch) = commit_char {
            // Insert commit char at cursor landing offset (or end) if not already right there
            let already_present = inserted_text
                .get(cursor_rel_offset..)
                .is_some_and(|rest| rest.starts_with(ch));
            if !already_present {
                if inserted_text.is_char_boundary(cursor_rel_offset) {
                    inserted_text.insert(cursor_rel_offset, ch);
                    cursor_rel_offset += ch.len_utf8();
                } else {
                    inserted_text.push(ch);
                    cursor_rel_offset = inserted_text.len();
                }
            }
        }

        // Convert primary edit + all `additionalTextEdits` into UTF-8 byte offsets before mutating.
        let mut all_edits: Vec<(usize, usize, String, bool)> =
            Vec::with_capacity(1 + extras.additional_text_edits.len());
        all_edits.push((start_offset, end_offset, inserted_text.clone(), true));

        for add_edit in &extras.additional_text_edits {
            let s = buffer
                .position_to_offset(add_edit.range.start.line, add_edit.range.start.column)
                .min(buffer.len());
            let e = buffer
                .position_to_offset(add_edit.range.end.line, add_edit.range.end.column)
                .min(buffer.len());
            let (s, e) = if s <= e { (s, e) } else { (e, s) };
            // Skip overlapping additional edits that collide with the primary replacement range
            if e <= start_offset || s >= end_offset {
                all_edits.push((s, e, add_edit.new_text.clone(), false));
            }
        }

        // Sort descending by start offset so applying edits never invalidates earlier offsets
        all_edits.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));

        let mut primary_final_start = start_offset;
        for (s, e, ref new_text, is_primary) in &all_edits {
            if !is_primary && *e <= start_offset {
                let delta = new_text.len() as isize - (*e - *s) as isize;
                primary_final_start = (primary_final_start as isize + delta).max(0) as usize;
            }
        }

        let mut undo_edits = Vec::with_capacity(all_edits.len());
        for (s, e, new_text, _) in all_edits {
            let del_len = e.saturating_sub(s);
            if del_len > 0 {
                let deleted = buffer.delete(s, del_len);
                buffer.insert(s, &new_text);
                undo_edits.push(TextEdit::replace(s, &deleted, &new_text));
            } else if !new_text.is_empty() {
                buffer.insert(s, &new_text);
                undo_edits.push(TextEdit::insert(s, &new_text));
            }
        }

        if undo_edits.len() == 1 {
            undo_stack.push_edit(undo_edits.remove(0));
        } else if !undo_edits.is_empty() {
            undo_stack.begin_group();
            for edit in undo_edits {
                undo_stack.push_edit(edit);
            }
            undo_stack.end_group();
        }

        let live_session = expanded_for_session.and_then(|exp| {
            crate::snippets::SnippetSession::from_expanded(primary_final_start, exp)
        });

        if let Some(ref session) = live_session {
            if let Some((sel_start, sel_end)) = session.active_primary_span() {
                let (s_line, s_col) = buffer.offset_to_position(sel_start.min(buffer.len()));
                let (e_line, e_col) = buffer.offset_to_position(sel_end.min(buffer.len()));
                cursor_state.selections = vec![crate::cursor::Selection::new(
                    Position::new(s_line, s_col),
                    Position::new(e_line, e_col),
                )];
            }
        } else {
            // Land cursor safely on a UTF-8 char boundary & convert back to UTF-16 Position
            let final_offset = (primary_final_start + cursor_rel_offset).min(buffer.len());
            let (new_line, new_col) = buffer.offset_to_position(final_offset);
            cursor_state.set_primary(Position::new(new_line, new_col));
        }

        self.hide();
        Some((item, live_session))
    }

    /// Renders the autocomplete popover overlay and documentation preview panel.
    pub fn render(
        &self,
        cursor_anchor: Point,
        editor_bounds: Rect,
        theme: &WorkbenchThemeStyles,
        font: &FontMetrics,
        scene: &mut Scene,
    ) {
        if !self.is_visible
            || self.filtered_items.is_empty()
            || !cursor_anchor.x.is_finite()
            || !cursor_anchor.y.is_finite()
            || !editor_bounds.is_finite_positive()
            || !font.is_finite()
        {
            return;
        }

        let item_h = 24.0;
        let list_w = 280.0f32;
        let visible_count = self.filtered_items.len().min(self.max_visible);
        let list_h = visible_count as f32 * item_h + 4.0;
        if !list_h.is_finite() || list_h <= 0.0 {
            return;
        }

        let mut list_x = cursor_anchor.x;
        let mut list_y = cursor_anchor.y + font.line_height + 2.0;

        if !list_y.is_finite()
            || !(list_y + list_h).is_finite()
            || list_y + list_h > editor_bounds.max_y() - 10.0
        {
            list_y = (cursor_anchor.y - list_h - 2.0).max(editor_bounds.min_y());
        }

        if !(list_x + list_w).is_finite() || list_x + list_w > editor_bounds.max_x() - 10.0 {
            list_x = (editor_bounds.max_x() - list_w - 10.0).max(editor_bounds.min_x());
        }

        let list_rect = Rect::from_xywh(list_x, list_y, list_w, list_h);
        if !list_rect.is_finite_positive() {
            return;
        }
        *self.last_bounds.lock() = Some(list_rect);

        let bg_color = theme.widgets.suggest_bg;
        let border_color = theme.widgets.suggest_border;
        scene.push_finite_quad(
            Quad::new(list_rect)
                .with_background(bg_color)
                .with_border_edges(border_color, Edges::all(1.0)),
        );

        let start_idx = self.scroll_offset;
        let end_idx = (start_idx + self.max_visible).min(self.filtered_items.len());

        for (i, idx) in (start_idx..end_idx).enumerate() {
            let (item, _) = &self.filtered_items[idx];
            let is_selected = idx == self.selected_index;
            let item_y = list_y + 2.0 + i as f32 * item_h;
            let item_rect = Rect::from_xywh(list_x + 2.0, item_y, list_w - 4.0, item_h);
            let badge_y = item_y + (item_h - font.line_height) / 2.0;

            if !item_y.is_finite()
                || !item_rect.is_finite()
                || !badge_y.is_finite()
                || !(badge_y + font.line_height).is_finite()
            {
                break;
            }

            if is_selected {
                scene.push_finite_quad(
                    Quad::new(item_rect)
                        .with_background(theme.widgets.suggest_selected_bg)
                        .with_border_edges(
                            theme.activity_bar_active_border,
                            Edges::new(0.0, 0.0, 0.0, 2.0),
                        ),
                );
            }

            let kind = item.kind.unwrap_or(CompletionItemKind::Text);
            let badge_sym = codicon(kind.codicon_name()).unwrap_or('?');
            let badge_color = kind.badge_color();
            let badge_x = list_x + 8.0;

            scene.push_finite_text(
                GlyphRun::new(
                    badge_sym.to_string(),
                    Point::new(badge_x, badge_y),
                    Rect::from_xywh(badge_x, badge_y, 14.0, font.line_height),
                    badge_color,
                    font.font_size,
                )
                .with_font_family(CODICON_FONT_FAMILY),
            );

            let label_x = badge_x + 18.0;
            let label_fg = if is_selected {
                theme.command_palette_fg
            } else {
                theme.editor_foreground
            };
            let is_deprecated = self
                .item_extras
                .get(&item.label)
                .is_some_and(|e| e.deprecated);

            let mut run = GlyphRun::new(
                item.label.clone(),
                Point::new(label_x, badge_y),
                Rect::from_xywh(label_x, badge_y, 140.0, font.line_height),
                label_fg,
                font.font_size,
            )
            .with_font_metrics(font);
            if is_deprecated {
                run.strikethrough = true;
            }
            scene.push_finite_text(run);

            if let Some(detail) = &item.detail {
                let detail_fg = Rgba::new(0.60, 0.60, 0.60, 0.85);
                let detail_size = font.font_size * 0.85;
                let raw_detail_w = font.measure_styled_text(
                    detail,
                    &font.font_family,
                    detail_size,
                    false,
                    true,
                );
                let detail_w = if raw_detail_w.is_finite() {
                    raw_detail_w.clamp(0.0, 90.0)
                } else {
                    90.0
                };
                let detail_x = list_x + list_w - detail_w - 8.0;
                scene.push_finite_text(
                    GlyphRun::new(
                        detail.clone(),
                        Point::new(detail_x, badge_y),
                        Rect::from_xywh(detail_x, badge_y, detail_w, font.line_height),
                        detail_fg,
                        detail_size,
                    )
                    .with_font_metrics(font)
                    .with_style(false, true, false),
                );
            }
        }

        if self.show_documentation {
            if let Some(selected) = self.selected_item() {
                if selected.detail.is_some() || selected.documentation.is_some() {
                    let doc_w = 280.0f32;
                    let doc_h = list_h.max(120.0);

                    let mut doc_x = list_x + list_w + 4.0;
                    if !(doc_x + doc_w).is_finite() || doc_x + doc_w > editor_bounds.max_x() - 10.0
                    {
                        if list_x - doc_w - 4.0 >= editor_bounds.min_x() {
                            doc_x = list_x - doc_w - 4.0;
                        } else {
                            doc_x =
                                (editor_bounds.max_x() - doc_w - 10.0).max(editor_bounds.min_x());
                        }
                    }

                    let mut doc_y = list_y;
                    if !(doc_y + doc_h).is_finite() || doc_y + doc_h > editor_bounds.max_y() - 10.0
                    {
                        doc_y = (editor_bounds.max_y() - doc_h - 10.0).max(editor_bounds.min_y());
                    }

                    let doc_rect = Rect::from_xywh(doc_x, doc_y, doc_w, doc_h);
                    if !doc_rect.is_finite_positive() {
                        return;
                    }
                    *self.last_doc_bounds.lock() = Some(doc_rect);

                    scene.push_finite_quad(
                        Quad::new(doc_rect)
                            .with_background(theme.widgets.widget_bg)
                            .with_border_edges(border_color, Edges::all(1.0)),
                    );

                    let mut cur_y = doc_y + 8.0;
                    if !cur_y.is_finite() {
                        return;
                    }

                    if let Some(detail) = &selected.detail {
                        if cur_y.is_finite() && (cur_y + font.line_height).is_finite() {
                            scene.push_finite_text(
                                GlyphRun::new(
                                    detail.clone(),
                                    Point::new(doc_x + 8.0, cur_y),
                                    Rect::from_xywh(
                                        doc_x + 8.0,
                                        cur_y,
                                        doc_w - 16.0,
                                        font.line_height,
                                    ),
                                    theme.editor_foreground,
                                    font.font_size * 0.9,
                                )
                                .with_font_metrics(font)
                                .with_style(true, false, false),
                            );
                            cur_y += font.line_height + 4.0;

                            if cur_y.is_finite() && (cur_y + 1.0).is_finite() {
                                scene.push_finite_quad(
                                    Quad::new(Rect::from_xywh(
                                        doc_x + 8.0,
                                        cur_y,
                                        doc_w - 16.0,
                                        1.0,
                                    ))
                                    .with_background(border_color),
                                );
                                cur_y += 6.0;
                            }
                        }
                    }

                    if let Some(doc) = &selected.documentation {
                        let doc_fg = Rgba::new(0.80, 0.80, 0.80, 1.0);
                        for line in doc.lines() {
                            if !cur_y.is_finite()
                                || !(cur_y + font.line_height).is_finite()
                                || cur_y + font.line_height > doc_y + doc_h - 4.0
                            {
                                break;
                            }
                            scene.push_finite_text(
                                GlyphRun::new(
                                    line.to_string(),
                                    Point::new(doc_x + 8.0, cur_y),
                                    Rect::from_xywh(
                                        doc_x + 8.0,
                                        cur_y,
                                        doc_w - 16.0,
                                        font.line_height,
                                    ),
                                    doc_fg,
                                    font.font_size * 0.85,
                                )
                                .with_font_metrics(font),
                            );
                            cur_y += font.line_height;
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An item that replaces more than the typed word (a whole Emmet abbreviation) filters on
    /// the text from its `replace_start`, so `3` doesn't rank `h3` over `ul>li*3`, and commits
    /// over all of it.
    #[test]
    fn item_with_replace_start_filters_and_commits_over_its_whole_range() {
        let line = "ul>li*3";
        let mut emmet = CompletionItem::new("ul>li*3")
            .with_kind(CompletionItemKind::Snippet)
            .with_insert_text("<ul></ul>");
        emmet.replace_start = Some(Position::new(0, 0));
        let mut widget = AutocompleteWidget::new();
        widget.show(
            vec![CompletionItem::new("h3"), emmet, CompletionItem::new("ul")],
            Position::new(0, 6),
            None,
        );
        widget.update_filter("3");
        widget.set_anchor_line_prefix("ul>li*");
        let labels: Vec<&str> = widget
            .filtered_items
            .iter()
            .map(|(i, _)| i.label.as_str())
            .collect();
        assert_eq!(labels.first(), Some(&"ul>li*3"));
        assert!(!labels.contains(&"ul"), "`ul` doesn't match `ul>li*3`");

        let mut buffer = PieceTable::from_str(line);
        let mut cursor = CursorState::new();
        cursor.set_primary(Position::new(0, 7));
        let mut undo = UndoRedoStack::new();
        let committed = widget.commit(&mut buffer, &mut cursor, &mut undo).unwrap();
        assert_eq!(committed.label, "ul>li*3");
        assert_eq!(buffer.to_string(), "<ul></ul>");
    }

    #[test]
    fn test_snippet_expansion() {
        let (text1, offset1) = expand_snippet("println!(\"{}\", $0);");
        assert_eq!(text1, "println!(\"{}\", );");
        assert_eq!(offset1, 15);

        let (text2, offset2) = expand_snippet("fn ${1:name}() {\n    $0\n}");
        assert_eq!(text2, "fn name() {\n    \n}");
        assert_eq!(offset2, 16);

        let (text2b, offset2b) = expand_snippet("fn ${1:name}();");
        assert_eq!(text2b, "fn name();");
        assert_eq!(offset2b, 3);

        let (text3, offset3) = expand_snippet("simple_ident");
        assert_eq!(text3, "simple_ident");
        assert_eq!(offset3, 12);

        let (text4, offset4) = expand_snippet("assert_eq!($1, $2);");
        assert_eq!(text4, "assert_eq!(, );");
        assert_eq!(offset4, 11);

        let (text5, offset5) = expand_snippet("let x = ${1};");
        assert_eq!(text5, "let x = ;");
        assert_eq!(offset5, 8);

        let (text6, _) = expand_snippet("choose(${1|alpha,beta|});");
        assert_eq!(text6, "choose(alpha);");
    }

    #[test]
    fn test_fuzzy_matching_and_ranking() {
        assert!(fuzzy_match("println!", "pri").unwrap() > 800);
        assert!(fuzzy_match("to_string", "ts").is_some());
        assert!(fuzzy_match("clone", "cl").is_some());
        assert!(fuzzy_match("clone", "xyz").is_none());

        let score_prefix = fuzzy_match("clone", "cl").unwrap();
        let score_subseq = fuzzy_match("collect", "cl").unwrap();
        assert!(score_prefix >= score_subseq);

        assert!(fuzzy_match("日本語_test", "a").is_none());
        assert!(fuzzy_match("✓_check", "✓").is_some());
        assert!(fuzzy_match("✓_check", "c").is_some());
    }

    #[test]
    fn test_autocomplete_widget_filter_and_commit() {
        let mut widget = AutocompleteWidget::new();
        let items = vec![
            CompletionItem::new("clone")
                .with_kind(CompletionItemKind::Method)
                .with_detail("fn(&self) -> Self")
                .with_doc("Returns a copy of the value.")
                .with_insert_text("clone()"),
            CompletionItem::new("collect")
                .with_kind(CompletionItemKind::Method)
                .with_insert_text("collect()"),
            CompletionItem::new("println!")
                .with_kind(CompletionItemKind::Snippet)
                .with_insert_text("println!(\"{}\", $0);"),
        ];

        widget.show(items, Position::new(0, 12), Some('.'));
        assert!(widget.is_visible);
        assert_eq!(widget.filtered_items.len(), 3);

        widget.update_filter("cl");
        assert_eq!(widget.filtered_items.len(), 2);
        assert_eq!(widget.selected_item().unwrap().label, "clone");

        widget.select_next();
        assert_eq!(widget.selected_item().unwrap().label, "collect");

        widget.select_prev();
        assert_eq!(widget.selected_item().unwrap().label, "clone");

        let mut buffer = PieceTable::from_str("let x = foo.cl;");
        let mut cursor_state = CursorState::new();
        cursor_state.set_primary(Position::new(0, 14));
        let mut undo_stack = UndoRedoStack::new();

        let committed = widget.commit(&mut buffer, &mut cursor_state, &mut undo_stack);
        assert!(committed.is_some());
        assert_eq!(committed.unwrap().label, "clone");
        assert_eq!(buffer.to_string(), "let x = foo.clone();");
        assert!(!widget.is_visible);
    }

    #[test]
    fn test_autocomplete_widget_filter_empty_dismisses() {
        let mut widget = AutocompleteWidget::new();
        let items = vec![CompletionItem::new("clone")];
        widget.show(items, Position::new(0, 0), None);
        assert!(widget.is_visible);

        widget.update_filter("zzz");
        assert!(!widget.is_visible);
        assert!(widget.filtered_items.is_empty());
    }

    #[test]
    fn test_autocomplete_render_extreme_bounds_and_invalid_font_no_non_finite() {
        use rustcode_platform::render::SceneNode;

        let mut widget = AutocompleteWidget::new();
        widget.show_documentation = true;
        widget.show(
            vec![
                CompletionItem::new("println!")
                    .with_kind(CompletionItemKind::Snippet)
                    .with_detail("macro_rules! println")
                    .with_doc("Line 1 documentation.\nLine 2 documentation."),
                CompletionItem::new("clone")
                    .with_kind(CompletionItemKind::Method)
                    .with_detail("fn(&self) -> Self"),
            ],
            Position::new(0, 0),
            None,
        );

        let theme = WorkbenchThemeStyles::dark_default();
        let base_font = FontMetrics::default_monospace();

        for bad_font in [
            FontMetrics {
                char_width: f32::NAN,
                ..base_font.clone()
            },
            FontMetrics {
                char_width: -1.0,
                ..base_font.clone()
            },
            FontMetrics {
                char_width: f32::INFINITY,
                ..base_font.clone()
            },
            FontMetrics {
                font_size: -2.0,
                ..base_font.clone()
            },
            FontMetrics {
                line_height: 0.0,
                ..base_font.clone()
            },
        ] {
            let mut scene = Scene::new();
            widget.render(
                Point::new(100.0, 100.0),
                Rect::from_xywh(0.0, 0.0, 800.0, 600.0),
                &theme,
                &bad_font,
                &mut scene,
            );
            assert!(scene.is_empty());
        }

        for (anchor, bounds, lh) in [
            (
                Point::new(100.0, 2.5e38),
                Rect::from_xywh(0.0, 2.5e38, 800.0, 0.9e38),
                1e38_f32,
            ),
            (
                Point::new(100.0, 0.0),
                Rect::from_xywh(0.0, 0.0, f32::MAX, f32::MAX),
                2.5e38_f32,
            ),
            (
                Point::new(1e38, 1e38),
                Rect::from_xywh(1e38, 1e38, 1e38, 1e38),
                2.5e38_f32,
            ),
        ] {
            let extreme_font = FontMetrics {
                line_height: lh,
                ..base_font.clone()
            };
            let mut scene = Scene::new();
            widget.render(anchor, bounds, &theme, &extreme_font, &mut scene);
            for node in scene.nodes() {
                match node {
                    SceneNode::PushClip(r) => assert!(r.is_finite()),
                    SceneNode::PopClip => {}
                    SceneNode::Quad(q) => assert!(q.bounds.is_finite()),
                    SceneNode::Shadow(s) => assert!(s.bounds.is_finite()),
                    SceneNode::GlyphRun(g) => {
                        assert!(g.origin.x.is_finite() && g.origin.y.is_finite());
                        assert!(g.bounds.is_finite());
                    }
                    SceneNode::RoundedShadow(rs) => assert!(rs.shadow.bounds.is_finite()),
                    SceneNode::Image(img) => assert!(img.bounds.is_finite()),
                    SceneNode::Path(p) => {
                        assert!(p.points.iter().all(|pt| pt.x.is_finite() && pt.y.is_finite()));
                    }
                    SceneNode::PushTransform(t) => assert!(t.m.iter().all(|v| v.is_finite())),
                    SceneNode::PopTransform => {}
                }
            }
        }
    }

    #[test]
    fn test_autocomplete_utf16_resolve_additional_edits_commit_chars_and_quick_suggestions() {
        // Quick suggestions checks
        let qcfg = QuickSuggestionsConfig::default();
        assert!(should_trigger_quick_suggest("let 🚀 = foo", 12, false, false, &qcfg));
        assert!(!should_trigger_quick_suggest("// foo", 6, true, false, &qcfg));
        assert!(!should_trigger_quick_suggest("\"foo\"", 4, false, true, &qcfg));

        let mut widget = AutocompleteWidget::new();
        widget.set_resolve_hook(Arc::new(|item, _data| {
            if item.label == "HashMap" {
                Some(ResolvedCompletionItem {
                    detail: Some("std::collections::HashMap".into()),
                    documentation: Some("A hash map implemented with quadratic probing.".into()),
                    insert_text: None,
                    additional_text_edits: vec![CompletionTextEdit {
                        range: Range::new(Position::new(0, 0), Position::new(0, 0)),
                        new_text: "use std::collections::HashMap;\n".into(),
                    }],
                    commit_characters: vec![':', '('],
                })
            } else {
                None
            }
        }));

        widget.show(
            vec![CompletionItem::new("HashMap").with_kind(CompletionItemKind::Struct)],
            Position::new(1, 10), // UTF-16 col after "let 🚀 = " ("let "(4) + "🚀"(2) + " = "(3) = 9? check exact!)
            None,
        );

        // Verify resolve hook populated detail/doc/commit_characters automatically on show
        let sel = widget.selected_item().unwrap();
        assert_eq!(sel.detail.as_deref(), Some("std::collections::HashMap"));
        assert!(sel.documentation.is_some());
        assert!(widget.is_commit_character(':'));
        assert!(!widget.is_commit_character('x'));

        // UTF-16 safe commit with emoji prefix + additionalTextEdits auto-import + commit char `:`
        let mut buffer = PieceTable::from_str("\nlet 🚀 = Hash");
        // Line 1: "let "(4) + "🚀"(2) + " = "(3) = 9 -> "Hash" starts at UTF-16 col 9, ends at 13
        widget.trigger_position = Position::new(1, 9);
        let mut cursor_state = CursorState::new();
        cursor_state.set_primary(Position::new(1, 13));
        let mut undo_stack = UndoRedoStack::new();

        let committed =
            widget.commit_with_character(':', &mut buffer, &mut cursor_state, &mut undo_stack);
        assert!(committed.is_some());
        assert_eq!(
            buffer.to_string(),
            "use std::collections::HashMap;\n\nlet 🚀 = HashMap:"
        );
        // Cursor landed on line 2 right after `HashMap:` (UTF-16 col 17)
        assert_eq!(cursor_state.primary().active, Position::new(2, 17));
        // Single grouped undo reverses both completion AND auto-import!
        assert!(undo_stack.undo(&mut buffer).is_some());
        assert_eq!(buffer.to_string(), "\nlet 🚀 = Hash");
    }
}
