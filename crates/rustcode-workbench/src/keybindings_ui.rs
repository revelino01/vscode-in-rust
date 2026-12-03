//! The Keyboard Shortcuts editor: a searchable table of commands, keys, `when` and source.
//!
//! Type to search, Up/Down to select, Enter or double click to rebind, Delete to reset.

use parking_lot::RwLock;
use rustcode_platform::render::{
    EventResult, FontMetrics, GlyphRun, InputEvent, KeyCode, KeyEvent, MouseButton, Point, Quad,
    Rect, Rgba, Scene, View, WorkbenchThemeStyles,
};

pub const KEYBINDINGS_URI: &str = "rustcode://keybindings";

const ROW_H: f32 = 22.0;
/// Title, search box and column headings above the rows.
const HEADER_H: f32 = 84.0;
/// Column headings and the fraction of the width where each column starts.
const COLUMNS: [(&str, f32); 4] = [
    ("Command", 0.0),
    ("Keybinding", 0.40),
    ("When", 0.60),
    ("Source", 0.90),
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeybindingRow {
    pub command: String,
    pub title: String,
    pub keys: String,
    pub when: String,
    pub source: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeybindingsUiAction {
    Rebind(String),
    Reset(String),
}

#[derive(Default)]
pub struct KeybindingsView {
    rows: Vec<KeybindingRow>,
    query: String,
    selected: usize,
    first_visible: usize,
    hit_rows: RwLock<Vec<(Rect, usize)>>,
    last_action: Option<KeybindingsUiAction>,
}

impl KeybindingsView {
    pub fn set_rows(&mut self, rows: Vec<KeybindingRow>) {
        self.rows = rows;
        self.selected = self.selected.min(self.filtered().len().saturating_sub(1));
    }

    pub fn take_last_action(&mut self) -> Option<KeybindingsUiAction> {
        self.last_action.take()
    }

    pub fn query(&self) -> &str {
        &self.query
    }

    /// Rows whose title, command id or keys contain the search text.
    pub fn filtered(&self) -> Vec<&KeybindingRow> {
        let needle = self.query.to_lowercase();
        self.rows
            .iter()
            .filter(|row| {
                needle.is_empty()
                    || [&row.title, &row.command, &row.keys]
                        .iter()
                        .any(|text| text.to_lowercase().contains(&needle))
            })
            .collect()
    }

    fn selected_command(&self) -> Option<String> {
        self.filtered()
            .get(self.selected)
            .map(|row| row.command.clone())
    }

    fn visible_rows(bounds: Rect) -> usize {
        (((bounds.height() - HEADER_H) / ROW_H).floor().max(1.0)) as usize
    }

    fn select(&mut self, index: usize, bounds: Rect) {
        let count = self.filtered().len();
        self.selected = index.min(count.saturating_sub(1));
        let visible = Self::visible_rows(bounds);
        if self.selected < self.first_visible {
            self.first_visible = self.selected;
        } else if self.selected >= self.first_visible + visible {
            self.first_visible = self.selected + 1 - visible;
        }
    }

    fn handle_key(&mut self, key: &KeyEvent, bounds: Rect) -> EventResult {
        if key.modifiers.ctrl || key.modifiers.alt || key.modifiers.meta {
            return EventResult::Ignored;
        }
        match key.key {
            KeyCode::ArrowUp => self.select(self.selected.saturating_sub(1), bounds),
            KeyCode::ArrowDown => self.select(self.selected + 1, bounds),
            KeyCode::Enter => {
                self.last_action = self.selected_command().map(KeybindingsUiAction::Rebind);
            }
            KeyCode::Delete => {
                self.last_action = self.selected_command().map(KeybindingsUiAction::Reset);
            }
            KeyCode::Backspace => {
                self.query.pop();
                self.select(0, bounds);
            }
            _ => {
                let Some(text) = key.text.as_deref().filter(|t| !t.chars().any(char::is_control))
                else {
                    return EventResult::Ignored;
                };
                self.query.push_str(text);
                self.select(0, bounds);
            }
        }
        EventResult::Consumed
    }
}

fn cell(scene: &mut Scene, text: &str, rect: Rect, font: &FontMetrics, color: Rgba) {
    scene.push_clip(rect);
    scene.push_finite_text(
        GlyphRun::new(
            text.to_string(),
            Point::new(rect.min_x(), rect.min_y() + 2.0),
            rect,
            color,
            font.font_size,
        )
        .with_font_metrics(font),
    );
    scene.pop_clip();
}

impl View for KeybindingsView {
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
        scene.push_clip(bounds);
        scene.push_finite_quad(Quad::new(bounds).with_background(theme.editor_background));
        let x = bounds.min_x() + 16.0;
        let width = (bounds.width() - 32.0).max(120.0);
        cell(
            scene,
            "Keyboard Shortcuts  (type to search, Enter to rebind, Delete to reset)",
            Rect::from_xywh(x, bounds.min_y() + 8.0, width, ROW_H),
            font,
            theme.editor_foreground,
        );

        let search = Rect::from_xywh(x, bounds.min_y() + 32.0, width, 24.0);
        scene.push_finite_quad(
            Quad::new(search)
                .with_background(theme.widgets.input_bg)
                .with_border(theme.widgets.input_border, 1.0),
        );
        let (search_text, search_color) = if self.query.is_empty() {
            ("Search keybindings", theme.chrome.placeholder_fg)
        } else {
            (self.query.as_str(), theme.widgets.input_fg)
        };
        cell(
            scene,
            search_text,
            Rect::from_xywh(x + 6.0, search.min_y() + 2.0, width - 12.0, 20.0),
            font,
            search_color,
        );

        let heading_y = bounds.min_y() + HEADER_H - ROW_H;
        let column = |index: usize, y: f32| {
            let start = x + COLUMNS[index].1 * width;
            let end = COLUMNS.get(index + 1).map_or(1.0, |c| c.1) * width + x;
            Rect::from_xywh(start, y, (end - start - 8.0).max(0.0), ROW_H)
        };
        for (index, (heading, _)) in COLUMNS.iter().enumerate() {
            cell(
                scene,
                heading,
                column(index, heading_y),
                font,
                theme.chrome.description_fg,
            );
        }

        let filtered = self.filtered();
        let visible = Self::visible_rows(bounds);
        let mut hits = Vec::new();
        for (index, row) in filtered
            .iter()
            .enumerate()
            .skip(self.first_visible)
            .take(visible)
        {
            let y = bounds.min_y() + HEADER_H + (index - self.first_visible) as f32 * ROW_H;
            let row_rect = Rect::from_xywh(x, y, width, ROW_H);
            if index == self.selected {
                scene.push_finite_quad(
                    Quad::new(row_rect).with_background(theme.list_active_selection_bg),
                );
            }
            let values = [
                row.title.as_str(),
                row.keys.as_str(),
                row.when.as_str(),
                row.source,
            ];
            for (column_index, value) in values.iter().enumerate() {
                cell(
                    scene,
                    value,
                    column(column_index, y),
                    font,
                    if index == self.selected {
                        theme.chrome.list_selection_fg
                    } else {
                        theme.editor_foreground
                    },
                );
            }
            hits.push((row_rect, index));
        }
        theme.push_scrollbar(
            scene,
            Rect::from_xywh(
                bounds.min_x(),
                bounds.min_y() + HEADER_H,
                bounds.width(),
                (bounds.height() - HEADER_H).max(0.0),
            ),
            filtered.len() as f32 * ROW_H,
            self.first_visible as f32 * ROW_H,
        );
        scene.pop_clip();
        *self.hit_rows.write() = hits;
    }

    fn handle_event(&mut self, event: &InputEvent, bounds: Rect) -> EventResult {
        match event {
            InputEvent::KeyDown(key) => self.handle_key(key, bounds),
            InputEvent::MouseDown(mouse)
                if mouse.button == MouseButton::Left && bounds.contains(mouse.position) =>
            {
                let hit = self
                    .hit_rows
                    .read()
                    .iter()
                    .find(|(rect, _)| rect.contains(mouse.position))
                    .map(|(_, index)| *index);
                let Some(index) = hit else {
                    return EventResult::Ignored;
                };
                self.select(index, bounds);
                if mouse.click_count >= 2 {
                    self.last_action = self.selected_command().map(KeybindingsUiAction::Rebind);
                }
                EventResult::Consumed
            }
            InputEvent::ScrollWheel(scroll)
                if bounds.contains(scroll.position) && scroll.delta_y.is_finite() =>
            {
                let last = self
                    .filtered()
                    .len()
                    .saturating_sub(Self::visible_rows(bounds));
                let step = (scroll.delta_y.abs() / ROW_H).ceil() as usize;
                self.first_visible = if scroll.delta_y < 0.0 {
                    (self.first_visible + step).min(last)
                } else {
                    self.first_visible.saturating_sub(step)
                };
                EventResult::Consumed
            }
            _ => EventResult::Ignored,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustcode_platform::keybindings::Modifiers;

    fn row(command: &str, keys: &str) -> KeybindingRow {
        KeybindingRow {
            command: command.to_string(),
            title: command.to_string(),
            keys: keys.to_string(),
            when: String::new(),
            source: "Default",
        }
    }

    #[test]
    fn test_search_filters_and_enter_rebinds_selection() {
        let mut view = KeybindingsView::default();
        view.set_rows(vec![row("alpha.run", "Ctrl+A"), row("beta.run", "Ctrl+B")]);
        let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 400.0);
        let press = |view: &mut KeybindingsView, key: KeyCode| {
            view.handle_event(
                &InputEvent::KeyDown(KeyEvent::new(key, Modifiers::none())),
                bounds,
            )
        };

        press(&mut view, KeyCode::Char('b'));
        assert_eq!(view.query(), "b");
        assert_eq!(view.filtered().len(), 1);
        press(&mut view, KeyCode::Enter);
        assert_eq!(
            view.take_last_action(),
            Some(KeybindingsUiAction::Rebind("beta.run".to_string()))
        );
        press(&mut view, KeyCode::Delete);
        assert_eq!(
            view.take_last_action(),
            Some(KeybindingsUiAction::Reset("beta.run".to_string()))
        );

        let mut scene = Scene::new();
        view.render(
            bounds,
            &WorkbenchThemeStyles::dark_default(),
            &FontMetrics::default_ui(),
            &mut scene,
        );
        assert!(scene.contains_text("beta.run"));
        assert!(!scene.contains_text("alpha.run"));
    }
}
