//! Scrollable interactive Debug Console view rendered in the bottom panel.
//!
//! Supports `TextInputState` REPL input, `Up`/`Down` command history, DAP `completions`
//! autocomplete dropdown, expandable structured output objects via `variablesReference`,
//! ANSI SGR & category (`stderr`/`console`/`stdout`) coloring, filter input, and vertical scroll.

use super::{DebugExtendedAction, DebugOutputEntry, DebugViewAction};
use crate::text_input::{TextInputRenderStyle, TextInputState};
use parking_lot::RwLock;
use rustcode_platform::os_ux::ClipboardBackend;
use rustcode_platform::render::{
    Edges, EventResult, FontMetrics, GlyphRun, InputEvent, KeyCode, MouseButton, Point, Quad, Rect,
    Rgba, Scene, Shadow, View, WorkbenchThemeStyles,
};
use rustcode_protocols::dap::{DapClient, DapCompletionItem, DapError, Variable};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// Rich console output entry supporting expandable structured DAP objects (`variablesReference`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DebugConsoleEntry {
    pub category: String,
    pub text: String,
    pub variables_reference: u32,
    pub expanded: bool,
    pub source_label: Option<String>,
}

/// Flattened visible row inside the console output area (either a top-level entry or an
/// expanded child variable of a structured output object).
#[derive(Debug, Clone)]
enum ConsoleDisplayRow {
    Entry {
        entry_idx: usize,
    },
    Variable {
        depth: usize,
        var: Variable,
        expanded: bool,
    },
}

#[derive(Debug, Default)]
struct ConsoleLayoutCache {
    filter_rect: Option<Rect>,
    clear_rect: Option<Rect>,
    input_rect: Option<Rect>,
    input_text_rect: Option<Rect>,
    filter_text_rect: Option<Rect>,
    output_rect: Option<Rect>,
    expand_targets: Vec<(Rect, ConsoleExpandTarget)>,
    completion_targets: Vec<(Rect, usize)>,
    last_font: Option<FontMetrics>,
    total_rows: usize,
}

#[derive(Debug, Clone, Copy)]
enum ConsoleExpandTarget {
    Entry(usize),
    VariableRef(u32),
}

/// Parses basic ANSI SGR escape sequences (`\x1b[...m`) into colored text segments cleanly
/// without panicking on incomplete or malformed escape codes or multi-byte UTF-8.
pub fn parse_ansi_segments(input: &str, default_color: Rgba) -> Vec<(String, Rgba)> {
    let mut segments = Vec::new();
    let mut current_color = default_color;
    let mut buf = String::new();
    let mut chars = input.chars().peekable();

    while let Some(ch) = chars.next() {
        if ch == '\x1b' && chars.peek() == Some(&'[') {
            chars.next(); // consume '['
            let mut params = String::new();
            let mut terminated = false;
            for c in chars.by_ref() {
                if c == 'm' {
                    terminated = true;
                    break;
                }
                if c.is_ascii_digit() || c == ';' {
                    params.push(c);
                } else {
                    break;
                }
            }
            if terminated {
                if !buf.is_empty() {
                    segments.push((std::mem::take(&mut buf), current_color));
                }
                if params.is_empty() {
                    current_color = default_color;
                } else {
                    for code in params.split(';') {
                        if let Ok(n) = code.parse::<u32>() {
                            current_color = match n {
                                0 | 39 => default_color,
                                30 | 90 => Rgba::new(0.55, 0.55, 0.55, 1.0),
                                31 | 91 => Rgba::new(0.95, 0.35, 0.35, 1.0),
                                32 | 92 => Rgba::new(0.35, 0.85, 0.45, 1.0),
                                33 | 93 => Rgba::new(0.95, 0.80, 0.30, 1.0),
                                34 | 94 => Rgba::new(0.40, 0.65, 0.98, 1.0),
                                35 | 95 => Rgba::new(0.85, 0.48, 0.92, 1.0),
                                36 | 96 => Rgba::new(0.32, 0.84, 0.88, 1.0),
                                37 | 97 => Rgba::new(0.92, 0.92, 0.92, 1.0),
                                _ => current_color,
                            };
                        }
                    }
                }
            }
        } else {
            buf.push(ch);
        }
    }

    if !buf.is_empty() || segments.is_empty() {
        segments.push((buf, current_color));
    }
    segments
}

