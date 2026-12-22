//! Reusable single-line text input state, selection, clipboard, IME, and rendering helper
//! for sidebar and panel inputs (Search, Replace, Include/Exclude, etc.).

use parking_lot::RwLock;
use rustcode_platform::os_ux::ClipboardBackend;
use rustcode_platform::render::{
    render_ime_preedit, FontMetrics, GlyphRun, ImeComposition, KeyCode, KeyEvent, MouseButton,
    MouseEvent, Point, Quad, Rect, Rgba, Scene,
};

/// Outcome of handling a keyboard event in a single-line text input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TextInputKeyOutcome {
    /// Whether the key event was consumed by the text input.
    pub consumed: bool,
    /// Whether the underlying string content changed.
    pub changed: bool,
}

/// Visual styling parameters for rendering a single-line text input's inner text area.
#[derive(Debug, Clone)]
pub struct TextInputRenderStyle<'a> {
    pub placeholder: &'a str,
    pub font_size: f32,
    pub text_color: Rgba,
    pub placeholder_color: Rgba,
    pub selection_bg: Rgba,
    pub selection_fg: Rgba,
    pub caret_color: Rgba,
    pub focused: bool,
    pub caret_visible: bool,
}

/// Reusable single-line text editing state (caret, selection, drag, horizontal scroll, IME).
///
/// Operates against an external `String` so views that expose public string fields (e.g.
/// `SearchQuery::query`, `SearchView::replace_text`) stay the single source of truth with zero
/// desynchronization even when callers mutate the string directly.
#[derive(Debug)]
pub struct TextInputState {
    cursor: usize,
    anchor: usize,
    is_dragging: bool,
    scroll_x: RwLock<f32>,
    ime_composition: Option<ImeComposition>,
    synced_text: String,
}

impl Default for TextInputState {
    fn default() -> Self {
        Self::new()
    }
}

impl Clone for TextInputState {
    fn clone(&self) -> Self {
        Self {
            cursor: self.cursor,
            anchor: self.anchor,
            is_dragging: self.is_dragging,
            scroll_x: RwLock::new(*self.scroll_x.read()),
            ime_composition: self.ime_composition.clone(),
            synced_text: self.synced_text.clone(),
        }
    }
}

/// Owned single-line text input combining the text buffer with [`TextInputState`].
#[derive(Debug, Clone, Default)]
pub struct TextInput {
    pub text: String,
    pub state: TextInputState,
}

impl TextInput {
    pub fn new(text: impl Into<String>) -> Self {
        let text = text.into();
        let mut state = TextInputState::new();
        state.reset_to_end(&text);
        Self { text, state }
    }

    pub fn set_text(&mut self, text: impl Into<String>) {
        self.text = text.into();
        self.state.reset_to_end(&self.text);
    }

    pub fn clear(&mut self) {
        self.text.clear();
        self.state.reset_to_end(&self.text);
    }
}

impl TextInputState {
    pub fn new() -> Self {
        Self {
            cursor: 0,
            anchor: 0,
            is_dragging: false,
            scroll_x: RwLock::new(0.0),
            ime_composition: None,
            synced_text: String::new(),
        }
    }

    /// Synchronize editing offsets if the external `text` was modified outside `TextInputState`.
    pub fn sync(&mut self, text: &str) {
        if self.synced_text != text {
            self.cursor = text.len();
            self.anchor = text.len();
            self.is_dragging = false;
            self.ime_composition = None;
            self.synced_text.clear();
            self.synced_text.push_str(text);
        } else {
            self.cursor = clamp_char_boundary(text, self.cursor);
            self.anchor = clamp_char_boundary(text, self.anchor);
        }
    }

    /// Move caret to the end of `text` with no selection.
    pub fn reset_to_end(&mut self, text: &str) {
        self.cursor = text.len();
        self.anchor = text.len();
        self.is_dragging = false;
        self.ime_composition = None;
        *self.scroll_x.write() = 0.0;
        self.synced_text.clear();
        self.synced_text.push_str(text);
    }

    /// Select all characters in `text`.
    pub fn select_all(&mut self, text: &str) {
        self.sync(text);
        self.anchor = 0;
        self.cursor = text.len();
        self.is_dragging = false;
    }

    /// Select the byte range `start..end` of `text` (clamped to char boundaries).
    pub fn select_range(&mut self, text: &str, start: usize, end: usize) {
        self.sync(text);
        let clamp = |mut i: usize| {
            i = i.min(text.len());
            while !text.is_char_boundary(i) {
                i -= 1;
            }
            i
        };
        self.anchor = clamp(start);
        self.cursor = clamp(end);
        self.is_dragging = false;
    }

