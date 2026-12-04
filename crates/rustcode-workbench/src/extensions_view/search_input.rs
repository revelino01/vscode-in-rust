//! Single-line text input controller for the Extensions Marketplace search box.
//!
//! Supports caret positioning, mouse click/drag selection, double-click word select,
//! triple-click select-all, keyboard selection (`Shift+Left/Right/Home/End`),
//! word navigation (`Ctrl+Left/Right/Backspace`), OS clipboard (`Ctrl+A/C/X/V`),
//! and IME commit.

use rustcode_platform::render::{
    FontMetrics, GlyphRun, KeyCode, KeyEvent, MouseEvent, Point, Quad, Rect, Scene,
    WorkbenchThemeStyles,
};
use std::sync::Arc;

pub type ClipboardReadFn = Arc<dyn Fn() -> Option<String> + Send + Sync>;
pub type ClipboardWriteFn = Arc<dyn Fn(&str) + Send + Sync>;

/// Result of handling a keyboard or mouse edit in [`SearchTextInput`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextInputOutcome {
    Ignored,
    Consumed,
    Changed,
    Submit,
    EscapeCleared,
    EscapeUnfocused,
}

#[derive(Clone)]
pub struct SearchTextInput {
    pub caret: usize,
    pub selection_anchor: Option<usize>,
    pub dragging: bool,
    pub scroll_x: f32,
    pub cursor_blink_visible: bool,
    pub clipboard_read: Option<ClipboardReadFn>,
    pub clipboard_write: Option<ClipboardWriteFn>,
}

impl Default for SearchTextInput {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for SearchTextInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SearchTextInput")
            .field("caret", &self.caret)
            .field("selection_anchor", &self.selection_anchor)
            .field("dragging", &self.dragging)
            .field("scroll_x", &self.scroll_x)
            .finish()
    }
}

impl SearchTextInput {
    pub fn new() -> Self {
        Self {
            caret: 0,
            selection_anchor: None,
            dragging: false,
            scroll_x: 0.0,
            cursor_blink_visible: true,
            clipboard_read: None,
            clipboard_write: None,
        }
    }

    pub fn set_clipboard_callbacks(&mut self, read: ClipboardReadFn, write: ClipboardWriteFn) {
        self.clipboard_read = Some(read);
        self.clipboard_write = Some(write);
    }

    pub fn char_len(text: &str) -> usize {
        text.chars().count()
    }

    pub fn char_to_byte(text: &str, char_idx: usize) -> usize {
        text.char_indices()
            .nth(char_idx)
            .map(|(b, _)| b)
            .unwrap_or(text.len())
    }

    pub fn clamp_state(&mut self, text: &str) {
        let len = Self::char_len(text);
        self.caret = self.caret.min(len);
        if let Some(anchor) = self.selection_anchor {
            let clamped = anchor.min(len);
            if clamped == self.caret {
                self.selection_anchor = None;
            } else {
                self.selection_anchor = Some(clamped);
            }
        }
        if !self.scroll_x.is_finite() || self.scroll_x < 0.0 {
            self.scroll_x = 0.0;
        }
    }

    pub fn selection_range(&self, text: &str) -> Option<(usize, usize)> {
        let len = Self::char_len(text);
        let anchor = self.selection_anchor?.min(len);
        let caret = self.caret.min(len);
        if anchor == caret {
            None
        } else {
            Some((anchor.min(caret), anchor.max(caret)))
        }
    }