/// Debug Console view rendered in the bottom panel.
pub struct DebugConsoleView {
    pub output_lines: Vec<DebugOutputEntry>,
    pub entries: Vec<DebugConsoleEntry>,
    pub input_text: String,
    pub input_state: TextInputState,
    pub input_focused: bool,
    pub filter_text: String,
    pub filter_input_state: TextInputState,
    pub filter_focused: bool,
    pub scroll_top: f32,
    pub history: Vec<String>,
    pub history_index: Option<usize>,
    pub completions: Vec<DapCompletionItem>,
    pub completion_selected: usize,
    pub completion_scroll_offset: usize,
    pub completions_open: bool,
    pub variable_children: HashMap<u32, Vec<Variable>>,
    pub expanded_var_refs: HashSet<u32>,
    pub clipboard: Option<Arc<dyn ClipboardBackend>>,
    pub last_action: Option<DebugViewAction>,
    pub pending_extended_actions: Vec<DebugExtendedAction>,
    layout: RwLock<ConsoleLayoutCache>,
}

impl Default for DebugConsoleView {
    fn default() -> Self {
        Self::new()
    }
}

impl DebugConsoleView {
    pub const TOOLBAR_HEIGHT: f32 = 24.0;
    pub const INPUT_HEIGHT: f32 = 28.0;

    pub fn new() -> Self {
        Self {
            output_lines: Vec::new(),
            entries: Vec::new(),
            input_text: String::new(),
            input_state: TextInputState::new(),
            input_focused: false,
            filter_text: String::new(),
            filter_input_state: TextInputState::new(),
            filter_focused: false,
            scroll_top: 0.0,
            history: Vec::new(),
            history_index: None,
            completions: Vec::new(),
            completion_selected: 0,
            completion_scroll_offset: 0,
            completions_open: false,
            variable_children: HashMap::new(),
            expanded_var_refs: HashSet::new(),
            clipboard: None,
            last_action: None,
            pending_extended_actions: Vec::new(),
            layout: RwLock::new(ConsoleLayoutCache::default()),
        }
    }

    pub fn set_clipboard_backend(&mut self, clipboard: Arc<dyn ClipboardBackend>) {
        self.clipboard = Some(clipboard);
    }

    pub fn take_extended_actions(&mut self) -> Vec<DebugExtendedAction> {
        std::mem::take(&mut self.pending_extended_actions)
    }

    pub fn append_output(&mut self, category: &str, text: &str) {
        self.append_structured_output(category, text, 0, None);
    }

    /// Append a console entry that may reference an expandable DAP object (`variables_reference > 0`).
    pub fn append_structured_output(
        &mut self,
        category: &str,
        text: &str,
        variables_reference: u32,
        source_label: Option<String>,
    ) {
        self.output_lines.push(DebugOutputEntry {
            category: category.to_string(),
            text: text.to_string(),
        });
        self.entries.push(DebugConsoleEntry {
            category: category.to_string(),
            text: text.to_string(),
            variables_reference,
            expanded: false,
            source_label,
        });
    }

    pub fn clear(&mut self) {
        self.output_lines.clear();
        self.entries.clear();
        self.variable_children.clear();
        self.expanded_var_refs.clear();
        self.scroll_top = 0.0;
    }

    pub fn set_filter(&mut self, filter: &str) {
        self.filter_text = filter.to_string();
        self.filter_input_state.reset_to_end(&self.filter_text);
        self.scroll_top = 0.0;
    }

    pub fn apply_variable_children(&mut self, variables_reference: u32, children: Vec<Variable>) {
        self.variable_children.insert(variables_reference, children);
    }

    /// Toggle expansion of a structured console entry; enqueues `ExpandVariables` if children are missing.
    pub fn toggle_entry_expand(&mut self, entry_idx: usize) -> Option<u32> {
        let entry = self.entries.get_mut(entry_idx)?;
        if entry.variables_reference == 0 {
            return None;
        }
        entry.expanded = !entry.expanded;
        let vref = entry.variables_reference;
        if entry.expanded && !self.variable_children.contains_key(&vref) {
            self.pending_extended_actions
                .push(DebugExtendedAction::ExpandVariables {
                    variables_reference: vref,
                });
            Some(vref)
        } else {
            None
        }
    }

    pub fn toggle_child_var_expand(&mut self, variables_reference: u32) -> Option<u32> {
        if variables_reference == 0 {
            return None;
        }
        if self.expanded_var_refs.contains(&variables_reference) {
            self.expanded_var_refs.remove(&variables_reference);
            None
        } else {
            self.expanded_var_refs.insert(variables_reference);
            if !self.variable_children.contains_key(&variables_reference) {
                self.pending_extended_actions
                    .push(DebugExtendedAction::ExpandVariables {
                        variables_reference,
                    });
                Some(variables_reference)
            } else {
                None
            }
        }
    }

    pub fn set_completions(&mut self, items: Vec<DapCompletionItem>) {
        self.completions = items;
        self.completion_selected = 0;
        self.completion_scroll_offset = 0;
        self.completions_open = !self.completions.is_empty();
    }

    pub fn close_completions(&mut self) {
        self.completions_open = false;
        self.completions.clear();
        self.completion_selected = 0;
        self.completion_scroll_offset = 0;
    }