    /// Collapse any active selection to the current caret offset.
    pub fn collapse_selection(&mut self, text: &str) {
        self.sync(text);
        self.anchor = self.cursor;
    }

    /// Current caret UTF-8 byte offset within `text`.
    pub fn cursor(&self, text: &str) -> usize {
        if self.synced_text != text {
            text.len()
        } else {
            clamp_char_boundary(text, self.cursor)
        }
    }

    /// Ordered `(start, end)` UTF-8 byte range of the active selection within `text`.
    pub fn selection_range(&self, text: &str) -> (usize, usize) {
        if self.synced_text != text {
            let end = text.len();
            return (end, end);
        }
        let a = clamp_char_boundary(text, self.anchor);
        let c = clamp_char_boundary(text, self.cursor);
        if a <= c {
            (a, c)
        } else {
            (c, a)
        }
    }

    /// Returns `true` when a non-empty selection is active.
    pub fn has_selection(&self, text: &str) -> bool {
        let (start, end) = self.selection_range(text);
        start < end
    }

    /// Returns the currently selected slice of `text`.
    pub fn selected_text<'a>(&self, text: &'a str) -> &'a str {
        let (start, end) = self.selection_range(text);
        &text[start..end]
    }

    /// Returns `true` while a mouse drag selection is in progress.
    pub fn is_dragging(&self) -> bool {
        self.is_dragging
    }

    /// Cancel any active mouse drag selection.
    pub fn stop_dragging(&mut self) {
        self.is_dragging = false;
    }

    /// Active IME preedit composition, if any.
    pub fn ime_composition(&self) -> Option<&ImeComposition> {
        self.ime_composition.as_ref()
    }

    /// Update IME preedit composition state.
    pub fn handle_ime_preedit(&mut self, text: String, cursor: Option<(usize, usize)>) {
        if text.is_empty() {
            self.ime_composition = None;
        } else {
            self.ime_composition = Some(ImeComposition::new(text, cursor));
        }
    }

    /// Clear any active IME preedit composition.
    pub fn handle_ime_disabled(&mut self) {
        self.ime_composition = None;
    }

    /// Commit IME text, replacing the current selection if any. Returns `true` if `text` changed.
    pub fn handle_ime_commit(&mut self, text: &mut String, commit: &str) -> bool {
        self.sync(text);
        self.ime_composition = None;
        if commit.is_empty() {
            return false;
        }
        let sanitized = sanitize_single_line_paste(commit);
        if sanitized.is_empty() {
            return false;
        }
        self.replace_selection_with(text, &sanitized);
        true
    }

    /// Handle left mouse press inside `text_rect` (click caret placement, Shift+click extend,
    /// double-click word select, triple-click select all, start drag selection).
    pub fn handle_mouse_down(
        &mut self,
        text: &str,
        mouse: &MouseEvent,
        text_rect: Rect,
        font: &FontMetrics,
        font_size: f32,
    ) {
        if mouse.button != MouseButton::Left {
            return;
        }
        self.sync(text);
        self.ime_composition = None;

        if mouse.is_triple_click() {
            self.anchor = 0;
            self.cursor = text.len();
            self.is_dragging = false;
            return;
        }

        let scroll_x = *self.scroll_x.read();
        let rel_x = (mouse.position.x - text_rect.min_x()) + scroll_x;
        let offset = hit_test_offset(text, rel_x, font, font_size);

        if mouse.is_double_click() {
            let (ws, we) = word_bounds_at(text, offset);
            self.anchor = ws;
            self.cursor = we;
            self.is_dragging = false;
            self.ensure_cursor_visible(text, text_rect, font, font_size);
            return;
        }

        if mouse.modifiers.shift {
            self.cursor = offset;
        } else {
            self.anchor = offset;
            self.cursor = offset;
        }
        self.is_dragging = true;
        self.ensure_cursor_visible(text, text_rect, font, font_size);
    }

    /// Handle mouse movement while dragging to extend text selection. Returns `true` if consumed.
    pub fn handle_mouse_move(
        &mut self,
        text: &str,
        pos: Point,
        text_rect: Rect,
        font: &FontMetrics,
        font_size: f32,
    ) -> bool {
        if !self.is_dragging {
            return false;
        }
        self.sync(text);
        let scroll_x = *self.scroll_x.read();
        let rel_x = (pos.x - text_rect.min_x()) + scroll_x;
        self.cursor = hit_test_offset(text, rel_x, font, font_size);
        self.ensure_cursor_visible(text, text_rect, font, font_size);
        true
    }

    /// Handle mouse release to finish drag selection. Returns `true` if a drag was active.
    pub fn handle_mouse_up(&mut self) -> bool {
        if self.is_dragging {
            self.is_dragging = false;
            true
        } else {
            false
        }
    }

    /// Handle navigation, selection, editing, and clipboard shortcuts (`Ctrl/Cmd+A/C/X/V`).
    pub fn handle_key_down(
        &mut self,
        text: &mut String,
        key: &KeyEvent,
        clipboard: Option<&dyn ClipboardBackend>,
    ) -> TextInputKeyOutcome {
        self.sync(text);
        let primary = key.modifiers.ctrl || key.modifiers.meta;
        let shift = key.modifiers.shift;
        let alt = key.modifiers.alt;

        // Primary shortcuts (Ctrl/Cmd + A / C / X / V)
        if primary && !alt {
            if let KeyCode::Char(c) = key.key {
                match c.to_ascii_lowercase() {
                    'a' => {
                        self.anchor = 0;
                        self.cursor = text.len();
                        self.is_dragging = false;
                        return TextInputKeyOutcome {
                            consumed: true,
                            changed: false,
                        };
                    }
                    'c' => {
                        let (start, end) = self.selection_range(text);
                        if start < end {
                            if let Some(cb) = clipboard {
                                let _ = cb.write_text(&text[start..end]);
                            }
                        }
                        return TextInputKeyOutcome {
                            consumed: true,
                            changed: false,
                        };
                    }
                    'x' => {
                        let (start, end) = self.selection_range(text);
                        if start < end {
                            if let Some(cb) = clipboard {
                                let _ = cb.write_text(&text[start..end]);
                            }
                            self.delete_range(text, start, end);
                            return TextInputKeyOutcome {
                                consumed: true,
                                changed: true,
                            };
                        }
                        return TextInputKeyOutcome {
                            consumed: true,
                            changed: false,
                        };
                    }
                    'v' => {
                        if let Some(cb) = clipboard {
                            if let Ok(raw) = cb.read_text() {
                                let pasted = sanitize_single_line_paste(&raw);
                                if !pasted.is_empty() || self.has_selection(text) {
                                    self.replace_selection_with(text, &pasted);
                                    return TextInputKeyOutcome {
                                        consumed: true,
                                        changed: true,
                                    };
                                }
                            }
                        }
                        return TextInputKeyOutcome {
                            consumed: true,
                            changed: false,
                        };
                    }
                    _ => {}
                }
            }
        }

        match &key.key {
            KeyCode::ArrowLeft if !alt => {
                let target = if primary {
                    prev_word_boundary(text, self.cursor)
                } else if !shift && self.has_selection(text) {
                    self.selection_range(text).0
                } else {
                    prev_grapheme_boundary(text, self.cursor)
                };
                self.cursor = target;
                if !shift {
                    self.anchor = target;
                }
                TextInputKeyOutcome {
                    consumed: true,
                    changed: false,
                }
            }
            KeyCode::ArrowRight if !alt => {
                let target = if primary {
                    next_word_boundary(text, self.cursor)
                } else if !shift && self.has_selection(text) {
                    self.selection_range(text).1
                } else {
                    next_grapheme_boundary(text, self.cursor)
                };
                self.cursor = target;
                if !shift {
                    self.anchor = target;
                }
                TextInputKeyOutcome {
                    consumed: true,
                    changed: false,
                }
            }
            KeyCode::Home if !alt => {
                self.cursor = 0;
                if !shift {
                    self.anchor = 0;
                }
                TextInputKeyOutcome {
                    consumed: true,
                    changed: false,
                }
            }
            KeyCode::End if !alt => {
                self.cursor = text.len();
                if !shift {
                    self.anchor = text.len();
                }
                TextInputKeyOutcome {
                    consumed: true,
                    changed: false,
                }
            }
            KeyCode::Backspace if !alt => {
                let (start, end) = self.selection_range(text);
                if start < end {
                    self.delete_range(text, start, end);
                    TextInputKeyOutcome {
                        consumed: true,
                        changed: true,
                    }
                } else if self.cursor > 0 {
                    let prev = if primary {
                        prev_word_boundary(text, self.cursor)
                    } else {
                        prev_grapheme_boundary(text, self.cursor)
                    };
                    self.delete_range(text, prev, self.cursor);
                    TextInputKeyOutcome {
                        consumed: true,
                        changed: true,
                    }
                } else {
                    TextInputKeyOutcome {
                        consumed: true,
                        changed: false,
                    }
                }
            }
            KeyCode::Delete if !alt => {
                let (start, end) = self.selection_range(text);
                if start < end {
                    self.delete_range(text, start, end);
                    TextInputKeyOutcome {
                        consumed: true,
                        changed: true,
                    }
                } else if self.cursor < text.len() {
                    let next = if primary {
                        next_word_boundary(text, self.cursor)
                    } else {
                        next_grapheme_boundary(text, self.cursor)
                    };
                    self.delete_range(text, self.cursor, next);
                    TextInputKeyOutcome {
                        consumed: true,
                        changed: true,
                    }
                } else {
                    TextInputKeyOutcome {
                        consumed: true,
                        changed: false,
                    }
                }
            }
            _ if !primary && !alt => {
                let insert = extract_typed_text(key);
                if let Some(chunk) = insert {
                    self.replace_selection_with(text, &chunk);
                    TextInputKeyOutcome {
                        consumed: true,
                        changed: true,
                    }
                } else {
                    TextInputKeyOutcome::default()
                }
            }
            _ => TextInputKeyOutcome::default(),
        }
    }

    /// Compute the IME caret rectangle within `text_rect`.
    pub fn ime_cursor_area(
        &self,
        text: &str,
        text_rect: Rect,
        font: &FontMetrics,
        font_size: f32,
    ) -> Rect {
        let cursor = self.cursor(text);
        let scroll_x = self.compute_effective_scroll_x(text, text_rect, font, font_size);
        let prefix_w = font.text_width_sized(&text[..cursor], font_size);
        let preedit_w = self
            .ime_composition
            .as_ref()
            .filter(|c| !c.text.is_empty())
            .map_or(0.0, |c| {
                let (_, end) = c.selection_range();
                font.text_width_sized(&c.text[..clamp_char_boundary(&c.text, end)], font_size)
            });
        let caret_x = (text_rect.min_x() + prefix_w + preedit_w - scroll_x)
            .clamp(text_rect.min_x(), (text_rect.max_x() - 2.0).max(text_rect.min_x()));
        Rect::from_xywh(
            caret_x,
            text_rect.min_y(),
            font.char_width.max(2.0),
            text_rect.height().max(font.line_height),
        )
    }

    /// Render the text, selection highlight, placeholder, IME preedit, and caret clipped to `text_rect`.
    pub fn render(
        &self,
        text: &str,
        text_rect: Rect,
        font: &FontMetrics,
        style: &TextInputRenderStyle<'_>,
        scene: &mut Scene,
    ) {
        if !text_rect.is_finite_positive() || !font.is_finite() {
            return;
        }

        let scroll_x = self.compute_effective_scroll_x(text, text_rect, font, style.font_size);
        *self.scroll_x.write() = scroll_x;

        let text_y = text_rect.min_y() + ((text_rect.height() - font.line_height) * 0.5).max(0.0);
        let origin_x = text_rect.min_x() - scroll_x;
        let has_preedit = self
            .ime_composition
            .as_ref()
            .is_some_and(|c| !c.text.is_empty());

        scene.push_clip(text_rect);

        if text.is_empty() && !has_preedit {
            if !style.placeholder.is_empty() {
                scene.push_finite_text(
                    GlyphRun::new(
                        style.placeholder.to_string(),
                        Point::new(text_rect.min_x(), text_y),
                        text_rect,
                        style.placeholder_color,
                        style.font_size,
                    )
                    .with_font_metrics(font),
                );
            }
            if style.focused && style.caret_visible {
                let caret_h = (font.line_height - 2.0).clamp(10.0, text_rect.height());
                let caret_y = text_rect.min_y() + ((text_rect.height() - caret_h) * 0.5).max(0.0);
                scene.push_finite_quad(
                    Quad::new(Rect::from_xywh(text_rect.min_x(), caret_y, 1.5, caret_h))
                        .with_background(style.caret_color),
                );
            }
            scene.pop_clip();
            return;
        }

        let cursor = self.cursor(text);
        let (sel_start, sel_end) = self.selection_range(text);

        // 1. Selection highlight rectangle
        if sel_start < sel_end {
            let x0 = origin_x + font.text_width_sized(&text[..sel_start], style.font_size);
            let x1 = origin_x + font.text_width_sized(&text[..sel_end], style.font_size);
            let sel_h = (font.line_height - 1.0).clamp(12.0, text_rect.height());
            let sel_y = text_rect.min_y() + ((text_rect.height() - sel_h) * 0.5).max(0.0);
            let sel_rect = Rect::from_xywh(x0, sel_y, (x1 - x0).max(2.0), sel_h)
                .clamp_to_bounds(text_rect);
            if sel_rect.is_finite_positive() {
                scene.push_finite_quad(
                    Quad::new(sel_rect)
                        .with_background(style.selection_bg)
                        .with_corner_radius(1.0),
                );
            }
        }

        // 2. Text runs (split around IME preedit if active; highlight selected foreground)
        if let Some(comp) = self.ime_composition.as_ref().filter(|c| !c.text.is_empty()) {
            let before = &text[..cursor];
            let after = &text[cursor..];
            let before_w = font.text_width_sized(before, style.font_size);
            if !before.is_empty() {
                scene.push_finite_text(
                    GlyphRun::new(
                        before.to_string(),
                        Point::new(origin_x, text_y),
                        text_rect,
                        style.text_color,
                        style.font_size,
                    )
                    .with_font_metrics(font),
                );
            }
            let preedit_w = render_ime_preedit(
                scene,
                comp,
                origin_x + before_w,
                text_y,
                text_rect,
                font,
                style.text_color,
                style.text_color,
                style.caret_color,
            );
            if !after.is_empty() {
                scene.push_finite_text(
                    GlyphRun::new(
                        after.to_string(),
                        Point::new(origin_x + before_w + preedit_w, text_y),
                        text_rect,
                        style.text_color,
                        style.font_size,
                    )
                    .with_font_metrics(font),
                );
            }
        } else if sel_start < sel_end && style.selection_fg != style.text_color {
            let before = &text[..sel_start];
            let selected = &text[sel_start..sel_end];
            let after = &text[sel_end..];
            let before_w = font.text_width_sized(before, style.font_size);
            let sel_end_w = font.text_width_sized(&text[..sel_end], style.font_size);
            if !before.is_empty() {
                scene.push_finite_text(
                    GlyphRun::new(
                        before.to_string(),
                        Point::new(origin_x, text_y),
                        text_rect,
                        style.text_color,
                        style.font_size,
                    )
                    .with_font_metrics(font),
                );
            }
            scene.push_finite_text(
                GlyphRun::new(
                    selected.to_string(),
                    Point::new(origin_x + before_w, text_y),
                    text_rect,
                    style.selection_fg,
                    style.font_size,
                )
                .with_font_metrics(font),
            );
            if !after.is_empty() {
                scene.push_finite_text(
                    GlyphRun::new(
                        after.to_string(),
                        Point::new(origin_x + sel_end_w, text_y),
                        text_rect,
                        style.text_color,
                        style.font_size,
                    )
                    .with_font_metrics(font),
                );
            }
        } else {
            scene.push_finite_text(
                GlyphRun::new(
                    text.to_string(),
                    Point::new(origin_x, text_y),
                    text_rect,
                    style.text_color,
                    style.font_size,
                )
                .with_font_metrics(font),
            );
        }

        // 3. Caret (when focused, visible, and no active IME preedit which draws its own caret)
        if style.focused && style.caret_visible && !has_preedit {
            let caret_offset_w = font.text_width_sized(&text[..cursor], style.font_size);
            let caret_x = (origin_x + caret_offset_w)
                .clamp(text_rect.min_x(), (text_rect.max_x() - 1.5).max(text_rect.min_x()));
            let caret_h = (font.line_height - 2.0).clamp(10.0, text_rect.height());
            let caret_y = text_rect.min_y() + ((text_rect.height() - caret_h) * 0.5).max(0.0);
            scene.push_finite_quad(
                Quad::new(Rect::from_xywh(caret_x, caret_y, 1.5, caret_h))
                    .with_background(style.caret_color),
            );
        }

        scene.pop_clip();
    }

    fn delete_range(&mut self, text: &mut String, start: usize, end: usize) {
        let s = clamp_char_boundary(text, start.min(end));
        let e = clamp_char_boundary(text, start.max(end));
        text.replace_range(s..e, "");
        self.cursor = s;
        self.anchor = s;
        self.synced_text.clear();
        self.synced_text.push_str(text);
    }

    fn replace_selection_with(&mut self, text: &mut String, replacement: &str) {
        let (start, end) = self.selection_range(text);
        text.replace_range(start..end, replacement);
        let next_pos = start + replacement.len();
        self.cursor = next_pos;
        self.anchor = next_pos;
        self.synced_text.clear();
        self.synced_text.push_str(text);
    }

    fn compute_effective_scroll_x(
        &self,
        text: &str,
        text_rect: Rect,
        font: &FontMetrics,
        font_size: f32,
    ) -> f32 {
        let avail_w = (text_rect.width() - 2.0).max(1.0);
        let full_w = font.text_width_sized(text, font_size);
        if full_w <= avail_w {
            return 0.0;
        }
        let cursor = self.cursor(text);
        let caret_w = font.text_width_sized(&text[..cursor], font_size);
        let mut scroll_x = (*self.scroll_x.read()).clamp(0.0, (full_w - avail_w).max(0.0));
        if caret_w < scroll_x {
            scroll_x = caret_w;
        } else if caret_w > scroll_x + avail_w {
            scroll_x = caret_w - avail_w;
        }
        scroll_x.clamp(0.0, (full_w - avail_w).max(0.0))
    }

    fn ensure_cursor_visible(
        &self,
        text: &str,
        text_rect: Rect,
        font: &FontMetrics,
        font_size: f32,
    ) {
        let next = self.compute_effective_scroll_x(text, text_rect, font, font_size);
        *self.scroll_x.write() = next;
    }
}