    pub fn selected_text<'a>(&self, text: &'a str) -> Option<&'a str> {
        let (start, end) = self.selection_range(text)?;
        let sb = Self::char_to_byte(text, start);
        let eb = Self::char_to_byte(text, end);
        Some(&text[sb..eb])
    }

    pub fn select_all(&mut self, text: &str) {
        let len = Self::char_len(text);
        if len == 0 {
            self.caret = 0;
            self.selection_anchor = None;
        } else {
            self.selection_anchor = Some(0);
            self.caret = len;
        }
    }

    pub fn move_to_end(&mut self, text: &str) {
        self.caret = Self::char_len(text);
        self.selection_anchor = None;
    }

    pub fn clear_selection(&mut self) {
        self.selection_anchor = None;
    }

    fn delete_selection(&mut self, text: &mut String) -> bool {
        let Some((start, end)) = self.selection_range(text) else {
            return false;
        };
        let sb = Self::char_to_byte(text, start);
        let eb = Self::char_to_byte(text, end);
        text.replace_range(sb..eb, "");
        self.caret = start;
        self.selection_anchor = None;
        true
    }

    pub fn insert_str(&mut self, text: &mut String, inserted: &str) -> bool {
        let sanitized: String = inserted
            .chars()
            .filter(|c| !c.is_control() || *c == ' ')
            .collect();
        let had_sel = self.delete_selection(text);
        if sanitized.is_empty() {
            return had_sel;
        }
        self.clamp_state(text);
        let byte_idx = Self::char_to_byte(text, self.caret);
        text.insert_str(byte_idx, &sanitized);
        self.caret += sanitized.chars().count();
        self.selection_anchor = None;
        true
    }

    fn word_boundary_left(text: &str, from: usize) -> usize {
        let chars: Vec<char> = text.chars().collect();
        let mut i = from.min(chars.len());
        while i > 0 && !is_word_char(chars[i - 1]) {
            i -= 1;
        }
        while i > 0 && is_word_char(chars[i - 1]) {
            i -= 1;
        }
        i
    }

    fn word_boundary_right(text: &str, from: usize) -> usize {
        let chars: Vec<char> = text.chars().collect();
        let mut i = from.min(chars.len());
        while i < chars.len() && is_word_char(chars[i]) {
            i += 1;
        }
        while i < chars.len() && !is_word_char(chars[i]) {
            i += 1;
        }
        i
    }

    fn word_span_at(text: &str, idx: usize) -> (usize, usize) {
        let chars: Vec<char> = text.chars().collect();
        if chars.is_empty() {
            return (0, 0);
        }
        let pos = idx.min(chars.len().saturating_sub(1));
        let target_word = is_word_char(chars[pos]);
        let mut start = pos;
        while start > 0 && is_word_char(chars[start - 1]) == target_word {
            start -= 1;
        }
        let mut end = pos + 1;
        while end < chars.len() && is_word_char(chars[end]) == target_word {
            end += 1;
        }
        (start, end)
    }

    /// Map a window X coordinate inside the search input text area to a character index.
    pub fn char_index_at_x(
        &self,
        text: &str,
        x: f32,
        text_origin_x: f32,
        font: &FontMetrics,
        font_size: f32,
    ) -> usize {
        let rel_x = (x - text_origin_x + self.scroll_x).max(0.0);
        if text.is_empty() || rel_x <= 0.0 {
            return 0;
        }
        let mut prev_w = 0.0f32;
        let mut idx = 0usize;
        for (byte_idx, ch) in text.char_indices() {
            let next_end = byte_idx + ch.len_utf8();
            let cur_w = font.text_width_sized(&text[..next_end], font_size);
            let mid = (prev_w + cur_w) * 0.5;
            if rel_x < mid {
                return idx;
            }
            prev_w = cur_w;
            idx += 1;
        }
        idx
    }

    pub fn ensure_caret_visible(
        &mut self,
        text: &str,
        viewport_w: f32,
        font: &FontMetrics,
        font_size: f32,
    ) {
        if !viewport_w.is_finite() || viewport_w <= 4.0 {
            self.scroll_x = 0.0;
            return;
        }
        self.clamp_state(text);
        let caret_byte = Self::char_to_byte(text, self.caret);
        let caret_x = font.text_width_sized(&text[..caret_byte], font_size);
        let total_w = font.text_width_sized(text, font_size);
        if total_w <= viewport_w {
            self.scroll_x = 0.0;
            return;
        }
        if caret_x < self.scroll_x {
            self.scroll_x = (caret_x - 8.0).max(0.0);
        } else if caret_x > self.scroll_x + viewport_w - 4.0 {
            self.scroll_x = (caret_x - viewport_w + 8.0).max(0.0);
        }
        let max_scroll = (total_w - viewport_w + 8.0).max(0.0);
        self.scroll_x = self.scroll_x.clamp(0.0, max_scroll);
    }

    pub fn handle_mouse_down(
        &mut self,
        text: &str,
        mouse: &MouseEvent,
        text_origin_x: f32,
        viewport_w: f32,
        font: &FontMetrics,
        font_size: f32,
    ) {
        self.clamp_state(text);
        if mouse.is_triple_click() {
            self.select_all(text);
            self.dragging = false;
        } else if mouse.is_double_click() {
            let idx = self.char_index_at_x(text, mouse.position.x, text_origin_x, font, font_size);
            let (s, e) = Self::word_span_at(text, idx);
            if s != e {
                self.selection_anchor = Some(s);
                self.caret = e;
            } else {
                self.selection_anchor = None;
                self.caret = idx;
            }
            self.dragging = false;
        } else {
            let idx = self.char_index_at_x(text, mouse.position.x, text_origin_x, font, font_size);
            if mouse.modifiers.shift {
                if self.selection_anchor.is_none() {
                    self.selection_anchor = Some(self.caret);
                }
                self.caret = idx;
                if self.selection_anchor == Some(self.caret) {
                    self.selection_anchor = None;
                }
            } else {
                self.caret = idx;
                self.selection_anchor = None;
            }
            self.dragging = true;
        }
        self.ensure_caret_visible(text, viewport_w, font, font_size);
    }

    pub fn handle_mouse_move(
        &mut self,
        text: &str,
        pos: Point,
        text_origin_x: f32,
        viewport_w: f32,
        font: &FontMetrics,
        font_size: f32,
    ) -> bool {
        if !self.dragging {
            return false;
        }
        let idx = self.char_index_at_x(text, pos.x, text_origin_x, font, font_size);
        if self.selection_anchor.is_none() && idx != self.caret {
            self.selection_anchor = Some(self.caret);
        }
        self.caret = idx;
        if self.selection_anchor == Some(self.caret) {
            self.selection_anchor = None;
        }
        self.ensure_caret_visible(text, viewport_w, font, font_size);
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

    pub fn handle_key_down(&mut self, text: &mut String, key: &KeyEvent) -> TextInputOutcome {
        self.clamp_state(text);
        let cmd_mod = key.modifiers.ctrl || key.modifiers.meta;

        // Clipboard and Select-All shortcuts
        if cmd_mod && !key.modifiers.alt {
            match key.key {
                KeyCode::Char('a') | KeyCode::Char('A') => {
                    self.select_all(text);
                    return TextInputOutcome::Consumed;
                }
                KeyCode::Char('c') | KeyCode::Char('C') => {
                    if let Some(sel) = self.selected_text(text) {
                        if let Some(write_fn) = &self.clipboard_write {
                            write_fn(sel);
                        }
                    }
                    return TextInputOutcome::Consumed;
                }
                KeyCode::Char('x') | KeyCode::Char('X') => {
                    if let Some(sel) = self.selected_text(text).map(str::to_string) {
                        if let Some(write_fn) = &self.clipboard_write {
                            write_fn(&sel);
                        }
                        self.delete_selection(text);
                        return TextInputOutcome::Changed;
                    }
                    return TextInputOutcome::Consumed;
                }
                KeyCode::Char('v') | KeyCode::Char('V') => {
                    let pasted = self
                        .clipboard_read
                        .as_ref()
                        .and_then(|read_fn| read_fn())
                        .unwrap_or_default();
                    let cleaned = pasted.replace(['\r', '\n'], " ");
                    if self.insert_str(text, &cleaned) {
                        return TextInputOutcome::Changed;
                    }
                    return TextInputOutcome::Consumed;
                }
                _ => {}
            }
        }

        match key.key {
            KeyCode::Enter => TextInputOutcome::Submit,
            KeyCode::Escape => {
                if !text.is_empty() {
                    text.clear();
                    self.caret = 0;
                    self.selection_anchor = None;
                    self.scroll_x = 0.0;
                    TextInputOutcome::EscapeCleared
                } else {
                    TextInputOutcome::EscapeUnfocused
                }
            }
            KeyCode::ArrowLeft => {
                let target = if cmd_mod {
                    Self::word_boundary_left(text, self.caret)
                } else if !key.modifiers.shift {
                    if let Some((start, _)) = self.selection_range(text) {
                        start
                    } else {
                        self.caret.saturating_sub(1)
                    }
                } else {
                    self.caret.saturating_sub(1)
                };
                self.move_caret(target, key.modifiers.shift);
                TextInputOutcome::Consumed
            }
            KeyCode::ArrowRight => {
                let len = Self::char_len(text);
                let target = if cmd_mod {
                    Self::word_boundary_right(text, self.caret)
                } else if !key.modifiers.shift {
                    if let Some((_, end)) = self.selection_range(text) {
                        end
                    } else {
                        (self.caret + 1).min(len)
                    }
                } else {
                    (self.caret + 1).min(len)
                };
                self.move_caret(target, key.modifiers.shift);
                TextInputOutcome::Consumed
            }
            KeyCode::Home => {
                self.move_caret(0, key.modifiers.shift);
                TextInputOutcome::Consumed
            }
            KeyCode::End => {
                let len = Self::char_len(text);
                self.move_caret(len, key.modifiers.shift);
                TextInputOutcome::Consumed
            }
            KeyCode::Backspace => {
                if self.delete_selection(text) {
                    return TextInputOutcome::Changed;
                }
                if self.caret == 0 {
                    return TextInputOutcome::Consumed;
                }
                let start = if cmd_mod {
                    Self::word_boundary_left(text, self.caret)
                } else {
                    self.caret - 1
                };
                let sb = Self::char_to_byte(text, start);
                let eb = Self::char_to_byte(text, self.caret);
                text.replace_range(sb..eb, "");
                self.caret = start;
                self.selection_anchor = None;
                TextInputOutcome::Changed
            }
            KeyCode::Delete => {
                if self.delete_selection(text) {
                    return TextInputOutcome::Changed;
                }
                let len = Self::char_len(text);
                if self.caret >= len {
                    return TextInputOutcome::Consumed;
                }
                let end = if cmd_mod {
                    Self::word_boundary_right(text, self.caret)
                } else {
                    (self.caret + 1).min(len)
                };
                let sb = Self::char_to_byte(text, self.caret);
                let eb = Self::char_to_byte(text, end);
                text.replace_range(sb..eb, "");
                self.selection_anchor = None;
                TextInputOutcome::Changed
            }
            _ => {
                if let Some(ch_str) = key_event_to_text(key) {
                    if self.insert_str(text, &ch_str) {
                        return TextInputOutcome::Changed;
                    }
                    TextInputOutcome::Consumed
                } else {
                    TextInputOutcome::Ignored
                }
            }
        }
    }

    fn move_caret(&mut self, target: usize, extend_selection: bool) {
        if extend_selection {
            if self.selection_anchor.is_none() {
                self.selection_anchor = Some(self.caret);
            }
            self.caret = target;
            if self.selection_anchor == Some(self.caret) {
                self.selection_anchor = None;
            }
        } else {
            self.caret = target;
            self.selection_anchor = None;
        }
    }

    /// Render the text, selection highlight, placeholder, and caret inside `text_clip_rect`.
    #[allow(clippy::too_many_arguments)]
    pub fn render_text(
        &self,
        text: &str,
        placeholder: &str,
        focused: bool,
        input_rect: Rect,
        text_clip_rect: Rect,
        theme: &WorkbenchThemeStyles,
        font: &FontMetrics,
        scene: &mut Scene,
    ) {
        if !text_clip_rect.is_finite_positive() {
            return;
        }
        let text_size = (font.font_size * 0.9).max(1.0);
        let placeholder_size = (font.font_size * 0.88).max(1.0);
        let text_y = input_rect.min_y() + ((input_rect.height() - font.line_height) * 0.5).max(2.0);
        let draw_x = text_clip_rect.min_x() - self.scroll_x;

        scene.push_clip(text_clip_rect);

        if text.is_empty() {
            let ph = font.truncate_text_to_width(
                placeholder,
                text_clip_rect.width(),
                placeholder_size,
            );
            scene.push_finite_text(
                GlyphRun::new(
                    ph,
                    Point::new(text_clip_rect.min_x(), text_y),
                    text_clip_rect,
                    theme.chrome.placeholder_fg,
                    placeholder_size,
                )
                .with_font_metrics(font),
            );
        } else {
            // Selection highlight behind text
            if let Some((sel_start, sel_end)) = self.selection_range(text) {
                let sb = Self::char_to_byte(text, sel_start);
                let eb = Self::char_to_byte(text, sel_end);
                let x0 = draw_x + font.text_width_sized(&text[..sb], text_size);
                let x1 = draw_x + font.text_width_sized(&text[..eb], text_size);
                let sel_rect = Rect::from_xywh(
                    x0,
                    input_rect.min_y() + 3.0,
                    (x1 - x0).max(2.0),
                    (input_rect.height() - 6.0).max(8.0),
                );
                let sel_bg = if focused {
                    theme.editor_selection
                } else {
                    theme.chrome.inactive_selection_bg
                };
                scene.push_finite_quad(Quad::new(sel_rect).with_background(sel_bg));
            }

            let full_w = font.text_width_sized(text, text_size).max(text_clip_rect.width());
            scene.push_finite_text(
                GlyphRun::new(
                    text.to_string(),
                    Point::new(draw_x, text_y),
                    Rect::from_xywh(draw_x, text_y, full_w + 8.0, font.line_height),
                    theme.widgets.input_fg,
                    text_size,
                )
                .with_font_metrics(font),
            );
        }

        if focused && self.cursor_blink_visible {
            let clamped = self.caret.min(Self::char_len(text));
            let caret_byte = Self::char_to_byte(text, clamped);
            let caret_x = (draw_x + font.text_width_sized(&text[..caret_byte], text_size))
                .clamp(text_clip_rect.min_x(), (text_clip_rect.max_x() - 1.5).max(text_clip_rect.min_x()));
            scene.push_finite_quad(
                Quad::new(Rect::from_xywh(
                    caret_x,
                    input_rect.min_y() + 4.0,
                    1.5,
                    (input_rect.height() - 8.0).max(8.0),
                ))
                .with_background(theme.editor_cursor),
            );
        }

        scene.pop_clip();
    }
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '-' || c == '@'
}

fn key_event_to_text(key: &KeyEvent) -> Option<String> {
    if key.modifiers.ctrl || key.modifiers.alt || key.modifiers.meta {
        return None;
    }
    if let Some(text) = &key.text {
        let filtered: String = text.chars().filter(|c| !c.is_control()).collect();
        if !filtered.is_empty() {
            return Some(filtered);
        }
    }
    match key.key {
        KeyCode::Space => Some(" ".to_string()),
        KeyCode::Char(c) => {
            if key.modifiers.shift {
                Some(c.to_uppercase().to_string())
            } else {
                Some(c.to_string())
            }
        }
        _ => None,
    }
}