    fn ensure_completion_selected_visible(&mut self) {
        const MAX_VISIBLE: usize = 6;
        if self.completions.len() <= MAX_VISIBLE {
            self.completion_scroll_offset = 0;
            return;
        }
        if self.completion_selected < self.completion_scroll_offset {
            self.completion_scroll_offset = self.completion_selected;
        } else if self.completion_selected >= self.completion_scroll_offset + MAX_VISIBLE {
            self.completion_scroll_offset = self.completion_selected + 1 - MAX_VISIBLE;
        }
        let max_start = self.completions.len().saturating_sub(MAX_VISIBLE);
        self.completion_scroll_offset = self.completion_scroll_offset.min(max_start);
    }

    /// Accept the selected DAP completion item into `self.input_text`, honoring `start`/`length` when supplied.
    pub fn accept_selected_completion(&mut self) -> bool {
        let Some(item) = self.completions.get(self.completion_selected).cloned() else {
            return false;
        };
        let insert_text = item.text.unwrap_or(item.label);
        if let Some(start_col) = item.start {
            // DAP completion `start` is 0-based or 1-based character offset; clamp safely to char boundary.
            let char_start = (start_col as usize).min(self.input_text.chars().count());
            let byte_start = self
                .input_text
                .char_indices()
                .nth(char_start)
                .map(|(b, _)| b)
                .unwrap_or(self.input_text.len());
            let byte_end = if let Some(len) = item.length {
                let char_end = (char_start + len as usize).min(self.input_text.chars().count());
                self.input_text
                    .char_indices()
                    .nth(char_end)
                    .map(|(b, _)| b)
                    .unwrap_or(self.input_text.len())
            } else {
                self.input_text.len()
            };
            self.input_text.replace_range(byte_start..byte_end, &insert_text);
        } else {
            // Replace trailing identifier fragment
            let split_idx = self
                .input_text
                .rfind(|c: char| !c.is_alphanumeric() && c != '_')
                .map(|i| {
                    let ch = self.input_text[i..].chars().next().unwrap();
                    i + ch.len_utf8()
                })
                .unwrap_or(0);
            self.input_text.replace_range(split_idx.., &insert_text);
        }
        self.input_state.reset_to_end(&self.input_text);
        self.close_completions();
        true
    }

    /// Fetch DAP `completions` for the current REPL input text and cursor column.
    pub async fn fetch_completions(
        &mut self,
        client: &DapClient,
        frame_id: Option<u32>,
    ) -> Result<usize, DapError> {
        let cursor = self.input_state.cursor(&self.input_text);
        let col = self.input_text[..cursor].chars().count() as u32 + 1;
        let items = client
            .completions(&self.input_text, col, frame_id, None)
            .await?;
        let count = items.len();
        self.set_completions(items);
        Ok(count)
    }

    fn effective_entries(&self) -> Vec<DebugConsoleEntry> {
        // Keep backwards compatibility if a caller pushed directly into `self.output_lines`.
        if self.entries.len() == self.output_lines.len() {
            self.entries.clone()
        } else {
            self.output_lines
                .iter()
                .map(|e| DebugConsoleEntry {
                    category: e.category.clone(),
                    text: e.text.clone(),
                    variables_reference: 0,
                    expanded: false,
                    source_label: None,
                })
                .collect()
        }
    }

    fn matches_filter(&self, entry: &DebugConsoleEntry) -> bool {
        let f = self.filter_text.trim().to_lowercase();
        if f.is_empty() {
            return true;
        }
        let text_l = entry.text.to_lowercase();
        let cat_l = entry.category.to_lowercase();
        for tok in f.split_whitespace() {
            if let Some(neg) = tok.strip_prefix('!') {
                if !neg.is_empty() && (text_l.contains(neg) || cat_l.contains(neg)) {
                    return false;
                }
            } else if !text_l.contains(tok) && !cat_l.contains(tok) {
                return false;
            }
        }
        true
    }

    fn build_display_rows(&self) -> (Vec<DebugConsoleEntry>, Vec<ConsoleDisplayRow>) {
        let entries = self.effective_entries();
        let mut rows = Vec::new();
        for (idx, entry) in entries.iter().enumerate() {
            if !self.matches_filter(entry) {
                continue;
            }
            rows.push(ConsoleDisplayRow::Entry { entry_idx: idx });
            if entry.expanded && entry.variables_reference > 0 {
                let mut visited = HashSet::new();
                visited.insert(entry.variables_reference);
                self.push_child_var_rows(entry.variables_reference, 1, &mut visited, &mut rows);
            }
        }
        (entries, rows)
    }