/// Sanitize pasted text for a single-line input: strips trailing CR/LF and collapses
/// internal line breaks into single spaces so invisible control characters never break layout.
pub fn sanitize_single_line_paste(raw: &str) -> String {
    let trimmed_end = raw.trim_end_matches(&['\r', '\n'][..]);
    let mut out = String::with_capacity(trimmed_end.len());
    let mut prev_cr = false;
    for ch in trimmed_end.chars() {
        match ch {
            '\r' => {
                out.push(' ');
                prev_cr = true;
            }
            '\n' => {
                if !prev_cr {
                    out.push(' ');
                }
                prev_cr = false;
            }
            '\t' => {
                out.push(' ');
                prev_cr = false;
            }
            c if c.is_control() => {
                prev_cr = false;
            }
            c => {
                out.push(c);
                prev_cr = false;
            }
        }
    }
    out
}

/// Hit-test a horizontal offset `rel_x` (relative to text start) into the nearest
/// UTF-8 grapheme boundary byte offset in `text`.
pub fn hit_test_offset(text: &str, rel_x: f32, font: &FontMetrics, font_size: f32) -> usize {
    if text.is_empty() || !rel_x.is_finite() || rel_x <= 0.0 || !font.is_finite() {
        return 0;
    }
    let mut boundaries: Vec<usize> = text.char_indices().map(|(idx, _)| idx).collect();
    boundaries.push(text.len());

    // Binary search for the first boundary whose measured X exceeds `rel_x`.
    let mut lo = 0usize;
    let mut hi = boundaries.len() - 1;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let w = font.text_width_sized(&text[..boundaries[mid]], font_size);
        if w < rel_x {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }

    if lo == 0 {
        return 0;
    }
    let right_byte = boundaries[lo];
    let left_byte = boundaries[lo - 1];
    let left_w = font.text_width_sized(&text[..left_byte], font_size);
    let right_w = font.text_width_sized(&text[..right_byte], font_size);
    if rel_x - left_w < right_w - rel_x {
        left_byte
    } else {
        right_byte
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CharClass {
    Word,
    Whitespace,
    Punctuation,
}

fn classify_char(ch: char) -> CharClass {
    if ch.is_alphanumeric() || ch == '_' {
        CharClass::Word
    } else if ch.is_whitespace() {
        CharClass::Whitespace
    } else {
        CharClass::Punctuation
    }
}

/// Return the `(start, end)` UTF-8 byte offsets of the word/token at `offset` (double-click).
pub fn word_bounds_at(text: &str, offset: usize) -> (usize, usize) {
    if text.is_empty() {
        return (0, 0);
    }
    let clamped = clamp_char_boundary(text, offset);
    let probe_idx = if clamped < text.len() {
        clamped
    } else {
        prev_char_boundary(text, text.len())
    };
    let Some(target_ch) = text[probe_idx..].chars().next() else {
        return (0, 0);
    };
    let target_class = classify_char(target_ch);

    let mut start = probe_idx;
    for (idx, ch) in text[..probe_idx].char_indices().rev() {
        if classify_char(ch) == target_class {
            start = idx;
        } else {
            break;
        }
    }

    let mut end = probe_idx + target_ch.len_utf8();
    for (rel_idx, ch) in text[end..].char_indices() {
        if classify_char(ch) == target_class {
            end = probe_idx + target_ch.len_utf8() + rel_idx + ch.len_utf8();
        } else {
            break;
        }
    }
    (start, end)
}

fn prev_word_boundary(text: &str, offset: usize) -> usize {
    let clamped = clamp_char_boundary(text, offset);
    if clamped == 0 {
        return 0;
    }
    let mut iter = text[..clamped].char_indices().rev().peekable();
    // Skip trailing whitespace
    while let Some(&(_, ch)) = iter.peek() {
        if classify_char(ch) == CharClass::Whitespace {
            iter.next();
        } else {
            break;
        }
    }
    let Some((idx, first_ch)) = iter.next() else {
        return 0;
    };
    let class = classify_char(first_ch);
    let mut start = idx;
    for (i, ch) in iter {
        if classify_char(ch) == class {
            start = i;
        } else {
            break;
        }
    }
    start
}

fn next_word_boundary(text: &str, offset: usize) -> usize {
    let clamped = clamp_char_boundary(text, offset);
    if clamped >= text.len() {
        return text.len();
    }
    let mut iter = text[clamped..].char_indices().peekable();
    // Skip leading whitespace
    while let Some(&(_, ch)) = iter.peek() {
        if classify_char(ch) == CharClass::Whitespace {
            iter.next();
        } else {
            break;
        }
    }
    let Some((rel_idx, first_ch)) = iter.next() else {
        return text.len();
    };
    let class = classify_char(first_ch);
    let mut end = clamped + rel_idx + first_ch.len_utf8();
    for (i, ch) in iter {
        if classify_char(ch) == class {
            end = clamped + i + ch.len_utf8();
        } else {
            break;
        }
    }
    end
}

fn prev_grapheme_boundary(text: &str, offset: usize) -> usize {
    prev_char_boundary(text, offset)
}

fn next_grapheme_boundary(text: &str, offset: usize) -> usize {
    let clamped = clamp_char_boundary(text, offset);
    if clamped >= text.len() {
        return text.len();
    }
    text[clamped..]
        .chars()
        .next()
        .map_or(text.len(), |c| clamped + c.len_utf8())
}

fn prev_char_boundary(text: &str, offset: usize) -> usize {
    let clamped = clamp_char_boundary(text, offset);
    text[..clamped]
        .char_indices()
        .next_back()
        .map_or(0, |(idx, _)| idx)
}

fn clamp_char_boundary(text: &str, idx: usize) -> usize {
    let mut i = idx.min(text.len());
    while i > 0 && !text.is_char_boundary(i) {
        i -= 1;
    }
    i
}

fn extract_typed_text(key: &KeyEvent) -> Option<String> {
    if let Some(ref t) = key.text {
        let filtered: String = t.chars().filter(|c| !c.is_control()).collect();
        if !filtered.is_empty() {
            return Some(filtered);
        }
    }
    match key.key {
        KeyCode::Space => Some(" ".to_string()),
        KeyCode::Char(c) if !c.is_control() => {
            if key.modifiers.shift {
                Some(c.to_uppercase().to_string())
            } else {
                Some(c.to_string())
            }
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustcode_platform::keybindings::Modifiers;
    use rustcode_platform::os_ux::InMemoryClipboardBackend;
    use rustcode_platform::render::WorkbenchThemeStyles;

    fn ctrl_mod() -> Modifiers {
        Modifiers {
            ctrl: true,
            ..Modifiers::none()
        }
    }

    fn shift_mod() -> Modifiers {
        Modifiers {
            shift: true,
            ..Modifiers::none()
        }
    }

    #[test]
    fn test_text_input_click_drag_double_triple_click_selection() {
        let font = FontMetrics::default_monospace(); // char_width = 8.0 at 14px
        let font_size = font.font_size;
        let rect = Rect::from_xywh(10.0, 10.0, 200.0, 24.0);
        let text = "ESP32-CAM sketch";
        let mut state = TextInputState::new();
        state.reset_to_end(text);

        // Single click between 'S' and 'P' (~2 chars = 16px -> rect.min_x + 16.0)
        let click = MouseEvent::new(Point::new(10.0 + 16.0, 18.0), MouseButton::Left);
        state.handle_mouse_down(text, &click, rect, &font, font_size);
        assert_eq!(state.cursor(text), 2);
        assert!(!state.has_selection(text));
        assert!(state.is_dragging());

        // Drag right to offset 9 ("ESP32-CAM")
        assert!(state.handle_mouse_move(text, Point::new(10.0 + 72.0, 18.0), rect, &font, font_size));
        assert_eq!(state.selected_text(text), "P32-CAM");
        assert!(state.handle_mouse_up());
        assert!(!state.is_dragging());

        // Double click on "ESP32" selects word "ESP32"
        let dbl = MouseEvent::new(Point::new(10.0 + 12.0, 18.0), MouseButton::Left)
            .with_click_count(2);
        state.handle_mouse_down(text, &dbl, rect, &font, font_size);
        assert_eq!(state.selected_text(text), "ESP32");

        // Double click on "CAM" selects word "CAM"
        let dbl_cam = MouseEvent::new(Point::new(10.0 + 56.0, 18.0), MouseButton::Left)
            .with_click_count(2);
        state.handle_mouse_down(text, &dbl_cam, rect, &font, font_size);
        assert_eq!(state.selected_text(text), "CAM");

        // Triple click selects entire field
        let triple = MouseEvent::new(Point::new(10.0 + 12.0, 18.0), MouseButton::Left)
            .with_click_count(3);
        state.handle_mouse_down(text, &triple, rect, &font, font_size);
        assert_eq!(state.selected_text(text), text);
    }

    #[test]
    fn test_text_input_shift_nav_replace_and_clipboard() {
        let cb = InMemoryClipboardBackend::new();
        let mut text = "ESP32-CAM".to_string();
        let mut state = TextInputState::new();
        state.reset_to_end(&text);

        // Shift+Left 3 times selects "CAM"
        for _ in 0..3 {
            let out = state.handle_key_down(
                &mut text,
                &KeyEvent::new(KeyCode::ArrowLeft, shift_mod()),
                Some(&cb),
            );
            assert!(out.consumed && !out.changed);
        }
        assert_eq!(state.selected_text(&text), "CAM");

        // Ctrl+C copies "CAM"
        let out = state.handle_key_down(
            &mut text,
            &KeyEvent::new(KeyCode::Char('c'), ctrl_mod()),
            Some(&cb),
        );
        assert!(out.consumed && !out.changed);
        assert_eq!(cb.read_text().unwrap(), "CAM");

        // Typing replaces selection
        let out = state.handle_key_down(
            &mut text,
            &KeyEvent::new(KeyCode::Char('s'), Modifiers::none()).with_text("S3".to_string()),
            Some(&cb),
        );
        assert!(out.consumed && out.changed);
        assert_eq!(text, "ESP32-S3");
        assert!(!state.has_selection(&text));

        // Shift+Home selects all to start, Ctrl+X cuts it
        state.handle_key_down(
            &mut text,
            &KeyEvent::new(KeyCode::Home, shift_mod()),
            Some(&cb),
        );
        assert_eq!(state.selected_text(&text), "ESP32-S3");
        let out = state.handle_key_down(
            &mut text,
            &KeyEvent::new(KeyCode::Char('x'), ctrl_mod()),
            Some(&cb),
        );
        assert!(out.consumed && out.changed);
        assert_eq!(text, "");
        assert_eq!(cb.read_text().unwrap(), "ESP32-S3");

        // Ctrl+V pastes back (sanitizing trailing newline)
        cb.write_text("hello_world\r\n").unwrap();
        let out = state.handle_key_down(
            &mut text,
            &KeyEvent::new(KeyCode::Char('v'), ctrl_mod()),
            Some(&cb),
        );
        assert!(out.consumed && out.changed);
        assert_eq!(text, "hello_world");

        // Ctrl+A + Backspace clears everything
        state.handle_key_down(
            &mut text,
            &KeyEvent::new(KeyCode::Char('a'), ctrl_mod()),
            Some(&cb),
        );
        assert_eq!(state.selected_text(&text), "hello_world");
        let out = state.handle_key_down(
            &mut text,
            &KeyEvent::new(KeyCode::Backspace, Modifiers::none()),
            Some(&cb),
        );
        assert!(out.consumed && out.changed);
        assert_eq!(text, "");
    }

    #[test]
    fn test_text_input_renders_selection_highlight_and_caret() {
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();
        let rect = Rect::from_xywh(10.0, 10.0, 160.0, 24.0);
        let text = "ESP32-CAM";
        let mut state = TextInputState::new();
        state.select_all(text);

        let mut scene = Scene::new();
        state.render(
            text,
            rect,
            &font,
            &TextInputRenderStyle {
                placeholder: "Search",
                font_size: font.font_size * 0.9,
                text_color: theme.widgets.input_fg,
                placeholder_color: theme.chrome.placeholder_fg,
                selection_bg: theme.editor_selection,
                selection_fg: Rgba::white(),
                caret_color: theme.editor_cursor,
                focused: true,
                caret_visible: true,
            },
            &mut scene,
        );

        assert!(scene.contains_text("ESP32-CAM"));
        // Selection highlight quad + caret quad should both be present
        assert!(scene
            .quads()
            .iter()
            .any(|q| q.background == Some(theme.editor_selection)));
        assert!(scene
            .quads()
            .iter()
            .any(|q| q.background == Some(theme.editor_cursor)));
    }
}
