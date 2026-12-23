//! Interactive Output Panel View supporting structured channels, ANSI SGR colors & styles,
//! log/syntax highlighting, filter bar (`Ctrl+F` with text/regex/case-sensitive/`!exclude`),
//! word wrap toggle, log-level selector, text selection & clipboard copy, and clickable file links.

pub mod ansi;
pub mod highlight;

pub use ansi::{ansi_16_color, ansi_256_color, parse_ansi_line, strip_ansi, AnsiSpan, AnsiStyle, ParsedAnsiLine};
pub use highlight::{
    build_highlighted_spans, detect_file_links, detect_line_log_level, OutputFileLink,
    OutputLogLevel, OutputRenderSpan,
};

use crate::text_input::{TextInput, TextInputRenderStyle};
use parking_lot::RwLock;
use regex::{Regex, RegexBuilder};
use rustcode_platform::accessibility::{AccessibleNode, AccessibleRole};
use rustcode_platform::render::{
    default_monospace_font_family, Edges, EventResult, FontMetrics, GlyphRun, InputEvent, KeyCode,
    MouseButton, Point, Quad, Rect, Rgba, Scene, View, WorkbenchThemeStyles,
};

pub const DEFAULT_MAX_SCROLLBACK: usize = 5000;
const FILTER_REGEX_SIZE_LIMIT: usize = 128 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutputAction {
    SelectChannel(String),
    ClearChannel(String),
    ToggleAutoScroll(bool),
    ToggleChannelDropdown(bool),
    ToggleWordWrap(bool),
    SetLogLevel(OutputLogLevel),
    ToggleFilterBar(bool),
    FilterChanged(String),
    CopyText(String),
    OpenFileLink {
        path: String,
        line: Option<u32>,
        column: Option<u32>,
        raw: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutputClickTarget {
    ChannelDropdownToggle,
    ChannelOption(String),
    LogLevelDropdownToggle,
    LogLevelOption(OutputLogLevel),
    FilterToggle,
    FilterInput,
    FilterRegexToggle,
    FilterCaseToggle,
    FilterPrevMatch,
    FilterNextMatch,
    FilterClose,
    WordWrapToggle,
    CopyButton,
    ClearButton,
    AutoScrollToggle,
    FileLink {
        path: String,
        line: Option<u32>,
        column: Option<u32>,
        raw: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputChannelData {
    pub id: String,
    pub name: String,
    pub lines: Vec<String>,
    pub partial_line: String,
    pub visible: bool,
    pub ends_with_cr: bool,
}

/// Logical position inside the visible (ANSI-stripped, filtered) output rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct OutputTextPos {
    pub line: usize,
    pub col: usize,
}

/// Text selection range spanning visible output lines (character offsets in stripped plain text).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OutputSelection {
    pub anchor: OutputTextPos,
    pub active: OutputTextPos,
}

impl OutputSelection {
    pub fn ordered(&self) -> (OutputTextPos, OutputTextPos) {
        if self.anchor <= self.active {
            (self.anchor, self.active)
        } else {
            (self.active, self.anchor)
        }
    }

    pub fn is_empty(&self) -> bool {
        self.anchor == self.active
    }
}

/// Filter bar state (`Ctrl+F`) supporting plain text, regex, case sensitivity, and `!exclude`.
#[derive(Debug, Clone, Default)]
pub struct OutputFilterState {
    pub open: bool,
    pub focused: bool,
    pub input: TextInput,
    pub regex_mode: bool,
    pub case_sensitive: bool,
    pub active_match_index: usize,
    pub invalid_regex: Option<String>,
}

/// A visible output record after ANSI parsing, log-level filtering, and filter-bar matching.
#[derive(Debug, Clone)]
pub struct OutputVisibleLine {
    /// 1-based line number inside the raw channel buffer.
    pub source_line_number: usize,
    pub level: OutputLogLevel,
    pub parsed: ParsedAnsiLine,
    pub links: Vec<OutputFileLink>,
    /// Inclusive..exclusive character match ranges within `parsed.plain`.
    pub matches: Vec<(usize, usize)>,
}

/// One visual row rendered inside the log viewport (supports soft-wrap while preserving line numbers).
#[derive(Debug, Clone)]
struct VisualRow {
    visible_idx: usize,
    source_line_number: Option<usize>,
    char_start: usize,
    char_end: usize,
}

struct CompiledFilter {
    includes: Vec<FilterMatcher>,
    excludes: Vec<FilterMatcher>,
    error: Option<String>,
}

enum FilterMatcher {
    Literal { needle: String, case_sensitive: bool },
    Regex(Regex),
}

impl FilterMatcher {
    fn compile(pattern: &str, regex_mode: bool, case_sensitive: bool) -> Result<Self, String> {
        if regex_mode {
            RegexBuilder::new(pattern)
                .case_insensitive(!case_sensitive)
                .size_limit(FILTER_REGEX_SIZE_LIMIT)
                .build()
                .map(Self::Regex)
                .map_err(|e| e.to_string())
        } else {
            let needle = if case_sensitive {
                pattern.to_string()
            } else {
                pattern.to_lowercase()
            };
            Ok(Self::Literal {
                needle,
                case_sensitive,
            })
        }
    }

    fn is_match(&self, haystack: &str) -> bool {
        match self {
            Self::Regex(re) => re.is_match(haystack),
            Self::Literal {
                needle,
                case_sensitive,
            } => {
                if needle.is_empty() {
                    return true;
                }
                if *case_sensitive {
                    haystack.contains(needle.as_str())
                } else {
                    haystack.to_lowercase().contains(needle.as_str())
                }
            }
        }
    }

    fn find_char_ranges(&self, haystack: &str) -> Vec<(usize, usize)> {
        let mut ranges = Vec::new();
        match self {
            Self::Regex(re) => {
                for m in re.find_iter(haystack) {
                    if m.start() < m.end() {
                        let sc = haystack[..m.start()].chars().count();
                        let ec = haystack[..m.end()].chars().count();
                        ranges.push((sc, ec));
                    }
                }
            }
            Self::Literal {
                needle,
                case_sensitive,
            } => {
                if needle.is_empty() {
                    return ranges;
                }
                if *case_sensitive {
                    let mut offset = 0usize;
                    let n_chars = needle.chars().count();
                    while let Some(pos) = haystack[offset..].find(needle.as_str()) {
                        let abs = offset + pos;
                        let sc = haystack[..abs].chars().count();
                        ranges.push((sc, sc + n_chars));
                        offset = abs + needle.len();
                    }
                } else {
                    let h_chars: Vec<char> = haystack.chars().collect();
                    let n_chars: Vec<char> = needle.chars().collect();
                    if n_chars.len() <= h_chars.len() {
                        let mut i = 0usize;
                        while i + n_chars.len() <= h_chars.len() {
                            let matched = h_chars[i..i + n_chars.len()]
                                .iter()
                                .zip(n_chars.iter())
                                .all(|(hc, nc)| {
                                    let mut lower = hc.to_lowercase();
                                    lower.next() == Some(*nc) && lower.next().is_none()
                                });
                            if matched {
                                ranges.push((i, i + n_chars.len()));
                                i += n_chars.len();
                            } else {
                                i += 1;
                            }
                        }
                    }
                }
            }
        }
        ranges
    }
}

fn compile_filter(state: &OutputFilterState) -> CompiledFilter {
    let raw = state.input.text.trim();
    if raw.is_empty() {
        return CompiledFilter {
            includes: Vec::new(),
            excludes: Vec::new(),
            error: None,
        };
    }

    let mut includes = Vec::new();
    let mut excludes = Vec::new();

    if state.regex_mode {
        let (negated, pat) = if let Some(rest) = raw.strip_prefix('!') {
            (true, rest)
        } else {
            (false, raw)
        };
        if !pat.is_empty() {
            match FilterMatcher::compile(pat, true, state.case_sensitive) {
                Ok(m) => {
                    if negated {
                        excludes.push(m);
                    } else {
                        includes.push(m);
                    }
                }
                Err(e) => {
                    return CompiledFilter {
                        includes: Vec::new(),
                        excludes: Vec::new(),
                        error: Some(e),
                    };
                }
            }
        }
        return CompiledFilter {
            includes,
            excludes,
            error: None,
        };
    }

    // In plain-text mode, support `,`- or whitespace-separated `!exclude` clauses alongside
    // positive text queries (e.g. `error !deprecated`, `!trace`, or `"exact phrase"`).
    let tokens = split_filter_terms(raw);
    for (negated, term) in tokens {
        if term.is_empty() {
            continue;
        }
        if let Ok(m) = FilterMatcher::compile(&term, false, state.case_sensitive) {
            if negated {
                excludes.push(m);
            } else {
                includes.push(m);
            }
        }
    }

    CompiledFilter {
        includes,
        excludes,
        error: None,
    }
}

fn split_filter_terms(raw: &str) -> Vec<(bool, String)> {
    // If there is no `!` token anywhere and no quotes, treat the entire trimmed query as one
    // literal phrase so queries containing spaces like `"build failed"` or `hello world` match cleanly.
    let has_exclude = raw
        .split_whitespace()
        .any(|tok| tok.starts_with('!') && tok.len() > 1);
    if !has_exclude && !raw.contains('"') {
        return vec![(false, raw.to_string())];
    }

    let mut out = Vec::new();
    let chars: Vec<char> = raw.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        while i < chars.len() && (chars[i].is_whitespace() || chars[i] == ',') {
            i += 1;
        }
        if i >= chars.len() {
            break;
        }
        let mut negated = false;
        if chars[i] == '!' {
            negated = true;
            i += 1;
        }
        if i >= chars.len() {
            break;
        }
        let mut buf = String::new();
        if chars[i] == '"' {
            i += 1;
            while i < chars.len() && chars[i] != '"' {
                buf.push(chars[i]);
                i += 1;
            }
            if i < chars.len() && chars[i] == '"' {
                i += 1;
            }
        } else {
            while i < chars.len() && !chars[i].is_whitespace() && chars[i] != ',' {
                buf.push(chars[i]);
                i += 1;
            }
        }
        if !buf.is_empty() {
            out.push((negated, buf));
        }
    }
    out
}

#[derive(Debug, Clone)]
struct OutputPanelLayout {
    toolbar_rect: Rect,
    selector_rect: Rect,
    level_rect: Rect,
    filter_btn_rect: Rect,
    wrap_rect: Rect,
    copy_rect: Rect,
    clear_rect: Rect,
    auto_scroll_rect: Rect,
    filter_bar_rect: Option<Rect>,
    filter_input_rect: Option<Rect>,
    filter_case_rect: Option<Rect>,
    filter_regex_rect: Option<Rect>,
    filter_prev_rect: Option<Rect>,
    filter_next_rect: Option<Rect>,
    filter_close_rect: Option<Rect>,
    log_rect: Rect,
    gutter_width: f32,
    dropdown_rect: Rect,
    option_rects: Vec<(String, Rect)>,
    level_dropdown_rect: Rect,
    level_option_rects: Vec<(OutputLogLevel, Rect)>,
}

pub struct OutputPanelView {
    pub channels: Vec<OutputChannelData>,
    pub active_channel_id: Option<String>,
    pub auto_scroll: bool,
    pub dropdown_open: bool,
    pub log_level: OutputLogLevel,
    pub log_level_dropdown_open: bool,
    pub word_wrap: bool,
    pub filter: OutputFilterState,
    pub selection: Option<OutputSelection>,
    pub dragging_selection: bool,
    pub hovered_link: Option<(usize, OutputFileLink)>,
    pub last_copied_text: Option<String>,
    pub scroll_top: f32,
    pub max_scrollback: usize,
    pub last_action: Option<OutputAction>,
    pub click_targets: RwLock<Vec<(Rect, OutputClickTarget)>>,
    last_line_height: RwLock<f32>,
    last_content_height: RwLock<f32>,
    last_log_width: RwLock<f32>,
    last_font: RwLock<FontMetrics>,
    rendered_link_targets: RwLock<Vec<(Rect, usize, OutputFileLink)>>,
    /// Font family of the log text (`editor.fontFamily`, as VS Code's Output view is an
    /// editor); `None` uses the platform's default monospace family.
    pub log_font_family: Option<String>,
}

impl Default for OutputPanelView {
    fn default() -> Self {
        Self::new()
    }
}

impl OutputPanelView {
    pub fn new() -> Self {
        Self {
            channels: Vec::new(),
            active_channel_id: None,
            auto_scroll: true,
            dropdown_open: false,
            log_level: OutputLogLevel::Trace,
            log_level_dropdown_open: false,
            word_wrap: false,
            filter: OutputFilterState::default(),
            selection: None,
            dragging_selection: false,
            hovered_link: None,
            last_copied_text: None,
            scroll_top: 0.0,
            max_scrollback: DEFAULT_MAX_SCROLLBACK,
            last_action: None,
            click_targets: RwLock::new(Vec::new()),
            last_line_height: RwLock::new(18.0),
            last_content_height: RwLock::new(160.0),
            last_log_width: RwLock::new(560.0),
            last_font: RwLock::new(FontMetrics::default_monospace()),
            rendered_link_targets: RwLock::new(Vec::new()),
            log_font_family: None,
        }
    }

    pub fn ensure_channel(&mut self, id: &str, name: &str) -> &mut OutputChannelData {
        if let Some(pos) = self.channels.iter().position(|c| c.id == id) {
            if self.channels[pos].name != name {
                self.channels[pos].name = name.to_string();
            }
            return &mut self.channels[pos];
        }
        self.channels.push(OutputChannelData {
            id: id.to_string(),
            name: name.to_string(),
            lines: Vec::new(),
            partial_line: String::new(),
            visible: false,
            ends_with_cr: false,
        });
        if self.active_channel_id.is_none() {
            self.active_channel_id = Some(id.to_string());
        }
        self.channels.last_mut().unwrap()
    }

    pub fn select_channel(&mut self, id_or_name: &str) -> bool {
        if let Some(ch) = self
            .channels
            .iter()
            .find(|c| c.id == id_or_name || c.name == id_or_name)
        {
            let changed = self.active_channel_id.as_deref() != Some(ch.id.as_str());
            self.active_channel_id = Some(ch.id.clone());
            self.dropdown_open = false;
            self.log_level_dropdown_open = false;
            if changed {
                self.scroll_top = 0.0;
                self.selection = None;
                self.hovered_link = None;
                self.filter.active_match_index = 0;
            }
            true
        } else {
            false
        }
    }

    pub fn set_log_level(&mut self, level: OutputLogLevel) {
        self.log_level = level;
        self.log_level_dropdown_open = false;
        self.selection = None;
        self.filter.active_match_index = 0;
        self.last_action = Some(OutputAction::SetLogLevel(level));
    }

    pub fn set_word_wrap(&mut self, enabled: bool) {
        self.word_wrap = enabled;
        self.last_action = Some(OutputAction::ToggleWordWrap(enabled));
    }

    pub fn toggle_word_wrap(&mut self) -> bool {
        let next = !self.word_wrap;
        self.set_word_wrap(next);
        next
    }

    pub fn open_filter_bar(&mut self) {
        self.filter.open = true;
        self.filter.focused = true;
        self.last_action = Some(OutputAction::ToggleFilterBar(true));
    }

    pub fn close_filter_bar(&mut self) {
        self.filter.open = false;
        self.filter.focused = false;
        self.last_action = Some(OutputAction::ToggleFilterBar(false));
    }

    pub fn set_filter_query(&mut self, query: impl Into<String>) {
        let q = query.into();
        self.filter.input.set_text(q.clone());
        self.filter.active_match_index = 0;
        self.filter.invalid_regex = compile_filter(&self.filter).error;
        self.last_action = Some(OutputAction::FilterChanged(q));
    }

    pub fn total_filter_matches(&self) -> usize {
        self.visible_lines()
            .iter()
            .map(|l| l.matches.len())
            .sum()
    }

    pub fn next_filter_match(&mut self) -> Option<(usize, usize, usize)> {
        let total = self.total_filter_matches();
        if total == 0 {
            self.filter.active_match_index = 0;
            return None;
        }
        self.filter.active_match_index = (self.filter.active_match_index + 1) % total;
        self.scroll_to_active_match();
        self.active_match_location()
    }

    pub fn prev_filter_match(&mut self) -> Option<(usize, usize, usize)> {
        let total = self.total_filter_matches();
        if total == 0 {
            self.filter.active_match_index = 0;
            return None;
        }
        self.filter.active_match_index = if self.filter.active_match_index == 0 {
            total - 1
        } else {
            self.filter.active_match_index - 1
        };
        self.scroll_to_active_match();
        self.active_match_location()
    }

    /// Returns `(visible_line_index, start_char, end_char)` for the currently focused filter match.
    pub fn active_match_location(&self) -> Option<(usize, usize, usize)> {
        let mut flat = Vec::new();
        for (vi, line) in self.visible_lines().iter().enumerate() {
            for &(s, e) in &line.matches {
                flat.push((vi, s, e));
            }
        }
        if flat.is_empty() {
            return None;
        }
        let idx = self.filter.active_match_index % flat.len();
        Some(flat[idx])
    }

    fn scroll_to_active_match(&mut self) {
        let Some((target_vi, target_col, _)) = self.active_match_location() else {
            return;
        };
        let font = self.last_font.read().clone();
        let row_h = (*self.last_line_height.read()).max(1.0);
        let content_h = *self.last_content_height.read();
        let log_w = *self.last_log_width.read();
        let vis = self.visible_lines();
        let rows = self.build_visual_rows(&vis, log_w, &font);
        if let Some(row_idx) = rows.iter().position(|r| {
            r.visible_idx == target_vi
                && (target_col >= r.char_start && (target_col < r.char_end || r.char_start == r.char_end))
        }) {
            let max_scroll = ((rows.len() as f32 * row_h) - content_h.max(0.0)).max(0.0);
            self.auto_scroll = false;
            self.scroll_top = (row_idx as f32 * row_h - content_h * 0.35).clamp(0.0, max_scroll);
        }
    }

    /// Selects all currently visible (ANSI-stripped, filtered) lines.
    pub fn select_all(&mut self) {
        let vis = self.visible_lines();
        if vis.is_empty() {
            self.selection = None;
            return;
        }
        let last_line = vis.len() - 1;
        let last_col = vis[last_line].parsed.plain.chars().count();
        self.selection = Some(OutputSelection {
            anchor: OutputTextPos { line: 0, col: 0 },
            active: OutputTextPos {
                line: last_line,
                col: last_col,
            },
        });
    }

    pub fn clear_selection(&mut self) {
        self.selection = None;
        self.dragging_selection = false;
    }

    /// Returns the currently selected text with all ANSI escape sequences stripped.
    pub fn selected_text(&self) -> Option<String> {
        let sel = self.selection?;
        if sel.is_empty() {
            return None;
        }
        let vis = self.visible_lines();
        if vis.is_empty() {
            return None;
        }
        let (start, end) = sel.ordered();
        let start_line = start.line.min(vis.len() - 1);
        let end_line = end.line.min(vis.len() - 1);
        let mut out = String::new();
        for (idx, line) in vis.iter().enumerate().take(end_line + 1).skip(start_line) {
            let chars: Vec<char> = line.parsed.plain.chars().collect();
            let c_start = if idx == start_line {
                start.col.min(chars.len())
            } else {
                0
            };
            let c_end = if idx == end_line {
                end.col.min(chars.len())
            } else {
                chars.len()
            };
            if c_start <= c_end {
                out.extend(&chars[c_start..c_end]);
            }
            if idx < end_line {
                out.push('\n');
            }
        }
        (!out.is_empty()).then_some(out)
    }

    /// Copies the selected text (ANSI-stripped), storing it in `last_copied_text` and emitting
    /// `OutputAction::CopyText` for OS clipboard synchronization.
    pub fn copy_selected_text(&mut self) -> Option<String> {
        let text = self.selected_text()?;
        self.last_copied_text = Some(text.clone());
        self.last_action = Some(OutputAction::CopyText(text.clone()));
        Some(text)
    }

    fn find_channel_index_mut(&mut self, id_or_name: &str) -> Option<usize> {
        self.channels
            .iter()
            .position(|c| c.id == id_or_name || c.name == id_or_name)
    }

    fn append_into_channel(ch: &mut OutputChannelData, text: &str, max_scrollback: usize) {
        if text.is_empty() {
            return;
        }
        let input = if ch.ends_with_cr {
            ch.ends_with_cr = false;
            text.strip_prefix('\n').unwrap_or(text)
        } else {
            text
        };
        if input.is_empty() {
            return;
        }
        ch.ends_with_cr = input.ends_with('\r');
        let normalized = input.replace("\r\n", "\n").replace('\r', "\n");
        let combined = format!("{}{}", ch.partial_line, normalized);
        let mut parts = combined.split('\n').peekable();
        ch.partial_line.clear();
        while let Some(part) = parts.next() {
            if parts.peek().is_some() {
                ch.lines.push(part.to_string());
            } else {
                ch.partial_line = part.to_string();
            }
        }
        if max_scrollback > 0 && ch.lines.len() > max_scrollback {
            let excess = ch.lines.len() - max_scrollback;
            ch.lines.drain(0..excess);
        }
    }

    pub fn append(&mut self, id_or_name: &str, text: &str) {
        let max_scrollback = self.max_scrollback;
        if let Some(idx) = self.find_channel_index_mut(id_or_name) {
            Self::append_into_channel(&mut self.channels[idx], text, max_scrollback);
        } else {
            let ch = self.ensure_channel(id_or_name, id_or_name);
            Self::append_into_channel(ch, text, max_scrollback);
        }
    }

    pub fn append_line(&mut self, id_or_name: &str, line: &str) {
        self.append(id_or_name, &format!("{}\n", line));
    }

    pub fn replace(&mut self, id_or_name: &str, text: &str) {
        let max_scrollback = self.max_scrollback;
        if let Some(idx) = self.find_channel_index_mut(id_or_name) {
            self.channels[idx].lines.clear();
            self.channels[idx].partial_line.clear();
            self.channels[idx].ends_with_cr = false;
            Self::append_into_channel(&mut self.channels[idx], text, max_scrollback);
        } else {
            let ch = self.ensure_channel(id_or_name, id_or_name);
            Self::append_into_channel(ch, text, max_scrollback);
        }
        if self.active_channel_id.as_deref() == Some(id_or_name) {
            self.scroll_top = 0.0;
            self.selection = None;
            self.hovered_link = None;
        }
    }

    pub fn sync_channel_content(&mut self, id: &str, name: &str, content: &str, visible: bool) {
        let max_scrollback = self.max_scrollback;
        let idx = if let Some(idx) = self.find_channel_index_mut(id) {
            if self.channels[idx].name != name {
                self.channels[idx].name = name.to_string();
            }
            idx
        } else {
            self.ensure_channel(id, name);
            self.channels.len() - 1
        };
        let ch = &mut self.channels[idx];
        ch.visible = visible;
        ch.lines.clear();
        ch.partial_line.clear();
        ch.ends_with_cr = false;
        Self::append_into_channel(ch, content, max_scrollback);
        if self.active_channel_id.as_deref() == Some(id) && self.auto_scroll {
            let row_h = *self.last_line_height.read();
            let content_h = *self.last_content_height.read();
            let log_w = *self.last_log_width.read();
            let font = self.last_font.read().clone();
            self.scroll_top = self.compute_max_scroll_wrapped(row_h, content_h, log_w, &font);
        }
    }

    pub fn clear_channel(&mut self, id_or_name: &str) -> bool {
        let Some(idx) = self.find_channel_index_mut(id_or_name) else {
            return false;
        };
        let id = self.channels[idx].id.clone();
        self.channels[idx].lines.clear();
        self.channels[idx].partial_line.clear();
        self.channels[idx].ends_with_cr = false;
        if self.active_channel_id.as_deref() == Some(id.as_str()) {
            self.scroll_top = 0.0;
            self.selection = None;
            self.hovered_link = None;
        }
        true
    }

    pub fn clear_active(&mut self) -> Option<String> {
        let id = self.active_channel_id.clone()?;
        if self.clear_channel(&id) {
            Some(id)
        } else {
            None
        }
    }

    pub fn remove_channel(&mut self, id_or_name: &str) -> bool {
        let Some(idx) = self.find_channel_index_mut(id_or_name) else {
            return false;
        };
        let removed_id = self.channels.remove(idx).id;
        if self.active_channel_id.as_deref() == Some(removed_id.as_str()) {
            self.active_channel_id = self.channels.first().map(|c| c.id.clone());
            self.scroll_top = 0.0;
            self.selection = None;
            self.hovered_link = None;
        }
        true
    }

    pub fn active_channel(&self) -> Option<&OutputChannelData> {
        let id = self.active_channel_id.as_deref()?;
        self.channels.iter().find(|c| c.id == id)
    }

    /// Raw stored lines in the active channel (retains full unfiltered history).
    pub fn display_lines(&self) -> Vec<&str> {
        let Some(ch) = self.active_channel() else {
            return Vec::new();
        };
        let mut lines: Vec<&str> = ch.lines.iter().map(|s| s.as_str()).collect();
        if !ch.partial_line.is_empty() {
            lines.push(ch.partial_line.as_str());
        }
        lines
    }

    /// ANSI-parsed, log-level-filtered, and filter-bar-filtered visible records with file links
    /// and match ranges. Raw channel buffers remain untouched.
    pub fn visible_lines(&self) -> Vec<OutputVisibleLine> {
        let raw_lines = self.display_lines();
        if raw_lines.is_empty() || self.log_level == OutputLogLevel::Off {
            return Vec::new();
        }
        let compiled = compile_filter(&self.filter);
        let mut out = Vec::with_capacity(raw_lines.len());
        let mut last_detected_level = OutputLogLevel::Info;

        for (idx, raw) in raw_lines.iter().enumerate() {
            let parsed = parse_ansi_line(raw);
            let is_continuation =
                parsed.plain.starts_with([' ', '\t']) && !parsed.plain.trim().is_empty();
            let level = if let Some(explicit) = detect_line_log_level(&parsed.plain) {
                last_detected_level = explicit;
                explicit
            } else if is_continuation {
                last_detected_level
            } else {
                last_detected_level = OutputLogLevel::Info;
                OutputLogLevel::Info
            };

            if !self.log_level.allows(level) {
                continue;
            }

            if compiled.excludes.iter().any(|m| m.is_match(&parsed.plain)) {
                continue;
            }
            if !compiled.includes.is_empty()
                && !compiled.includes.iter().all(|m| m.is_match(&parsed.plain))
            {
                continue;
            }

            let mut matches = Vec::new();
            for inc in &compiled.includes {
                matches.extend(inc.find_char_ranges(&parsed.plain));
            }
            matches.sort_by_key(|&(s, e)| (s, e));

            let links = detect_file_links(&parsed.plain);
            out.push(OutputVisibleLine {
                source_line_number: idx + 1,
                level,
                parsed,
                links,
                matches,
            });
        }
        out
    }

    /// The font the log lines are measured and drawn with: `font` (the panel's) in the log
    /// family, so text runs are placed with the same family they are drawn in.
    pub fn log_font(&self, font: &FontMetrics) -> FontMetrics {
        let mut log_font = font.clone();
        log_font.font_family = self
            .log_font_family
            .clone()
            .filter(|f| !f.trim().is_empty())
            .unwrap_or_else(|| default_monospace_font_family().to_string());
        log_font
    }

    fn compute_gutter_width(&self, total_raw_lines: usize, font: &FontMetrics) -> f32 {
        if !self.word_wrap {
            return 0.0;
        }
        let font = &self.log_font(font);
        let digits = total_raw_lines.max(1).to_string().len().max(2);
        let sample = "8".repeat(digits);
        (font.text_width_sized(&sample, font.font_size * 0.8) + 14.0).max(28.0)
    }

    fn wrap_cols(&self, text_area_w: f32, font: &FontMetrics) -> usize {
        let font = &self.log_font(font);
        let cell_w = font.text_width_sized("M", font.font_size * 0.9).max(5.0);
        ((text_area_w / cell_w).floor() as usize).max(8)
    }

    fn build_visual_rows(
        &self,
        visible: &[OutputVisibleLine],
        log_w: f32,
        font: &FontMetrics,
    ) -> Vec<VisualRow> {
        let gutter_w = self.compute_gutter_width(self.display_lines().len(), font);
        let text_area_w = (log_w - gutter_w - 20.0).max(40.0);
        let max_cols = if self.word_wrap {
            self.wrap_cols(text_area_w, font)
        } else {
            usize::MAX
        };

        let mut rows = Vec::with_capacity(visible.len());
        for (vi, line) in visible.iter().enumerate() {
            let len = line.parsed.plain.chars().count();
            if !self.word_wrap || len <= max_cols {
                rows.push(VisualRow {
                    visible_idx: vi,
                    source_line_number: Some(line.source_line_number),
                    char_start: 0,
                    char_end: len,
                });
            } else {
                let mut offset = 0usize;
                let mut first = true;
                while offset < len {
                    let end = (offset + max_cols).min(len);
                    rows.push(VisualRow {
                        visible_idx: vi,
                        source_line_number: if first {
                            Some(line.source_line_number)
                        } else {
                            None
                        },
                        char_start: offset,
                        char_end: end,
                    });
                    first = false;
                    offset = end;
                }
            }
        }
        rows
    }

    /// Number of visual rows currently laid out (greater than `visible_lines().len()` when
    /// long lines soft-wrap with `word_wrap == true`).
    pub fn visual_row_count(&self, bounds: Rect, font: &FontMetrics) -> usize {
        let layout = self.compute_layout(bounds, font);
        let vis = self.visible_lines();
        self.build_visual_rows(&vis, layout.log_rect.width(), font)
            .len()
    }

    fn compute_max_scroll_wrapped(
        &self,
        line_h: f32,
        content_h: f32,
        log_w: f32,
        font: &FontMetrics,
    ) -> f32 {
        let vis = self.visible_lines();
        let rows = self.build_visual_rows(&vis, log_w, font);
        let total_h = rows.len() as f32 * line_h.max(1.0);
        (total_h - content_h.max(0.0)).max(0.0)
    }

    fn compute_layout(&self, bounds: Rect, font: &FontMetrics) -> OutputPanelLayout {
        let toolbar_h = 26.0f32.min(bounds.height().max(0.0));
        let toolbar_rect =
            Rect::from_xywh(bounds.min_x(), bounds.min_y(), bounds.width(), toolbar_h);

        let pad_l = 8.0f32.min(bounds.width() * 0.05);
        let pad_r = 8.0f32.min(bounds.width() * 0.05);
        let gap = 4.0f32.min(bounds.width() * 0.02);
        let avail_w = (toolbar_rect.width() - pad_l - pad_r).max(0.0);
        let btn_h = (toolbar_h - 4.0).max(0.0);
        let btn_y = toolbar_rect.min_y() + 2.0;

        let active_label = self
            .active_channel()
            .map(|c| format!("{} ▾", c.name))
            .unwrap_or_else(|| "No Channels ▾".to_string());
        let desired_selector_w = (font.text_width(&active_label) + 18.0)
            .clamp(96.0, (bounds.width() * 0.35).max(96.0));
        let level_label = format!("{} ▾", self.log_level.label());
        let desired_level_w = (font.text_width_sized(&level_label, font.font_size * 0.8) + 14.0)
            .max(58.0);
        let desired_filter_w = 46.0;
        let desired_wrap_w = 44.0;
        let desired_copy_w = 42.0;
        let desired_clear_w = 46.0;
        let auto_label = if self.auto_scroll {
            "Auto-Scroll: ON"
        } else {
            "Auto-Scroll: OFF"
        };
        let desired_auto_w = (font.text_width(auto_label) + 12.0).max(92.0);

        let desired_list = [
            desired_selector_w,
            desired_level_w,
            desired_filter_w,
            desired_wrap_w,
            desired_copy_w,
            desired_clear_w,
            desired_auto_w,
        ];
        let desired_sum: f32 = desired_list.iter().sum();
        let total_gaps = gap * (desired_list.len() as f32 - 1.0);

        let widths_and_xs: [(f32, f32); 7] = if avail_w >= desired_sum + total_gaps + 8.0 {
            let sx = toolbar_rect.min_x() + pad_l;
            let lx = sx + desired_selector_w + gap;
            let ax = toolbar_rect.max_x() - pad_r - desired_auto_w;
            let cx = ax - gap - desired_clear_w;
            let cpx = cx - gap - desired_copy_w;
            let wx = cpx - gap - desired_wrap_w;
            let fx = wx - gap - desired_filter_w;
            [
                (desired_selector_w, sx),
                (desired_level_w, lx),
                (desired_filter_w, fx),
                (desired_wrap_w, wx),
                (desired_copy_w, cpx),
                (desired_clear_w, cx),
                (desired_auto_w, ax),
            ]
        } else {
            let usable = (avail_w - total_gaps).max(0.0);
            let scale = if desired_sum > 0.0 {
                (usable / desired_sum).min(1.0)
            } else {
                0.0
            };
            let mut res = [(0.0, toolbar_rect.min_x() + pad_l); 7];
            let mut cur_x = toolbar_rect.min_x() + pad_l;
            for (i, dw) in desired_list.iter().enumerate() {
                let w = (*dw * scale).max(0.0);
                res[i] = (w, cur_x);
                cur_x += w + gap;
            }
            res
        };

        let mk = |pair: (f32, f32)| Rect::from_xywh(pair.1, btn_y, pair.0, btn_h);
        let selector_rect = mk(widths_and_xs[0]);
        let level_rect = mk(widths_and_xs[1]);
        let filter_btn_rect = mk(widths_and_xs[2]);
        let wrap_rect = mk(widths_and_xs[3]);
        let copy_rect = mk(widths_and_xs[4]);
        let clear_rect = mk(widths_and_xs[5]);
        let auto_scroll_rect = mk(widths_and_xs[6]);

        let filter_bar_h = if self.filter.open {
            26.0f32.min((bounds.height() - toolbar_h).max(0.0))
        } else {
            0.0
        };
        let (
            filter_bar_rect,
            filter_input_rect,
            filter_case_rect,
            filter_regex_rect,
            filter_prev_rect,
            filter_next_rect,
            filter_close_rect,
        ) = if self.filter.open && filter_bar_h > 0.0 {
            let fb = Rect::from_xywh(
                bounds.min_x(),
                bounds.min_y() + toolbar_h,
                bounds.width(),
                filter_bar_h,
            );
            let fy = fb.min_y() + 3.0;
            let fh = (filter_bar_h - 6.0).max(0.0);
            let small_w = 24.0f32.min((fb.width() * 0.08).max(0.0));
            let close_x = (fb.max_x() - 6.0 - small_w).max(fb.min_x());
            let next_x = (close_x - 3.0 - small_w).max(fb.min_x());
            let prev_x = (next_x - 3.0 - small_w).max(fb.min_x());
            let count_reserve = 56.0f32.min((fb.width() * 0.16).max(0.0));
            let regex_x = (prev_x - count_reserve - 4.0 - small_w).max(fb.min_x());
            let case_x = (regex_x - 3.0 - small_w).max(fb.min_x());
            let in_x = fb.min_x() + 8.0;
            let in_w = (case_x - 6.0 - in_x).max(0.0);
            (
                Some(fb),
                Some(Rect::from_xywh(in_x, fy, in_w, fh)),
                Some(Rect::from_xywh(case_x, fy, small_w, fh)),
                Some(Rect::from_xywh(regex_x, fy, small_w, fh)),
                Some(Rect::from_xywh(prev_x, fy, small_w, fh)),
                Some(Rect::from_xywh(next_x, fy, small_w, fh)),
                Some(Rect::from_xywh(close_x, fy, small_w, fh)),
            )
        } else {
            (None, None, None, None, None, None, None)
        };

        let log_y = bounds.min_y() + toolbar_h + filter_bar_h;
        let log_rect = Rect::from_xywh(
            bounds.min_x(),
            log_y,
            bounds.width(),
            (bounds.height() - toolbar_h - filter_bar_h).max(0.0),
        );
        let gutter_width = self.compute_gutter_width(self.display_lines().len(), font);

        let opt_h = 22.0f32;
        let dropdown_w = selector_rect.width().max(160.0).min(bounds.width().max(0.0));
        let dropdown_h = (self.channels.len() as f32 * opt_h).min(log_rect.height().max(0.0));
        let dropdown_rect = Rect::from_xywh(
            selector_rect.min_x(),
            toolbar_rect.max_y(),
            dropdown_w,
            dropdown_h,
        );
        let mut option_rects = Vec::new();
        if self.dropdown_open && !self.channels.is_empty() {
            for (idx, ch) in self.channels.iter().enumerate() {
                let oy = dropdown_rect.min_y() + idx as f32 * opt_h;
                if oy + opt_h > bounds.max_y() {
                    break;
                }
                option_rects.push((
                    ch.id.clone(),
                    Rect::from_xywh(dropdown_rect.min_x(), oy, dropdown_w, opt_h),
                ));
            }
        }

        let lvl_w = level_rect.width().max(96.0).min(bounds.width().max(0.0));
        let lvl_h =
            (OutputLogLevel::ALL.len() as f32 * opt_h).min((bounds.max_y() - toolbar_rect.max_y()).max(0.0));
        let level_dropdown_rect = Rect::from_xywh(
            level_rect.min_x().min((bounds.max_x() - lvl_w).max(bounds.min_x())),
            toolbar_rect.max_y(),
            lvl_w,
            lvl_h,
        );
        let mut level_option_rects = Vec::new();
        if self.log_level_dropdown_open {
            for (idx, lvl) in OutputLogLevel::ALL.iter().enumerate() {
                let oy = level_dropdown_rect.min_y() + idx as f32 * opt_h;
                if oy + opt_h > bounds.max_y() {
                    break;
                }
                level_option_rects.push((
                    *lvl,
                    Rect::from_xywh(level_dropdown_rect.min_x(), oy, lvl_w, opt_h),
                ));
            }
        }

        OutputPanelLayout {
            toolbar_rect,
            selector_rect,
            level_rect,
            filter_btn_rect,
            wrap_rect,
            copy_rect,
            clear_rect,
            auto_scroll_rect,
            filter_bar_rect,
            filter_input_rect,
            filter_case_rect,
            filter_regex_rect,
            filter_prev_rect,
            filter_next_rect,
            filter_close_rect,
            log_rect,
            gutter_width,
            dropdown_rect,
            option_rects,
            level_dropdown_rect,
            level_option_rects,
        }
    }

    fn build_click_targets(&self, layout: &OutputPanelLayout) -> Vec<(Rect, OutputClickTarget)> {
        let mut targets = vec![
            (layout.selector_rect, OutputClickTarget::ChannelDropdownToggle),
            (layout.level_rect, OutputClickTarget::LogLevelDropdownToggle),
            (layout.filter_btn_rect, OutputClickTarget::FilterToggle),
            (layout.wrap_rect, OutputClickTarget::WordWrapToggle),
            (layout.copy_rect, OutputClickTarget::CopyButton),
            (layout.clear_rect, OutputClickTarget::ClearButton),
            (layout.auto_scroll_rect, OutputClickTarget::AutoScrollToggle),
        ];
        if let Some(r) = layout.filter_input_rect {
            targets.push((r, OutputClickTarget::FilterInput));
        }
        if let Some(r) = layout.filter_case_rect {
            targets.push((r, OutputClickTarget::FilterCaseToggle));
        }
        if let Some(r) = layout.filter_regex_rect {
            targets.push((r, OutputClickTarget::FilterRegexToggle));
        }
        if let Some(r) = layout.filter_prev_rect {
            targets.push((r, OutputClickTarget::FilterPrevMatch));
        }
        if let Some(r) = layout.filter_next_rect {
            targets.push((r, OutputClickTarget::FilterNextMatch));
        }
        if let Some(r) = layout.filter_close_rect {
            targets.push((r, OutputClickTarget::FilterClose));
        }
        for (rect, _, link) in self.rendered_link_targets.read().iter() {
            targets.push((
                *rect,
                OutputClickTarget::FileLink {
                    path: link.path.clone(),
                    line: link.line,
                    column: link.column,
                    raw: link.raw.clone(),
                },
            ));
        }
        // Push dropdown overlays last so reverse scan hits overlay options first.
        for (lvl, rect) in &layout.level_option_rects {
            targets.push((*rect, OutputClickTarget::LogLevelOption(*lvl)));
        }
        for (id, rect) in &layout.option_rects {
            targets.push((*rect, OutputClickTarget::ChannelOption(id.clone())));
        }
        targets
    }

    fn hit_test_text_pos(
        &self,
        pos: Point,
        layout: &OutputPanelLayout,
        font: &FontMetrics,
    ) -> Option<OutputTextPos> {
        let vis = self.visible_lines();
        if vis.is_empty() {
            return None;
        }
        let row_h = font.line_height.max(1.0);
        let rows = self.build_visual_rows(&vis, layout.log_rect.width(), font);
        if rows.is_empty() {
            return None;
        }
        let max_scroll = ((rows.len() as f32 * row_h) - layout.log_rect.height().max(0.0)).max(0.0);
        let eff_scroll = if self.auto_scroll {
            max_scroll
        } else if self.scroll_top.is_finite() {
            self.scroll_top.clamp(0.0, max_scroll)
        } else {
            0.0
        };
        let rel_y = (pos.y - (layout.log_rect.min_y() + 4.0) + eff_scroll).max(0.0);
        let row_idx = ((rel_y / row_h).floor() as usize).min(rows.len() - 1);
        let vr = &rows[row_idx];
        let text_x = layout.log_rect.min_x() + 10.0 + layout.gutter_width;
        let rel_x = (pos.x - text_x).max(0.0);
        let slice_chars: Vec<char> = vis[vr.visible_idx]
            .parsed
            .plain
            .chars()
            .skip(vr.char_start)
            .take(vr.char_end.saturating_sub(vr.char_start))
            .collect();
        let font_size = font.font_size * 0.9;
        let font = &self.log_font(font);
        let mut col_off = slice_chars.len();
        let mut acc = String::new();
        for (i, ch) in slice_chars.iter().enumerate() {
            let prev_w = font.text_width_sized(&acc, font_size);
            acc.push(*ch);
            let next_w = font.text_width_sized(&acc, font_size);
            if rel_x < (prev_w + next_w) * 0.5 {
                col_off = i;
                break;
            }
        }
        Some(OutputTextPos {
            line: vr.visible_idx,
            col: vr.char_start + col_off,
        })
    }

    fn hit_test_link(
        &self,
        pos: Point,
        layout: &OutputPanelLayout,
        font: &FontMetrics,
    ) -> Option<(usize, OutputFileLink)> {
        if !layout.log_rect.contains(pos) {
            return None;
        }
        let tp = self.hit_test_text_pos(pos, layout, font)?;
        let vis = self.visible_lines();
        let line = vis.get(tp.line)?;
        line.links
            .iter()
            .find(|l| tp.col >= l.start_char && tp.col < l.end_char)
            .cloned()
            .map(|l| (tp.line, l))
    }

    pub fn accessibility_node(&self, bounds: Rect, font: &FontMetrics) -> AccessibleNode {
        if !bounds.is_finite_positive() || !font.is_finite() {
            return AccessibleNode::new(
                "workbench.panel.output",
                AccessibleRole::Panel,
                "Output",
                Rect::zero(),
            );
        }
        let layout = self.compute_layout(bounds, font);
        let mut root = AccessibleNode::new(
            "workbench.panel.output",
            AccessibleRole::Panel,
            "Output",
            bounds,
        );

        let active_name = self
            .active_channel()
            .map(|c| c.name.clone())
            .unwrap_or_else(|| "No Channels".to_string());
        root.add_child(
            AccessibleNode::new(
                "output.channelSelector",
                AccessibleRole::Button,
                active_name,
                layout.selector_rect,
            )
            .with_expanded(self.dropdown_open)
            .with_action("press"),
        );
        root.add_child(
            AccessibleNode::new(
                "output.logLevel",
                AccessibleRole::Button,
                format!("Log Level: {}", self.log_level.label()),
                layout.level_rect,
            )
            .with_expanded(self.log_level_dropdown_open)
            .with_action("press"),
        );
        root.add_child(
            AccessibleNode::new(
                "output.wordWrap",
                AccessibleRole::Button,
                "Toggle Word Wrap",
                layout.wrap_rect,
            )
            .with_value(if self.word_wrap { "on" } else { "off" })
            .with_action("press"),
        );
        root.add_child(
            AccessibleNode::new(
                "output.filterToggle",
                AccessibleRole::Button,
                "Filter Output",
                layout.filter_btn_rect,
            )
            .with_expanded(self.filter.open)
            .with_action("press"),
        );

        if self.dropdown_open {
            let mut list = AccessibleNode::new(
                "output.channelList",
                AccessibleRole::List,
                "Output Channels",
                layout.dropdown_rect,
            );
            for (id, rect) in &layout.option_rects {
                if let Some(ch) = self.channels.iter().find(|c| &c.id == id) {
                    list.add_child(
                        AccessibleNode::new(
                            format!("output.channel.{}", ch.id),
                            AccessibleRole::ListItem,
                            ch.name.clone(),
                            *rect,
                        )
                        .with_selected(self.active_channel_id.as_deref() == Some(ch.id.as_str())),
                    );
                }
            }
            root.add_child(list);
        }

        root.add_child(
            AccessibleNode::new(
                "output.autoScroll",
                AccessibleRole::Button,
                "Toggle Auto-Scroll",
                layout.auto_scroll_rect,
            )
            .with_value(if self.auto_scroll { "on" } else { "off" })
            .with_action("press"),
        );
        root.add_child(
            AccessibleNode::new(
                "output.clear",
                AccessibleRole::Button,
                "Clear Output",
                layout.clear_rect,
            )
            .with_action("press"),
        );

        let mut lines_node = AccessibleNode::new(
            "output.lines",
            AccessibleRole::List,
            "Output Lines",
            layout.log_rect,
        );
        let row_h = font.line_height.max(1.0);
        let vis = self.visible_lines();
        let rows = self.build_visual_rows(&vis, layout.log_rect.width(), font);
        let max_scroll = ((rows.len() as f32 * row_h) - layout.log_rect.height().max(0.0)).max(0.0);
        let safe_scroll = if self.scroll_top.is_finite() {
            self.scroll_top.max(0.0)
        } else {
            0.0
        };
        let effective_scroll = if self.auto_scroll {
            max_scroll
        } else {
            safe_scroll.clamp(0.0, max_scroll)
        };
        let first_idx = ((effective_scroll / row_h).floor().max(0.0) as usize).min(rows.len());
        let visible_count = (layout.log_rect.height() / row_h).ceil().max(0.0) as usize + 1;
        let end_idx = (first_idx + visible_count).min(rows.len());
        for (idx, vr) in rows[first_idx..end_idx].iter().enumerate() {
            let row_idx = first_idx + idx;
            let y = layout.log_rect.min_y() + row_idx as f32 * row_h - effective_scroll;
            let line_text: String = vis[vr.visible_idx]
                .parsed
                .plain
                .chars()
                .skip(vr.char_start)
                .take(vr.char_end.saturating_sub(vr.char_start))
                .collect();
            lines_node.add_child(AccessibleNode::new(
                format!("output.line.{}", row_idx),
                AccessibleRole::ListItem,
                line_text,
                Rect::from_xywh(
                    layout.log_rect.min_x() + 10.0,
                    y,
                    (layout.log_rect.width() - 20.0).max(0.0),
                    row_h,
                ),
            ));
        }
        root.add_child(lines_node);

        root
    }
}

fn word_bounds_chars(chars: &[char], col: usize) -> (usize, usize) {
    if chars.is_empty() {
        return (0, 0);
    }
    let idx = col.min(chars.len().saturating_sub(1));
    let is_word = |c: char| c.is_alphanumeric() || c == '_' || c == '-' || c == '.';
    let target = is_word(chars[idx]);
    let mut s = idx;
    while s > 0 && is_word(chars[s - 1]) == target {
        s -= 1;
    }
    let mut e = idx + 1;
    while e < chars.len() && is_word(chars[e]) == target {
        e += 1;
    }
    (s, e)
}

/// Advance of `chunk` (part of `span`) in `font`, with the span's bold/italic style.
fn span_chunk_width(span: &OutputRenderSpan, chunk: &str, font: &FontMetrics, size: f32) -> f32 {
    font.measure_styled_text(chunk, &font.font_family, size, span.bold, span.italic)
}

/// Width of a visual row's text from its start (`row_start`) up to char column `col`, summing
/// each span's styled advance exactly as the row is drawn.
fn row_prefix_width(
    spans: &[OutputRenderSpan],
    row_start: usize,
    row_end: usize,
    col: usize,
    font: &FontMetrics,
    size: f32,
) -> f32 {
    let mut x = 0.0;
    for sp in spans {
        if sp.char_start >= col {
            break;
        }
        let s = sp.char_start.max(row_start);
        let e = sp.char_end.min(row_end).min(col);
        if s >= e {
            continue;
        }
        let chunk = slice_chars(&sp.text, s - sp.char_start, e - sp.char_start);
        x += span_chunk_width(sp, &chunk, font, size);
    }
    x
}

fn slice_chars(s: &str, start: usize, end: usize) -> String {
    if start >= end {
        return String::new();
    }
    s.chars().skip(start).take(end - start).collect()
}

fn draw_toolbar_btn(
    scene: &mut Scene,
    rect: Rect,
    label: &str,
    active: bool,
    theme: &WorkbenchThemeStyles,
    font_size: f32,
) {
    if rect.width() <= 1.0 || rect.height() <= 1.0 {
        return;
    }
    scene.push_finite_quad(
        Quad::new(rect)
            .with_background(if active {
                theme.list_active_selection_bg
            } else {
                theme.tab_inactive_bg
            })
            .with_border(theme.panel_border, 1.0)
            .with_corner_radius(3.0),
    );
    scene.push_finite_text(GlyphRun::new(
        label.to_string(),
        Point::new(rect.min_x() + 5.0, rect.min_y() + 3.0),
        rect,
        theme.tab_active_fg,
        font_size,
    ));
}

impl View for OutputPanelView {
    fn render(
        &self,
        bounds: Rect,
        theme: &WorkbenchThemeStyles,
        font: &FontMetrics,
        scene: &mut Scene,
    ) {
        if !bounds.is_finite_positive() || !font.is_finite() {
            return;
        }
        *self.last_font.write() = font.clone();

        let layout = self.compute_layout(bounds, font);
        let row_h = font.line_height.max(1.0);
        *self.last_line_height.write() = row_h;
        *self.last_content_height.write() = layout.log_rect.height();
        *self.last_log_width.write() = layout.log_rect.width();

        scene.push_finite_quad(Quad::new(bounds).with_background(theme.panel_bg));

        // Toolbar
        scene.push_finite_quad(
            Quad::new(layout.toolbar_rect)
                .with_background(theme.sidebar_bg)
                .with_border_edges(theme.panel_border, Edges::new(0.0, 0.0, 1.0, 0.0)),
        );

        let selector_label = self
            .active_channel()
            .map(|c| format!("{} ▾", c.name))
            .unwrap_or_else(|| "No Channels ▾".to_string());
        draw_toolbar_btn(
            scene,
            layout.selector_rect,
            &selector_label,
            self.dropdown_open,
            theme,
            font.font_size * 0.85,
        );
        draw_toolbar_btn(
            scene,
            layout.level_rect,
            &format!("{} ▾", self.log_level.label()),
            self.log_level_dropdown_open || self.log_level != OutputLogLevel::Trace,
            theme,
            font.font_size * 0.8,
        );
        draw_toolbar_btn(
            scene,
            layout.filter_btn_rect,
            "Find",
            self.filter.open,
            theme,
            font.font_size * 0.8,
        );
        draw_toolbar_btn(
            scene,
            layout.wrap_rect,
            "Wrap",
            self.word_wrap,
            theme,
            font.font_size * 0.8,
        );
        draw_toolbar_btn(
            scene,
            layout.copy_rect,
            "Copy",
            self.selection.is_some_and(|s| !s.is_empty()),
            theme,
            font.font_size * 0.8,
        );
        draw_toolbar_btn(
            scene,
            layout.clear_rect,
            "Clear",
            false,
            theme,
            font.font_size * 0.8,
        );
        let auto_label = if self.auto_scroll {
            "Auto-Scroll: ON"
        } else {
            "Auto-Scroll: OFF"
        };
        draw_toolbar_btn(
            scene,
            layout.auto_scroll_rect,
            auto_label,
            self.auto_scroll,
            theme,
            font.font_size * 0.8,
        );

        let vis = self.visible_lines();
        let total_matches: usize = vis.iter().map(|l| l.matches.len()).sum();

        // Filter bar (`Ctrl+F`)
        if let Some(fb) = layout.filter_bar_rect {
            scene.push_finite_quad(
                Quad::new(fb)
                    .with_background(theme.sidebar_bg)
                    .with_border_edges(theme.panel_border, Edges::new(0.0, 0.0, 1.0, 0.0)),
            );
            if let Some(in_rect) = layout.filter_input_rect {
                let border_col = if self.filter.invalid_regex.is_some() {
                    theme.editor_error_foreground
                } else if self.filter.focused {
                    theme.activity_bar_active_border
                } else {
                    theme.panel_border
                };
                scene.push_finite_quad(
                    Quad::new(in_rect)
                        .with_background(theme.editor_background)
                        .with_border(border_col, 1.0)
                        .with_corner_radius(2.0),
                );
                let inner = Rect::from_xywh(
                    in_rect.min_x() + 4.0,
                    in_rect.min_y() + 1.0,
                    (in_rect.width() - 8.0).max(0.0),
                    (in_rect.height() - 2.0).max(0.0),
                );
                self.filter.input.state.render(
                    &self.filter.input.text,
                    inner,
                    font,
                    &TextInputRenderStyle {
                        placeholder: "Filter (use !pattern to exclude)",
                        font_size: font.font_size * 0.82,
                        text_color: theme.editor_foreground,
                        placeholder_color: theme.tab_inactive_fg,
                        selection_bg: theme.list_active_selection_bg,
                        selection_fg: theme.tab_active_fg,
                        caret_color: theme.editor_foreground,
                        focused: self.filter.focused,
                        caret_visible: self.filter.focused,
                    },
                    scene,
                );
            }
            if let Some(r) = layout.filter_case_rect {
                draw_toolbar_btn(
                    scene,
                    r,
                    "Aa",
                    self.filter.case_sensitive,
                    theme,
                    font.font_size * 0.78,
                );
            }
            if let Some(r) = layout.filter_regex_rect {
                draw_toolbar_btn(
                    scene,
                    r,
                    ".*",
                    self.filter.regex_mode,
                    theme,
                    font.font_size * 0.78,
                );
            }
            if let (Some(rx), Some(px)) = (layout.filter_regex_rect, layout.filter_prev_rect) {
                let count_x = rx.max_x() + 4.0;
                let count_w = (px.min_x() - count_x - 2.0).max(0.0);
                if count_w > 12.0 {
                    let count_text = if self.filter.invalid_regex.is_some() {
                        "regex err".to_string()
                    } else if self.filter.input.text.trim().is_empty() {
                        String::new()
                    } else if total_matches == 0 {
                        "0/0".to_string()
                    } else {
                        format!(
                            "{}/{}",
                            (self.filter.active_match_index % total_matches) + 1,
                            total_matches
                        )
                    };
                    if !count_text.is_empty() {
                        scene.push_finite_text(GlyphRun::new(
                            count_text,
                            Point::new(count_x, fb.min_y() + 5.0),
                            Rect::from_xywh(count_x, fb.min_y() + 2.0, count_w, fb.height() - 4.0),
                            if self.filter.invalid_regex.is_some() {
                                theme.editor_error_foreground
                            } else {
                                theme.tab_inactive_fg
                            },
                            font.font_size * 0.78,
                        ));
                    }
                }
            }
            if let Some(r) = layout.filter_prev_rect {
                draw_toolbar_btn(scene, r, "↑", false, theme, font.font_size * 0.8);
            }
            if let Some(r) = layout.filter_next_rect {
                draw_toolbar_btn(scene, r, "↓", false, theme, font.font_size * 0.8);
            }
            if let Some(r) = layout.filter_close_rect {
                draw_toolbar_btn(scene, r, "×", false, theme, font.font_size * 0.8);
            }
        }

        // Log area
        let mut link_targets_out = Vec::new();
        scene.push_clip(layout.log_rect);
        let rows = self.build_visual_rows(&vis, layout.log_rect.width(), font);
        let text_font_size = font.font_size * 0.9;
        let log_font = self.log_font(font);

        if self.channels.is_empty() {
            scene.push_finite_text(GlyphRun::new(
                "No output channels.".to_string(),
                Point::new(layout.log_rect.min_x() + 12.0, layout.log_rect.min_y() + 10.0),
                Rect::from_xywh(
                    layout.log_rect.min_x() + 12.0,
                    layout.log_rect.min_y() + 10.0,
                    (layout.log_rect.width() - 24.0).max(0.0),
                    row_h,
                ),
                theme.sidebar_header_fg,
                text_font_size,
            ));
        } else if self.display_lines().is_empty() {
            scene.push_finite_text(GlyphRun::new(
                "Output channel is empty.".to_string(),
                Point::new(layout.log_rect.min_x() + 12.0, layout.log_rect.min_y() + 10.0),
                Rect::from_xywh(
                    layout.log_rect.min_x() + 12.0,
                    layout.log_rect.min_y() + 10.0,
                    (layout.log_rect.width() - 24.0).max(0.0),
                    row_h,
                ),
                theme.sidebar_header_fg,
                text_font_size,
            ));
        } else if rows.is_empty() {
            scene.push_finite_text(GlyphRun::new(
                "No matching output lines.".to_string(),
                Point::new(layout.log_rect.min_x() + 12.0, layout.log_rect.min_y() + 10.0),
                Rect::from_xywh(
                    layout.log_rect.min_x() + 12.0,
                    layout.log_rect.min_y() + 10.0,
                    (layout.log_rect.width() - 24.0).max(0.0),
                    row_h,
                ),
                theme.sidebar_header_fg,
                text_font_size,
            ));
        } else {
            let max_scroll =
                ((rows.len() as f32 * row_h) - layout.log_rect.height().max(0.0)).max(0.0);
            let safe_scroll = if self.scroll_top.is_finite() {
                self.scroll_top.max(0.0)
            } else {
                0.0
            };
            let effective_scroll = if self.auto_scroll {
                max_scroll
            } else {
                safe_scroll.clamp(0.0, max_scroll)
            };

            let first_idx = ((effective_scroll / row_h).floor().max(0.0) as usize).min(rows.len());
            let visible_count = (layout.log_rect.height() / row_h).ceil().max(0.0) as usize + 2;
            let end_idx = (first_idx + visible_count).min(rows.len());
            let active_match = self.active_match_location();
            let text_origin_x = layout.log_rect.min_x() + 10.0 + layout.gutter_width;
            let text_clip_w = (layout.log_rect.max_x() - text_origin_x - 8.0).max(0.0);

            for (offset, vr) in rows[first_idx..end_idx].iter().enumerate() {
                let row_idx = first_idx + offset;
                let y = layout.log_rect.min_y() + 4.0 + row_idx as f32 * row_h - effective_scroll;
                if y + row_h < layout.log_rect.min_y() || y > layout.log_rect.max_y() {
                    continue;
                }

                // Soft-wrap gutter line number (shown on first wrapped segment only)
                if layout.gutter_width > 0.0 {
                    if let Some(src_ln) = vr.source_line_number {
                        scene.push_finite_text(GlyphRun::new(
                            src_ln.to_string(),
                            Point::new(layout.log_rect.min_x() + 6.0, y),
                            Rect::from_xywh(
                                layout.log_rect.min_x() + 4.0,
                                y,
                                (layout.gutter_width - 4.0).max(0.0),
                                row_h,
                            ),
                            theme.tab_inactive_fg,
                            font.font_size * 0.8,
                        )
                        .with_font_metrics(&log_font)
                        // Keep the run's default vertical placement.
                        .with_line_height(0.0));
                    }
                }

                let vline = &vis[vr.visible_idx];
                let hovered = self
                    .hovered_link
                    .as_ref()
                    .filter(|(vi, _)| *vi == vr.visible_idx)
                    .map(|(_, l)| l);
                let spans = build_highlighted_spans(&vline.parsed, &vline.links, hovered, theme);
                // X offset of a column in this row, measured in the font and style each span
                // is drawn in, so highlights line up with the text (hand-test notes N11).
                let x_at = |col: usize| {
                    text_origin_x
                        + row_prefix_width(
                            &spans,
                            vr.char_start,
                            vr.char_end,
                            col,
                            &log_font,
                            text_font_size,
                        )
                };

                // Selection highlight quad
                if let Some(sel) = self.selection {
                    if !sel.is_empty() {
                        let (s, e) = sel.ordered();
                        if vr.visible_idx >= s.line && vr.visible_idx <= e.line {
                            let sel_s = if vr.visible_idx == s.line { s.col } else { 0 };
                            let sel_e = if vr.visible_idx == e.line {
                                e.col
                            } else {
                                vr.char_end
                            };
                            let ov_s = sel_s.max(vr.char_start);
                            let ov_e = sel_e.min(vr.char_end);
                            if ov_s < ov_e {
                                let sx = x_at(ov_s);
                                let sw = (x_at(ov_e) - sx).max(4.0);
                                scene.push_finite_quad(
                                    Quad::new(Rect::from_xywh(sx, y, sw, row_h))
                                        .with_background(
                                            theme.list_active_selection_bg.with_alpha(0.65),
                                        ),
                                );
                            }
                        }
                    }
                }

                // Filter match highlight quads
                for &(ms, me) in &vline.matches {
                    let ov_s = ms.max(vr.char_start);
                    let ov_e = me.min(vr.char_end);
                    if ov_s < ov_e {
                        let mx = x_at(ov_s);
                        let mw = (x_at(ov_e) - mx).max(3.0);
                        let is_active = active_match == Some((vr.visible_idx, ms, me));
                        let bg = if is_active {
                            Rgba::new(0.92, 0.56, 0.14, 0.55)
                        } else {
                            Rgba::new(0.92, 0.78, 0.22, 0.28)
                        };
                        scene.push_finite_quad(
                            Quad::new(Rect::from_xywh(mx, y, mw, row_h)).with_background(bg),
                        );
                    }
                }

                // Clickable file link bounds for this visual row
                for link in &vline.links {
                    let ov_s = link.start_char.max(vr.char_start);
                    let ov_e = link.end_char.min(vr.char_end);
                    if ov_s < ov_e {
                        let lx = x_at(ov_s);
                        let lw = (x_at(ov_e) - lx).max(4.0);
                        link_targets_out.push((
                            Rect::from_xywh(lx, y, lw, row_h).clamp_to_bounds(layout.log_rect),
                            vr.visible_idx,
                            link.clone(),
                        ));
                    }
                }

                let mut cur_x = text_origin_x;
                for sp in &spans {
                    let ov_s = sp.char_start.max(vr.char_start);
                    let ov_e = sp.char_end.min(vr.char_end);
                    if ov_s >= ov_e {
                        continue;
                    }
                    let chunk = slice_chars(
                        &sp.text,
                        ov_s - sp.char_start,
                        ov_e - sp.char_start,
                    );
                    let cw = span_chunk_width(sp, &chunk, &log_font, text_font_size);
                    if let Some(bg) = sp.bg {
                        scene.push_finite_quad(
                            Quad::new(Rect::from_xywh(cur_x, y, cw.max(1.0), row_h))
                                .with_background(bg),
                        );
                    }
                    let clip_w = (text_origin_x + text_clip_w - cur_x).max(0.0);
                    if clip_w > 0.0 {
                        scene.push_finite_text(
                            GlyphRun::new(
                                chunk,
                                Point::new(cur_x, y),
                                Rect::from_xywh(cur_x, y, clip_w, row_h),
                                sp.fg,
                                text_font_size,
                            )
                            .with_font_metrics(&log_font)
                            .with_line_height(0.0)
                            .with_style(sp.bold, sp.italic, sp.underline)
                            .with_strikethrough(sp.strikethrough),
                        );
                    }
                    cur_x += cw;
                }
            }
        }

        let log_content_h = rows.len() as f32 * row_h;
        let log_scroll = if self.auto_scroll {
            (log_content_h - layout.log_rect.height().max(0.0)).max(0.0)
        } else {
            self.scroll_top
        };
        theme.push_scrollbar(scene, layout.log_rect, log_content_h, log_scroll);
        scene.pop_clip();

        // Channel dropdown overlay
        if self.dropdown_open && !layout.option_rects.is_empty() {
            scene.push_finite_quad(
                Quad::new(layout.dropdown_rect)
                    .with_background(theme.command_palette_bg)
                    .with_border(theme.command_palette_border, 1.0),
            );
            for (id, rect) in &layout.option_rects {
                let is_active = self.active_channel_id.as_deref() == Some(id.as_str());
                if is_active {
                    scene.push_finite_quad(
                        Quad::new(*rect).with_background(theme.list_active_selection_bg),
                    );
                }
                if let Some(ch) = self.channels.iter().find(|c| &c.id == id) {
                    scene.push_finite_text(GlyphRun::new(
                        ch.name.clone(),
                        Point::new(rect.min_x() + 8.0, rect.min_y() + 3.0),
                        *rect,
                        theme.editor_foreground,
                        font.font_size * 0.85,
                    ));
                }
            }
        }

        // Log-level dropdown overlay
        if self.log_level_dropdown_open && !layout.level_option_rects.is_empty() {
            scene.push_finite_quad(
                Quad::new(layout.level_dropdown_rect)
                    .with_background(theme.command_palette_bg)
                    .with_border(theme.command_palette_border, 1.0),
            );
            for (lvl, rect) in &layout.level_option_rects {
                if *lvl == self.log_level {
                    scene.push_finite_quad(
                        Quad::new(*rect).with_background(theme.list_active_selection_bg),
                    );
                }
                scene.push_finite_text(GlyphRun::new(
                    lvl.label().to_string(),
                    Point::new(rect.min_x() + 8.0, rect.min_y() + 3.0),
                    *rect,
                    theme.editor_foreground,
                    font.font_size * 0.85,
                ));
            }
        }

        *self.rendered_link_targets.write() = link_targets_out;
        *self.click_targets.write() = self.build_click_targets(&layout);
    }

    fn handle_event(&mut self, event: &InputEvent, bounds: Rect) -> EventResult {
        if !bounds.is_finite_positive() {
            return EventResult::Ignored;
        }

        match event {
            InputEvent::MouseDown(mouse) => {
                if !mouse.position.x.is_finite()
                    || !mouse.position.y.is_finite()
                    || !bounds.contains(mouse.position)
                {
                    return EventResult::Ignored;
                }

                let font = self.last_font.read().clone();
                let layout = self.compute_layout(bounds, &font);
                *self.last_content_height.write() = layout.log_rect.height();
                *self.last_log_width.write() = layout.log_rect.width();
                let targets = self.build_click_targets(&layout);
                *self.click_targets.write() = targets.clone();

                for (rect, target) in targets.into_iter().rev() {
                    if rect.contains(mouse.position) {
                        match target {
                            OutputClickTarget::ChannelDropdownToggle => {
                                self.dropdown_open = !self.dropdown_open;
                                self.log_level_dropdown_open = false;
                                self.last_action = Some(OutputAction::ToggleChannelDropdown(
                                    self.dropdown_open,
                                ));
                            }
                            OutputClickTarget::ChannelOption(id) => {
                                if self.select_channel(&id) {
                                    self.last_action = Some(OutputAction::SelectChannel(id));
                                }
                            }
                            OutputClickTarget::LogLevelDropdownToggle => {
                                self.log_level_dropdown_open = !self.log_level_dropdown_open;
                                self.dropdown_open = false;
                            }
                            OutputClickTarget::LogLevelOption(lvl) => {
                                self.set_log_level(lvl);
                            }
                            OutputClickTarget::FilterToggle => {
                                if self.filter.open {
                                    self.close_filter_bar();
                                } else {
                                    self.open_filter_bar();
                                }
                            }
                            OutputClickTarget::FilterInput => {
                                self.filter.focused = true;
                                self.dropdown_open = false;
                                self.log_level_dropdown_open = false;
                                if let Some(in_r) = layout.filter_input_rect {
                                    let inner = Rect::from_xywh(
                                        in_r.min_x() + 4.0,
                                        in_r.min_y() + 1.0,
                                        (in_r.width() - 8.0).max(0.0),
                                        (in_r.height() - 2.0).max(0.0),
                                    );
                                    self.filter.input.state.handle_mouse_down(
                                        &self.filter.input.text,
                                        mouse,
                                        inner,
                                        &font,
                                        font.font_size * 0.82,
                                    );
                                }
                            }
                            OutputClickTarget::FilterCaseToggle => {
                                self.filter.case_sensitive = !self.filter.case_sensitive;
                                self.filter.active_match_index = 0;
                                self.filter.invalid_regex = compile_filter(&self.filter).error;
                            }
                            OutputClickTarget::FilterRegexToggle => {
                                self.filter.regex_mode = !self.filter.regex_mode;
                                self.filter.active_match_index = 0;
                                self.filter.invalid_regex = compile_filter(&self.filter).error;
                            }
                            OutputClickTarget::FilterPrevMatch => {
                                self.prev_filter_match();
                            }
                            OutputClickTarget::FilterNextMatch => {
                                self.next_filter_match();
                            }
                            OutputClickTarget::FilterClose => {
                                self.close_filter_bar();
                            }
                            OutputClickTarget::WordWrapToggle => {
                                self.toggle_word_wrap();
                            }
                            OutputClickTarget::CopyButton => {
                                let _ = self.copy_selected_text();
                            }
                            OutputClickTarget::ClearButton => {
                                if let Some(id) = self.clear_active() {
                                    self.last_action = Some(OutputAction::ClearChannel(id));
                                }
                            }
                            OutputClickTarget::AutoScrollToggle => {
                                self.auto_scroll = !self.auto_scroll;
                                if self.auto_scroll {
                                    let row_h = *self.last_line_height.read();
                                    let content_h = *self.last_content_height.read();
                                    let log_w = *self.last_log_width.read();
                                    self.scroll_top = self.compute_max_scroll_wrapped(
                                        row_h, content_h, log_w, &font,
                                    );
                                }
                                self.last_action =
                                    Some(OutputAction::ToggleAutoScroll(self.auto_scroll));
                            }
                            OutputClickTarget::FileLink {
                                path,
                                line,
                                column,
                                raw,
                            } => {
                                self.filter.focused = false;
                                self.dropdown_open = false;
                                self.log_level_dropdown_open = false;
                                self.last_action = Some(OutputAction::OpenFileLink {
                                    path,
                                    line,
                                    column,
                                    raw,
                                });
                            }
                        }
                        let updated_layout = self.compute_layout(bounds, &font);
                        *self.click_targets.write() = self.build_click_targets(&updated_layout);
                        return EventResult::Consumed;
                    }
                }

                if self.dropdown_open || self.log_level_dropdown_open {
                    self.dropdown_open = false;
                    self.log_level_dropdown_open = false;
                    let updated_layout = self.compute_layout(bounds, &font);
                    *self.click_targets.write() = self.build_click_targets(&updated_layout);
                    return EventResult::Consumed;
                }

                self.filter.focused = false;

                // Direct link hit test even without prior render
                if mouse.button == MouseButton::Left
                    && mouse.click_count == 1
                    && !mouse.modifiers.shift
                {
                    if let Some((_, link)) = self.hit_test_link(mouse.position, &layout, &font) {
                        self.last_action = Some(OutputAction::OpenFileLink {
                            path: link.path,
                            line: link.line,
                            column: link.column,
                            raw: link.raw,
                        });
                        return EventResult::Consumed;
                    }
                }

                // Start / extend text selection in log area
                if mouse.button == MouseButton::Left && layout.log_rect.contains(mouse.position) {
                    if let Some(tp) = self.hit_test_text_pos(mouse.position, &layout, &font) {
                        let vis = self.visible_lines();
                        if mouse.is_triple_click() {
                            let len = vis[tp.line].parsed.plain.chars().count();
                            self.selection = Some(OutputSelection {
                                anchor: OutputTextPos {
                                    line: tp.line,
                                    col: 0,
                                },
                                active: OutputTextPos {
                                    line: tp.line,
                                    col: len,
                                },
                            });
                            self.dragging_selection = false;
                        } else if mouse.is_double_click() {
                            let chars: Vec<char> = vis[tp.line].parsed.plain.chars().collect();
                            let (ws, we) = word_bounds_chars(&chars, tp.col);
                            self.selection = Some(OutputSelection {
                                anchor: OutputTextPos {
                                    line: tp.line,
                                    col: ws,
                                },
                                active: OutputTextPos {
                                    line: tp.line,
                                    col: we,
                                },
                            });
                            self.dragging_selection = false;
                        } else if mouse.modifiers.shift {
                            let anchor = self
                                .selection
                                .map(|s| s.anchor)
                                .unwrap_or(tp);
                            self.selection = Some(OutputSelection { anchor, active: tp });
                            self.dragging_selection = false;
                        } else {
                            self.selection = Some(OutputSelection {
                                anchor: tp,
                                active: tp,
                            });
                            self.dragging_selection = true;
                        }
                    }
                }
                EventResult::Consumed
            }
            InputEvent::MouseMove(mv) => {
                if !mv.position.x.is_finite() || !mv.position.y.is_finite() {
                    return EventResult::Ignored;
                }
                let font = self.last_font.read().clone();
                let layout = self.compute_layout(bounds, &font);
                if self.dragging_selection {
                    if let Some(tp) = self.hit_test_text_pos(mv.position, &layout, &font) {
                        if let Some(sel) = &mut self.selection {
                            sel.active = tp;
                        }
                    }
                    return EventResult::Consumed;
                }
                if bounds.contains(mv.position) {
                    let prev = self.hovered_link.clone();
                    self.hovered_link = self.hit_test_link(mv.position, &layout, &font);
                    if self.hovered_link != prev {
                        return EventResult::Consumed;
                    }
                } else if self.hovered_link.is_some() {
                    self.hovered_link = None;
                }
                EventResult::Ignored
            }
            InputEvent::MouseUp(_) => {
                if self.dragging_selection {
                    self.dragging_selection = false;
                    return EventResult::Consumed;
                }
                self.filter.input.state.stop_dragging();
                EventResult::Ignored
            }
            InputEvent::ScrollWheel(scroll) => {
                if !scroll.position.x.is_finite()
                    || !scroll.position.y.is_finite()
                    || !bounds.contains(scroll.position)
                    || !scroll.delta_y.is_finite()
                {
                    return EventResult::Ignored;
                }

                let font = self.last_font.read().clone();
                let layout = self.compute_layout(bounds, &font);
                let row_h = font.line_height.max(1.0);
                let content_h = layout.log_rect.height();
                let log_w = layout.log_rect.width();
                *self.last_line_height.write() = row_h;
                *self.last_content_height.write() = content_h;
                *self.last_log_width.write() = log_w;
                let max_scroll = self.compute_max_scroll_wrapped(row_h, content_h, log_w, &font);
                let safe_scroll = if self.scroll_top.is_finite() {
                    self.scroll_top.clamp(0.0, max_scroll)
                } else {
                    0.0
                };
                let base_scroll = if self.auto_scroll {
                    max_scroll
                } else {
                    safe_scroll
                };
                let next = (base_scroll - scroll.delta_y).clamp(0.0, max_scroll);
                self.scroll_top = next;

                if scroll.delta_y > 0.0 {
                    self.auto_scroll = false;
                } else if scroll.delta_y < 0.0 && (max_scroll == 0.0 || next >= max_scroll - 0.5) {
                    self.auto_scroll = true;
                }
                EventResult::Consumed
            }
            InputEvent::KeyDown(key) => {
                let primary = key.modifiers.ctrl || key.modifiers.meta;

                // `Ctrl+F` opens & focuses the filter bar
                if primary && matches!(key.key, KeyCode::Char('f' | 'F')) {
                    self.open_filter_bar();
                    return EventResult::Consumed;
                }

                // Route keys to filter input when focused
                if self.filter.open && self.filter.focused {
                    match key.key {
                        KeyCode::Escape => {
                            self.close_filter_bar();
                            return EventResult::Consumed;
                        }
                        KeyCode::Enter | KeyCode::F3 => {
                            if key.modifiers.shift {
                                self.prev_filter_match();
                            } else {
                                self.next_filter_match();
                            }
                            return EventResult::Consumed;
                        }
                        _ => {
                            let outcome = self.filter.input.state.handle_key_down(
                                &mut self.filter.input.text,
                                key,
                                None,
                            );
                            if outcome.changed {
                                self.filter.active_match_index = 0;
                                self.filter.invalid_regex = compile_filter(&self.filter).error;
                                self.last_action = Some(OutputAction::FilterChanged(
                                    self.filter.input.text.clone(),
                                ));
                            }
                            if outcome.consumed {
                                return EventResult::Consumed;
                            }
                        }
                    }
                }

                if primary && matches!(key.key, KeyCode::Char('a' | 'A')) {
                    self.select_all();
                    return EventResult::Consumed;
                }
                if primary
                    && matches!(key.key, KeyCode::Char('c' | 'C'))
                    && self.copy_selected_text().is_some()
                {
                    return EventResult::Consumed;
                }
                if key.key == KeyCode::Escape && self.filter.open {
                    self.close_filter_bar();
                    return EventResult::Consumed;
                }
                if key.key == KeyCode::F3 && self.filter.open {
                    if key.modifiers.shift {
                        self.prev_filter_match();
                    } else {
                        self.next_filter_match();
                    }
                    return EventResult::Consumed;
                }
                if key.modifiers.alt && matches!(key.key, KeyCode::Char('z' | 'Z')) {
                    self.toggle_word_wrap();
                    return EventResult::Consumed;
                }

                let font = self.last_font.read().clone();
                let layout = self.compute_layout(bounds, &font);
                let row_h = font.line_height.max(1.0);
                let content_h = layout.log_rect.height();
                let log_w = layout.log_rect.width();
                *self.last_line_height.write() = row_h;
                *self.last_content_height.write() = content_h;
                *self.last_log_width.write() = log_w;
                let max_scroll = self.compute_max_scroll_wrapped(row_h, content_h, log_w, &font);
                let current = if self.auto_scroll {
                    max_scroll
                } else if self.scroll_top.is_finite() {
                    self.scroll_top.clamp(0.0, max_scroll)
                } else {
                    0.0
                };

                match key.key {
                    KeyCode::PageUp => {
                        self.auto_scroll = false;
                        self.scroll_top = (current - content_h.max(row_h)).clamp(0.0, max_scroll);
                        EventResult::Consumed
                    }
                    KeyCode::PageDown => {
                        let next = (current + content_h.max(row_h)).clamp(0.0, max_scroll);
                        self.scroll_top = next;
                        if max_scroll == 0.0 || next >= max_scroll - 0.5 {
                            self.auto_scroll = true;
                        }
                        EventResult::Consumed
                    }
                    KeyCode::ArrowUp => {
                        self.auto_scroll = false;
                        self.scroll_top = (current - row_h).clamp(0.0, max_scroll);
                        EventResult::Consumed
                    }
                    KeyCode::ArrowDown => {
                        let next = (current + row_h).clamp(0.0, max_scroll);
                        self.scroll_top = next;
                        if max_scroll == 0.0 || next >= max_scroll - 0.5 {
                            self.auto_scroll = true;
                        }
                        EventResult::Consumed
                    }
                    KeyCode::Home => {
                        self.auto_scroll = false;
                        self.scroll_top = 0.0;
                        EventResult::Consumed
                    }
                    KeyCode::End => {
                        self.auto_scroll = true;
                        self.scroll_top = max_scroll;
                        EventResult::Consumed
                    }
                    _ => EventResult::Ignored,
                }
            }
            _ => EventResult::Ignored,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustcode_platform::keybindings::Modifiers;
    use rustcode_platform::render::{
        KeyEvent, MouseEvent, MouseMoveEvent, SceneNode, ScrollEvent, Size,
    };

    #[test]
    fn test_output_panel_append_replace_clear_and_channels() {
        let mut panel = OutputPanelView::new();
        panel.ensure_channel("out_1", "Build");
        panel.ensure_channel("out_2", "Extension Host");

        panel.append("out_1", "hello ");
        panel.append_line("out_1", "world");
        assert_eq!(panel.display_lines(), vec!["hello world"]);

        panel.replace("out_1", "fresh\nlines\n");
        assert_eq!(panel.display_lines(), vec!["fresh", "lines"]);

        assert!(panel.select_channel("out_2"));
        assert!(panel.display_lines().is_empty());
        panel.append_line("out_2", "ext ready");
        assert_eq!(panel.display_lines(), vec!["ext ready"]);

        assert_eq!(panel.clear_active(), Some("out_2".to_string()));
        assert!(panel.display_lines().is_empty());

        assert!(panel.remove_channel("out_2"));
        assert_eq!(panel.active_channel_id.as_deref(), Some("out_1"));
    }

    #[test]
    fn test_output_panel_dropdown_mouse_scroll_and_accessibility() {
        let mut panel = OutputPanelView::new();
        panel.ensure_channel("out_1", "Build");
        panel.ensure_channel("out_2", "Tests");
        for i in 0..40 {
            panel.append_line("out_1", &format!("log_line_{:02}", i));
        }

        let bounds = Rect::from_xywh(0.0, 0.0, 600.0, 160.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();

        let mut scene = Scene::new();
        panel.render(bounds, &theme, &font, &mut scene);
        assert!(scene.contains_text("Build"));
        assert!(scene.contains_text("log_line_39"));
        assert!(!scene.contains_text("log_line_00"));

        // Scroll up disables auto_scroll and shows earlier lines
        assert_eq!(
            panel.handle_event(
                &InputEvent::ScrollWheel(ScrollEvent::new(Point::new(100.0, 100.0), 0.0, 2000.0)),
                bounds,
            ),
            EventResult::Consumed
        );
        assert!(!panel.auto_scroll);
        let mut scrolled_scene = Scene::new();
        panel.render(bounds, &theme, &font, &mut scrolled_scene);
        assert!(scrolled_scene.contains_text("log_line_00"));

        // Open channel dropdown and select "Tests"
        let selector_rect = panel
            .click_targets
            .read()
            .iter()
            .find(|(_, t)| *t == OutputClickTarget::ChannelDropdownToggle)
            .unwrap()
            .0;
        let sel_center = Point::new(
            selector_rect.min_x() + selector_rect.width() / 2.0,
            selector_rect.min_y() + selector_rect.height() / 2.0,
        );
        panel.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(sel_center, MouseButton::Left)),
            bounds,
        );
        assert!(panel.dropdown_open);

        let mut dd_scene = Scene::new();
        panel.render(bounds, &theme, &font, &mut dd_scene);
        let opt_rect = panel
            .click_targets
            .read()
            .iter()
            .find(|(_, t)| *t == OutputClickTarget::ChannelOption("out_2".to_string()))
            .unwrap()
            .0;
        let opt_center = Point::new(
            opt_rect.min_x() + opt_rect.width() / 2.0,
            opt_rect.min_y() + opt_rect.height() / 2.0,
        );
        panel.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(opt_center, MouseButton::Left)),
            bounds,
        );
        assert_eq!(panel.active_channel_id.as_deref(), Some("out_2"));
        assert!(!panel.dropdown_open);

        let a11y = panel.accessibility_node(bounds, &font);
        assert_eq!(a11y.id, "workbench.panel.output");
        assert!(a11y.find_by_id("output.channelSelector").is_some());
        assert!(a11y.find_by_id("output.clear").is_some());
        assert!(a11y.find_by_id("output.autoScroll").is_some());
        assert!(a11y.find_by_id("output.lines").is_some());

        // Non-finite bounds & balanced clip check
        let mut bad_scene = Scene::new();
        panel.render(
            Rect::new(Point::new(f32::NAN, 0.0), Size::new(500.0, 200.0)),
            &theme,
            &font,
            &mut bad_scene,
        );
        assert!(bad_scene.nodes().is_empty());

        let mut clip_depth = 0isize;
        for node in dd_scene.nodes() {
            match node {
                SceneNode::PushClip(_) => clip_depth += 1,
                SceneNode::PopClip => clip_depth -= 1,
                _ => {}
            }
            assert!(clip_depth >= 0);
        }
        assert_eq!(clip_depth, 0);
    }

    #[test]
    fn test_output_panel_consecutive_mousedown_without_render_split_crlf_and_narrow_toolbar() {
        let mut panel = OutputPanelView::new();
        panel.ensure_channel("ch1", "Channel 1");
        panel.ensure_channel("ch2", "Channel 2");

        panel.append("ch1", "first\r");
        panel.append("ch1", "\nsecond\r\n");
        assert_eq!(panel.display_lines(), vec!["first", "second"]);

        let bounds = Rect::from_xywh(0.0, 0.0, 600.0, 200.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();

        let mut scene = Scene::new();
        panel.render(bounds, &theme, &font, &mut scene);
        assert!(!panel.dropdown_open);

        let layout_closed = panel.compute_layout(bounds, &font);
        let sel_center = Point::new(
            layout_closed.selector_rect.min_x() + layout_closed.selector_rect.width() / 2.0,
            layout_closed.selector_rect.min_y() + layout_closed.selector_rect.height() / 2.0,
        );
        panel.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(sel_center, MouseButton::Left)),
            bounds,
        );
        assert!(panel.dropdown_open);

        let layout_open = panel.compute_layout(bounds, &font);
        let ch2_rect = layout_open
            .option_rects
            .iter()
            .find(|(id, _)| id == "ch2")
            .unwrap()
            .1;
        let ch2_center = Point::new(
            ch2_rect.min_x() + ch2_rect.width() / 2.0,
            ch2_rect.min_y() + ch2_rect.height() / 2.0,
        );
        panel.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(ch2_center, MouseButton::Left)),
            bounds,
        );
        assert_eq!(panel.active_channel_id.as_deref(), Some("ch2"));
        assert!(!panel.dropdown_open);

        panel.dropdown_open = true;
        let mut open_scene = Scene::new();
        panel.render(bounds, &theme, &font, &mut open_scene);
        let outside_point = Point::new(500.0, 150.0);
        panel.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(outside_point, MouseButton::Left)),
            bounds,
        );
        assert!(!panel.dropdown_open);

        assert!(panel.select_channel("ch1"));
        panel.last_action = None;
        panel.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(ch2_center, MouseButton::Left)),
            bounds,
        );
        assert_eq!(panel.active_channel_id.as_deref(), Some("ch1"));
        assert!(panel.last_action.is_none());

        for narrow_w in [240.0, 180.0, 100.0] {
            let narrow_bounds = Rect::from_xywh(10.0, 20.0, narrow_w, 160.0);
            let layout = panel.compute_layout(narrow_bounds, &font);
            assert!(layout.selector_rect.max_x() <= layout.clear_rect.min_x());
            assert!(layout.clear_rect.max_x() <= layout.auto_scroll_rect.min_x());
            assert!(layout.auto_scroll_rect.max_x() <= narrow_bounds.max_x() + 0.01);
        }

        let bad_a11y = panel.accessibility_node(
            Rect::new(Point::new(f32::MAX, 0.0), Size::new(100.0, 200.0)),
            &font,
        );
        assert_eq!(bad_a11y.bounds, Rect::zero());
        assert!(bad_a11y.children.is_empty());
    }

    #[test]
    fn test_output_panel_ansi_filter_log_level_wrap_selection_and_links() {
        let mut panel = OutputPanelView::new();
        panel.ensure_channel("ch", "Build");
        panel.append_line(
            "ch",
            "2026-12-05T16:08:01Z \x1b[32m[INFO]\x1b[0m starting build worker=4",
        );
        panel.append_line("ch", "[DEBUG] cache hit key=abc");
        panel.append_line("ch", "[WARN] deprecated API in src/legacy.ts(8,2)");
        panel.append_line(
            "ch",
            "\x1b[1;38;2;240;80;80m[ERROR]\x1b[0m failed at src/main.rs:42:10",
        );
        panel.append_line("ch", "  caused by missing symbol");

        let bounds = Rect::from_xywh(0.0, 0.0, 680.0, 220.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();

        // ANSI escapes stripped from rendered text
        let mut scene = Scene::new();
        panel.render(bounds, &theme, &font, &mut scene);
        assert!(!scene.contains_text("\x1b["));
        assert!(scene.contains_text("failed at"));
        assert!(scene.contains_text("src/main.rs:42:10"));

        // Log-level filtering retains full raw buffer
        panel.set_log_level(OutputLogLevel::Warning);
        let warn_vis = panel.visible_lines();
        assert_eq!(warn_vis.len(), 3); // WARN, ERROR, and ERROR continuation line
        assert_eq!(panel.display_lines().len(), 5);

        panel.set_log_level(OutputLogLevel::Off);
        assert!(panel.visible_lines().is_empty());
        assert_eq!(panel.display_lines().len(), 5);

        panel.set_log_level(OutputLogLevel::Trace);

        // Ctrl+F opens filter bar; exclude `!pattern` + regex + navigation
        let ctrl_f = KeyEvent::new(
            KeyCode::Char('f'),
            Modifiers {
                ctrl: true,
                ..Modifiers::none()
            },
        );
        panel.handle_event(&InputEvent::KeyDown(ctrl_f), bounds);
        assert!(panel.filter.open && panel.filter.focused);

        panel.set_filter_query("src !legacy");
        let filtered = panel.visible_lines();
        assert_eq!(filtered.len(), 1);
        assert!(filtered[0].parsed.plain.contains("src/main.rs:42:10"));
        assert_eq!(panel.total_filter_matches(), 1);

        panel.filter.regex_mode = true;
        panel.set_filter_query(r"src/\w+\.(rs|ts)");
        assert_eq!(panel.total_filter_matches(), 2);
        let m1 = panel.next_filter_match().unwrap();
        let m2 = panel.prev_filter_match().unwrap();
        assert_ne!(m1.0, m2.0);
        panel.filter.regex_mode = false;
        panel.set_filter_query("");
        panel.close_filter_bar();

        // Word wrap splits long lines into multiple visual rows while preserving line number
        panel.append_line("ch", &"x".repeat(220));
        let unwrapped_rows = panel.visual_row_count(bounds, &font);
        panel.toggle_word_wrap();
        let wrapped_rows = panel.visual_row_count(bounds, &font);
        assert!(wrapped_rows > unwrapped_rows);
        panel.set_word_wrap(false);

        // Select All + Copy strips ANSI escapes
        panel.select_all();
        let copied = panel.copy_selected_text().unwrap();
        assert!(!copied.contains('\x1b'));
        assert!(copied.contains("[ERROR] failed at src/main.rs:42:10"));
        assert!(matches!(panel.last_action, Some(OutputAction::CopyText(_))));

        // Hover & click file link emits OpenFileLink with path/line/col
        panel.scroll_top = 0.0;
        panel.auto_scroll = false;
        let mut link_scene = Scene::new();
        panel.render(bounds, &theme, &font, &mut link_scene);
        let (link_rect, _) = panel
            .click_targets
            .read()
            .iter()
            .find(|(_, t)| {
                matches!(
                    t,
                    OutputClickTarget::FileLink { path, line: Some(42), column: Some(10), .. }
                        if path == "src/main.rs"
                )
            })
            .cloned()
            .expect("expected rendered file link target for src/main.rs:42:10");
        let link_center = Point::new(
            link_rect.min_x() + link_rect.width() * 0.5,
            link_rect.min_y() + link_rect.height() * 0.5,
        );
        panel.handle_event(
            &InputEvent::MouseMove(MouseMoveEvent {
                position: link_center,
            }),
            bounds,
        );
        assert!(panel.hovered_link.is_some());
        panel.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(link_center, MouseButton::Left)),
            bounds,
        );
        assert_eq!(
            panel.last_action,
            Some(OutputAction::OpenFileLink {
                path: "src/main.rs".to_string(),
                line: Some(42),
                column: Some(10),
                raw: "src/main.rs:42:10".to_string(),
            })
        );
    }

    /// Measures like a real font: the log family is wider than the UI family, bold is wider.
    #[derive(Debug)]
    struct StyledTestMeasurer;

    impl rustcode_platform::render::TextMeasurer for StyledTestMeasurer {
        fn measure_text(
            &self,
            text: &str,
            _font: &FontMetrics,
            spec: &rustcode_platform::render::TextMeasureSpec<'_>,
        ) -> f32 {
            let per_char = if spec.font_family == "TestMono" { 8.0 } else { 5.0 };
            let bold = if spec.bold { 2.0 } else { 0.0 };
            text.chars().count() as f32 * (per_char + bold)
        }

        fn measure_line_prefix_width(
            &self,
            line: &str,
            byte_end: usize,
            _font: &FontMetrics,
            _tab_size: usize,
        ) -> f32 {
            line[..byte_end].chars().count() as f32 * 8.0
        }

        fn hit_test_line_utf16(
            &self,
            _line: &str,
            rel_x: f32,
            _font: &FontMetrics,
            _tab_size: usize,
            _round: bool,
        ) -> usize {
            (rel_x / 8.0) as usize
        }
    }

    #[test]
    fn log_runs_are_placed_with_the_font_and_style_they_are_drawn_in() {
        let mut panel = OutputPanelView::new();
        panel.log_font_family = Some("TestMono".to_string());
        panel.ensure_channel("ch", "Tasks");
        panel.append_line("ch", "[error] build failed at src/main.rs:42:10 again");
        let font = FontMetrics::new("TestUI", 13.0).with_measurer(
            rustcode_platform::render::SharedTextMeasurer::new(StyledTestMeasurer),
        );
        let log_font = panel.log_font(&font);
        let bounds = Rect::from_xywh(0.0, 0.0, 900.0, 200.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let mut scene = Scene::new();
        panel.render(bounds, &theme, &font, &mut scene);

        let start = scene
            .glyph_runs()
            .into_iter()
            .position(|g| g.text.starts_with("[error]"))
            .expect("the [error] badge is drawn");
        let runs: Vec<&GlyphRun> = scene.glyph_runs()[start..]
            .iter()
            .copied()
            .take_while(|g| g.origin.y == scene.glyph_runs()[start].origin.y)
            .collect();
        assert!(runs.len() >= 3, "badge, message and link are separate runs");
        assert!(runs[0].bold, "the badge is bold, so it is wider than plain text");
        for pair in runs.windows(2) {
            let (a, b) = (pair[0], pair[1]);
            assert_eq!(a.font_family, "TestMono", "runs are drawn in the log font");
            let advance = log_font.measure_styled_text(
                &a.text,
                &a.font_family,
                a.font_size,
                a.bold,
                a.italic,
            );
            assert!(
                (b.origin.x - (a.origin.x + advance)).abs() < 0.01,
                "{:?} starts at {} but {:?} ends at {}",
                b.text,
                b.origin.x,
                a.text,
                a.origin.x + advance
            );
        }

        // The clickable link lines up with the drawn link text.
        let link_run = runs
            .iter()
            .find(|g| g.text == "src/main.rs:42:10")
            .expect("link run");
        let link_rect = panel
            .click_targets
            .read()
            .iter()
            .find_map(|(r, t)| matches!(t, OutputClickTarget::FileLink { .. }).then_some(*r))
            .expect("link target");
        assert!((link_rect.min_x() - link_run.origin.x).abs() < 0.01);
    }
}