    fn push_child_var_rows(
        &self,
        var_ref: u32,
        depth: usize,
        visited: &mut HashSet<u32>,
        out: &mut Vec<ConsoleDisplayRow>,
    ) {
        if depth > 16 {
            return;
        }
        let Some(children) = self.variable_children.get(&var_ref) else {
            return;
        };
        for child in children {
            let child_expanded =
                child.variables_reference > 0 && self.expanded_var_refs.contains(&child.variables_reference);
            out.push(ConsoleDisplayRow::Variable {
                depth,
                var: child.clone(),
                expanded: child_expanded,
            });
            if child_expanded && visited.insert(child.variables_reference) {
                self.push_child_var_rows(child.variables_reference, depth + 1, visited, out);
                visited.remove(&child.variables_reference);
            }
        }
    }

    fn navigate_history(&mut self, older: bool) {
        if self.history.is_empty() {
            return;
        }
        if older {
            let next = match self.history_index {
                None => self.history.len() - 1,
                Some(0) => 0,
                Some(i) => i - 1,
            };
            self.history_index = Some(next);
            self.input_text = self.history[next].clone();
            self.input_state.reset_to_end(&self.input_text);
        } else if let Some(i) = self.history_index {
            if i + 1 < self.history.len() {
                self.history_index = Some(i + 1);
                self.input_text = self.history[i + 1].clone();
                self.input_state.reset_to_end(&self.input_text);
            } else {
                self.history_index = None;
                self.input_text.clear();
                self.input_state.reset_to_end("");
            }
        }
    }

    fn submit_input(&mut self) {
        let expr = std::mem::take(&mut self.input_text);
        self.input_state.reset_to_end("");
        self.close_completions();
        self.history_index = None;
        if !expr.trim().is_empty() {
            if self.history.last().map(String::as_str) != Some(expr.as_str()) {
                self.history.push(expr.clone());
            }
            self.append_output("console", &format!("> {}\n", expr));
            self.last_action = Some(DebugViewAction::EvaluateExpression { expression: expr });
        }
    }
}

impl View for DebugConsoleView {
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

        // Panel background
        scene.push_finite_quad(Quad::new(bounds).with_background(theme.panel_bg));

        let toolbar_h = Self::TOOLBAR_HEIGHT.min(bounds.height());
        let input_h = Self::INPUT_HEIGHT.min((bounds.height() - toolbar_h).max(0.0));
        let output_h = (bounds.height() - toolbar_h - input_h).max(0.0);

        // 1. Top toolbar: filter input + Clear button
        let toolbar_rect = Rect::from_xywh(bounds.min_x(), bounds.min_y(), bounds.width(), toolbar_h);
        scene.push_finite_quad(
            Quad::new(toolbar_rect)
                .with_background(theme.sidebar_bg)
                .with_border_edges(theme.panel_border, Edges::new(0.0, 0.0, 1.0, 0.0)),
        );

        let clear_rect = Rect::from_xywh(bounds.max_x() - 56.0, bounds.min_y() + 2.0, 48.0, toolbar_h - 4.0);
        if clear_rect.is_finite_positive() {
            scene.push_finite_quad(
                Quad::new(clear_rect)
                    .with_background(theme.panel_bg)
                    .with_border_edges(theme.panel_border, Edges::all(1.0))
                    .with_corner_radius(2.0),
            );
            scene.push_finite_text(
                GlyphRun::new(
                    "Clear".to_string(),
                    Point::new(clear_rect.min_x() + 8.0, clear_rect.min_y() + 2.0),
                    clear_rect,
                    theme.editor_foreground,
                    font.font_size * 0.78,
                )
                .with_font_metrics(font),
            );
        }

        let filter_w = (bounds.width() - 74.0).clamp(40.0, 280.0);
        let filter_rect = Rect::from_xywh(bounds.min_x() + 8.0, bounds.min_y() + 2.0, filter_w, toolbar_h - 4.0);
        let filter_text_rect = Rect::from_xywh(
            filter_rect.min_x() + 5.0,
            filter_rect.min_y() + 1.0,
            (filter_rect.width() - 10.0).max(1.0),
            (filter_rect.height() - 2.0).max(1.0),
        );
        if filter_rect.is_finite_positive() {
            let border = if self.filter_focused {
                theme.focus_border
            } else {
                theme.widgets.input_border
            };
            scene.push_finite_quad(
                Quad::new(filter_rect)
                    .with_background(theme.widgets.input_bg)
                    .with_border_edges(border, Edges::all(1.0))
                    .with_corner_radius(2.0),
            );
            let fstyle = TextInputRenderStyle {
                placeholder: "Filter console output (e.g. text, !noise)",
                font_size: font.font_size * 0.8,
                text_color: theme.widgets.input_fg,
                placeholder_color: theme.chrome.placeholder_fg,
                selection_bg: theme.editor_selection,
                selection_fg: theme.widgets.input_fg,
                caret_color: theme.editor_cursor,
                focused: self.filter_focused,
                caret_visible: true,
            };
            self.filter_input_state
                .render(&self.filter_text, filter_text_rect, font, &fstyle, scene);
        }

        // 2. Scrollable output lines with ANSI coloring + structured object expansion
        let output_top = bounds.min_y() + toolbar_h;
        let output_rect = Rect::from_xywh(bounds.min_x(), output_top, bounds.width(), output_h);
        let (entries, rows) = self.build_display_rows();
        let line_h = font.line_height.max(16.0);
        let visible_lines = (output_h / line_h).ceil() as usize + 1;
        let max_scroll = rows.len().saturating_sub(visible_lines.saturating_sub(1)) as f32;
        let safe_scroll = if self.scroll_top.is_finite() {
            self.scroll_top.clamp(0.0, max_scroll.max(0.0))
        } else {
            0.0
        };
        let start_idx = (safe_scroll.floor() as usize).min(rows.len());
        let end_idx = (start_idx + visible_lines).min(rows.len());

        let mut expand_targets = Vec::new();
        if output_rect.is_finite_positive() {
            scene.push_clip(output_rect);
            for (vis_i, row) in rows[start_idx..end_idx].iter().enumerate() {
                let line_y = output_top + (vis_i as f32) * line_h + 2.0;
                let row_rect = Rect::from_xywh(bounds.min_x(), line_y, bounds.width(), line_h);
                match row {
                    ConsoleDisplayRow::Entry { entry_idx } => {
                        let entry = &entries[*entry_idx];
                        let default_color = match entry.category.as_str() {
                            "stderr" => theme.editor_error_foreground,
                            "console" => theme.editor_info_foreground,
                            "important" => theme.editor_warning_foreground,
                            _ => theme.editor_foreground,
                        };
                        let mut cur_x = bounds.min_x() + 10.0;
                        if entry.variables_reference > 0 {
                            let arrow = if entry.expanded { "▾ " } else { "▸ " };
                            let arrow_rect = Rect::from_xywh(cur_x - 2.0, line_y, 18.0, line_h);
                            expand_targets.push((arrow_rect, ConsoleExpandTarget::Entry(*entry_idx)));
                            scene.push_finite_text(
                                GlyphRun::new(
                                    arrow.to_string(),
                                    Point::new(cur_x, line_y),
                                    arrow_rect,
                                    theme.sidebar_header_fg,
                                    font.font_size * 0.85,
                                )
                                .with_font_metrics(font),
                            );
                            cur_x += 14.0;
                        }
                        let font_size = font.font_size * 0.85;
                        for (seg, seg_color) in parse_ansi_segments(&entry.text, default_color) {
                            let clean = seg.trim_end_matches(['\r', '\n']);
                            if clean.is_empty() {
                                continue;
                            }
                            let seg_w = font.text_width_sized(clean, font_size);
                            scene.push_finite_text(
                                GlyphRun::new(
                                    clean.to_string(),
                                    Point::new(cur_x, line_y),
                                    row_rect,
                                    seg_color,
                                    font_size,
                                )
                                .with_font_metrics(font),
                            );
                            cur_x += seg_w;
                        }
                    }
                    ConsoleDisplayRow::Variable {
                        depth,
                        var,
                        expanded,
                    } => {
                        let indent = bounds.min_x() + 16.0 + (*depth as f32) * 14.0;
                        let prefix = if var.variables_reference > 0 {
                            let arrow_rect = Rect::from_xywh(indent - 2.0, line_y, 18.0, line_h);
                            expand_targets.push((
                                arrow_rect,
                                ConsoleExpandTarget::VariableRef(var.variables_reference),
                            ));
                            if *expanded { "▾ " } else { "▸ " }
                        } else {
                            "  "
                        };
                        let text = match &var.type_name {
                            Some(ty) if !ty.is_empty() => {
                                format!("{}{}: {} ({})", prefix, var.name, var.value, ty)
                            }
                            _ => format!("{}{}: {}", prefix, var.name, var.value),
                        };
                        scene.push_finite_text(
                            GlyphRun::new(
                                text,
                                Point::new(indent, line_y),
                                row_rect,
                                theme.editor_foreground,
                                font.font_size * 0.82,
                            )
                            .with_font_metrics(font),
                        );
                    }
                }
            }
            scene.pop_clip();
            theme.push_scrollbar(
                scene,
                output_rect,
                rows.len() as f32 * line_h,
                safe_scroll * line_h,
            );
        }

        // 3. Bottom REPL input prompt using TextInputState
        let input_rect =
            Rect::from_xywh(bounds.min_x(), bounds.max_y() - input_h, bounds.width(), input_h);
        let input_border = if self.input_focused {
            theme.focus_border
        } else {
            theme.panel_border
        };
        scene.push_finite_quad(
            Quad::new(input_rect)
                .with_background(theme.command_palette_bg)
                .with_border_edges(input_border, Edges::new(1.0, 0.0, 0.0, 0.0)),
        );
        scene.push_finite_text(
            GlyphRun::new(
                ">".to_string(),
                Point::new(input_rect.min_x() + 8.0, input_rect.min_y() + 6.0),
                Rect::from_xywh(
                    input_rect.min_x() + 8.0,
                    input_rect.min_y() + 6.0,
                    16.0,
                    font.line_height,
                ),
                theme.command_palette_border,
                font.font_size * 0.9,
            )
            .with_font_metrics(font),
        );
        let input_text_rect = Rect::from_xywh(
            input_rect.min_x() + 24.0,
            input_rect.min_y() + 2.0,
            (input_rect.width() - 32.0).max(1.0),
            (input_rect.height() - 4.0).max(1.0),
        );
        let input_style = TextInputRenderStyle {
            placeholder: "Evaluate expression in current stack frame...",
            font_size: font.font_size * 0.85,
            text_color: theme.editor_foreground,
            placeholder_color: theme.sidebar_header_fg,
            selection_bg: theme.editor_selection,
            selection_fg: theme.editor_foreground,
            caret_color: theme.editor_cursor,
            focused: self.input_focused,
            caret_visible: true,
        };
        self.input_state
            .render(&self.input_text, input_text_rect, font, &input_style, scene);

        // 4. Autocomplete dropdown popup above input prompt
        let mut completion_targets = Vec::new();
        if self.completions_open && !self.completions.is_empty() {
            let item_h = 20.0;
            let shown = self.completions.len().min(6);
            let popup_h = shown as f32 * item_h + 4.0;
            let popup_w = (bounds.width() * 0.45).clamp(180.0, 360.0);
            let popup_y = (input_rect.min_y() - popup_h).max(bounds.min_y() + toolbar_h);
            let popup_rect = Rect::from_xywh(input_rect.min_x() + 24.0, popup_y, popup_w, popup_h);
            if popup_rect.is_finite_positive() {
                scene.push_finite_shadow(Shadow {
                    bounds: popup_rect,
                    offset: Point::new(0.0, 2.0),
                    blur: 6.0,
                    spread: 0.0,
                    color: Rgba::new(0.0, 0.0, 0.0, 0.4),
                });
                scene.push_finite_quad(
                    Quad::new(popup_rect)
                        .with_background(theme.command_palette_bg)
                        .with_border_edges(theme.panel_border, Edges::all(1.0))
                        .with_corner_radius(3.0),
                );
                let max_start = self.completions.len().saturating_sub(shown);
                let mut win_start = self.completion_scroll_offset.min(max_start);
                if self.completion_selected < win_start {
                    win_start = self.completion_selected;
                } else if self.completion_selected >= win_start + shown {
                    win_start = (self.completion_selected + 1).saturating_sub(shown);
                }
                win_start = win_start.min(max_start);

                for (row_idx, (real_idx, item)) in self
                    .completions
                    .iter()
                    .enumerate()
                    .skip(win_start)
                    .take(shown)
                    .enumerate()
                {
                    let iy = popup_rect.min_y() + 2.0 + row_idx as f32 * item_h;
                    let irect = Rect::from_xywh(popup_rect.min_x() + 2.0, iy, popup_w - 4.0, item_h);
                    if real_idx == self.completion_selected {
                        scene.push_finite_quad(
                            Quad::new(irect).with_background(theme.command_palette_selected_bg),
                        );
                    }
                    let label = match &item.detail {
                        Some(d) if !d.is_empty() => format!("{}  ({})", item.label, d),
                        _ => item.label.clone(),
                    };
                    scene.push_finite_text(
                        GlyphRun::new(
                            label,
                            Point::new(irect.min_x() + 6.0, iy + 2.0),
                            irect,
                            theme.editor_foreground,
                            font.font_size * 0.82,
                        )
                        .with_font_metrics(font),
                    );
                    completion_targets.push((irect, real_idx));
                }
            }
        }

        let mut cache = self.layout.write();
        cache.filter_rect = Some(filter_rect);
        cache.clear_rect = Some(clear_rect);
        cache.input_rect = Some(input_rect);
        cache.input_text_rect = Some(input_text_rect);
        cache.filter_text_rect = Some(filter_text_rect);
        cache.output_rect = Some(output_rect);
        cache.expand_targets = expand_targets;
        cache.completion_targets = completion_targets;
        cache.last_font = Some(font.clone());
        cache.total_rows = rows.len();
    }

    fn handle_event(&mut self, event: &InputEvent, bounds: Rect) -> EventResult {
        if !bounds.is_finite_positive() {
            return EventResult::Ignored;
        }
        let input_h = Self::INPUT_HEIGHT;
        let input_rect =
            Rect::from_xywh(bounds.min_x(), bounds.max_y() - input_h, bounds.width(), input_h);

        match event {
            InputEvent::ScrollWheel(scroll) => {
                if !scroll.position.x.is_finite()
                    || !scroll.position.y.is_finite()
                    || !scroll.delta_y.is_finite()
                    || !bounds.contains(scroll.position)
                {
                    return EventResult::Ignored;
                }
                let total_rows = self.build_display_rows().1.len();
                let max_scroll = total_rows.saturating_sub(1) as f32;
                let safe = if self.scroll_top.is_finite() {
                    self.scroll_top.clamp(0.0, max_scroll)
                } else {
                    0.0
                };
                let step = -scroll.delta_y / 18.0;
                let next = safe + step;
                if next.is_finite() {
                    self.scroll_top = next.clamp(0.0, max_scroll);
                }
                EventResult::Consumed
            }
            InputEvent::MouseDown(mouse) if mouse.button == MouseButton::Left => {
                if !bounds.contains(mouse.position) {
                    return EventResult::Ignored;
                }
                let (comp_hit, clear_hit, filter_hit, expand_hit, input_tr, filter_tr, font_opt) = {
                    let cache = self.layout.read();
                    let comp = cache
                        .completion_targets
                        .iter()
                        .find(|(r, _)| r.contains(mouse.position))
                        .map(|(_, i)| *i);
                    let clear = cache.clear_rect.is_some_and(|r| r.contains(mouse.position));
                    let filter = cache.filter_rect.is_some_and(|r| r.contains(mouse.position));
                    let expand = cache
                        .expand_targets
                        .iter()
                        .find(|(r, _)| r.contains(mouse.position))
                        .map(|(_, t)| *t);
                    (
                        comp,
                        clear,
                        filter,
                        expand,
                        cache.input_text_rect,
                        cache.filter_text_rect,
                        cache.last_font.clone(),
                    )
                };

                if let Some(idx) = comp_hit {
                    self.completion_selected = idx;
                    self.accept_selected_completion();
                    return EventResult::Consumed;
                }
                if clear_hit {
                    self.clear();
                    return EventResult::Consumed;
                }
                if filter_hit {
                    self.filter_focused = true;
                    self.input_focused = false;
                    if let (Some(tr), Some(font)) = (filter_tr, font_opt) {
                        self.filter_input_state.handle_mouse_down(
                            &self.filter_text,
                            mouse,
                            tr,
                            &font,
                            font.font_size * 0.8,
                        );
                    }
                    return EventResult::Consumed;
                }
                if let Some(target) = expand_hit {
                    match target {
                        ConsoleExpandTarget::Entry(idx) => {
                            self.toggle_entry_expand(idx);
                        }
                        ConsoleExpandTarget::VariableRef(vref) => {
                            self.toggle_child_var_expand(vref);
                        }
                    }
                    return EventResult::Consumed;
                }
                if input_rect.contains(mouse.position) {
                    self.input_focused = true;
                    self.filter_focused = false;
                    if let (Some(tr), Some(font)) = (input_tr, font_opt) {
                        self.input_state.handle_mouse_down(
                            &self.input_text,
                            mouse,
                            tr,
                            &font,
                            font.font_size * 0.85,
                        );
                    }
                    EventResult::Consumed
                } else {
                    self.input_focused = false;
                    self.filter_focused = false;
                    self.close_completions();
                    EventResult::Consumed
                }
            }
            InputEvent::ImePreedit { text, cursor } => {
                if self.input_focused {
                    self.input_state.handle_ime_preedit(text.clone(), *cursor);
                    EventResult::Consumed
                } else if self.filter_focused {
                    self.filter_input_state
                        .handle_ime_preedit(text.clone(), *cursor);
                    EventResult::Consumed
                } else {
                    EventResult::Ignored
                }
            }
            InputEvent::ImeCommit(text) => {
                if self.input_focused {
                    self.input_state
                        .handle_ime_commit(&mut self.input_text, text);
                    EventResult::Consumed
                } else if self.filter_focused {
                    self.filter_input_state
                        .handle_ime_commit(&mut self.filter_text, text);
                    self.scroll_top = 0.0;
                    EventResult::Consumed
                } else {
                    EventResult::Ignored
                }
            }
            InputEvent::KeyDown(key) => {
                if self.filter_focused {
                    if key.key == KeyCode::Escape {
                        if !self.filter_text.is_empty() {
                            self.set_filter("");
                        } else {
                            self.filter_focused = false;
                        }
                        return EventResult::Consumed;
                    }
                    let outcome = self.filter_input_state.handle_key_down(
                        &mut self.filter_text,
                        key,
                        self.clipboard.as_deref(),
                    );
                    if outcome.changed {
                        self.scroll_top = 0.0;
                    }
                    return if outcome.consumed {
                        EventResult::Consumed
                    } else {
                        EventResult::Ignored
                    };
                }

                if !self.input_focused {
                    return EventResult::Ignored;
                }

                // Autocomplete dropdown navigation & acceptance
                if self.completions_open && !self.completions.is_empty() {
                    match key.key {
                        KeyCode::ArrowDown => {
                            self.completion_selected =
                                (self.completion_selected + 1) % self.completions.len();
                            self.ensure_completion_selected_visible();
                            return EventResult::Consumed;
                        }
                        KeyCode::ArrowUp => {
                            self.completion_selected = if self.completion_selected == 0 {
                                self.completions.len() - 1
                            } else {
                                self.completion_selected - 1
                            };
                            self.ensure_completion_selected_visible();
                            return EventResult::Consumed;
                        }
                        KeyCode::Tab | KeyCode::Enter => {
                            self.accept_selected_completion();
                            return EventResult::Consumed;
                        }
                        KeyCode::Escape => {
                            self.close_completions();
                            return EventResult::Consumed;
                        }
                        _ => {}
                    }
                }

                // Ctrl+Space requests DAP completions
                if (key.modifiers.ctrl || key.modifiers.meta) && key.key == KeyCode::Space {
                    let cursor = self.input_state.cursor(&self.input_text);
                    let col = self.input_text[..cursor].chars().count() as u32 + 1;
                    self.pending_extended_actions
                        .push(DebugExtendedAction::RequestCompletions {
                            text: self.input_text.clone(),
                            column: col,
                        });
                    return EventResult::Consumed;
                }

                match key.key {
                    KeyCode::Enter => {
                        self.submit_input();
                        EventResult::Consumed
                    }
                    KeyCode::ArrowUp => {
                        self.navigate_history(true);
                        EventResult::Consumed
                    }
                    KeyCode::ArrowDown => {
                        self.navigate_history(false);
                        EventResult::Consumed
                    }
                    KeyCode::Escape => {
                        self.input_focused = false;
                        self.close_completions();
                        EventResult::Consumed
                    }
                    _ => {
                        let outcome = self.input_state.handle_key_down(
                            &mut self.input_text,
                            key,
                            self.clipboard.as_deref(),
                        );
                        if outcome.changed {
                            self.history_index = None;
                        }
                        if outcome.consumed {
                            EventResult::Consumed
                        } else {
                            EventResult::Ignored
                        }
                    }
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
    use rustcode_platform::render::{KeyEvent, MouseEvent};

    #[test]
    fn test_regression_debug_console_completion_popup_scrolls_past_six_items() {
        let mut console = DebugConsoleView::new();
        console.input_focused = true;
        console.input_text = "it".to_string();
        let items: Vec<DapCompletionItem> = (0..10)
            .map(|i| DapCompletionItem {
                label: format!("item_{i}"),
                text: None,
                sort_text: None,
                detail: None,
                item_type: None,
                start: None,
                length: None,
                selection_start: None,
                selection_length: None,
            })
            .collect();
        console.set_completions(items);

        let bounds = Rect::from_xywh(0.0, 0.0, 640.0, 260.0);
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();

        // Initially items 0..6 are shown
        let mut scene0 = Scene::new();
        console.render(bounds, &theme, &font, &mut scene0);
        assert!(scene0.contains_text("item_0"));
        assert!(!scene0.contains_text("item_7"));

        // ArrowDown 7 times selects index 7 and scrolls the 6-row window
        for _ in 0..7 {
            assert_eq!(
                console.handle_event(
                    &InputEvent::KeyDown(KeyEvent::new(KeyCode::ArrowDown, Modifiers::none())),
                    bounds,
                ),
                EventResult::Consumed
            );
        }
        assert_eq!(console.completion_selected, 7);
        assert_eq!(console.completion_scroll_offset, 2);

        let mut scene7 = Scene::new();
        console.render(bounds, &theme, &font, &mut scene7);
        assert!(scene7.contains_text("item_7"));
        assert!(!scene7.contains_text("item_0"));

        // Target cache maps clicked row to real index 7, and clicking accepts `item_7`
        let target7 = console
            .layout
            .read()
            .completion_targets
            .iter()
            .find(|(_, idx)| *idx == 7)
            .map(|(r, _)| *r)
            .expect("completion target for real index 7 must exist");
        let click_pt = Point::new(
            target7.min_x() + target7.width() * 0.5,
            target7.min_y() + target7.height() * 0.5,
        );
        assert_eq!(
            console.handle_event(
                &InputEvent::MouseDown(MouseEvent::new(click_pt, MouseButton::Left)),
                bounds,
            ),
            EventResult::Consumed
        );
        assert_eq!(console.input_text, "item_7");
        assert!(!console.completions_open);
    }
}
