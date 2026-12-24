//! Quick Input, Command Palette with fuzzy search, scrollable results, dynamic prefix switching,
//! match highlighting, separators, item buttons, multi-step indicators, and `TextInputState` input.

use crate::search::engine::{parse_nucleo_pattern, score_nucleo_match};
use crate::text_input::{TextInputRenderStyle, TextInputState};
use nucleo_matcher::{Config, Matcher as NucleoMatcher};
use parking_lot::RwLock;
use rustcode_platform::os_ux::{ClipboardBackend, InMemoryClipboardBackend};
use rustcode_platform::render::{
    measure_label_width, push_label_glyph_runs, render_ime_preedit, EventResult, FileIcons,
    FontMetrics, GlyphRun, ImeComposition, InputEvent, KeyCode, MouseButton, Point, Quad, Rect,
    Rgba, Scene, Shadow, View, WorkbenchThemeStyles,
};
use rustcode_platform::Localizer;
use serde::{Deserialize, Serialize};
use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::Arc;

/// Mirrors VS Code's `QuickPickItemKind` (`Default = 0`, `Separator = -1`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum QuickPickItemKind {
    #[default]
    Default,
    Separator,
}

/// Interactive per-item action button rendered on the right edge of a QuickPick row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuickInputButton {
    pub id: String,
    pub icon: String,
    pub tooltip: String,
}

impl QuickInputButton {
    pub fn new(
        id: impl Into<String>,
        icon: impl Into<String>,
        tooltip: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            icon: icon.into(),
            tooltip: tooltip.into(),
        }
    }
}

/// Multi-step QuickInput header state (`Step X of Y` + Back button).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuickInputStepIndicator {
    pub step: usize,
    pub total_steps: usize,
    pub can_go_back: bool,
    pub title: Option<String>,
}

/// Extended QuickInput interaction actions (kept separate from [`PaletteAction`] for full API compatibility).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QuickInputAuxAction {
    ItemButtonClicked {
        item_index: usize,
        command_id: String,
        button_id: String,
    },
    StepBack,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PaletteItemKind {
    Command,
    File,
    WorkspaceSymbol,
    DocumentSymbol,
    Line,
    Separator,
    HelpPrefix,
    OpenEditor,
    Extension,
    Terminal,
    Task,
    DebugConfig,
    View,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuickInputMode {
    Command,
    File,
    WorkspaceSymbol,
    DocumentSymbol,
    DocumentSymbolByKind,
    Line,
    Help,
    OpenEditors,
    Extensions,
    Terminals,
    Tasks,
    Debug,
    Views,
}

/// Built-in QuickOpen prefix catalog entries shown in `?` / `help ` mode.
pub const QUICK_OPEN_HELP_PREFIXES: &[(&str, &str)] = &[
    (">", "Show and Run Commands"),
    (":", "Go to Line/Column"),
    ("@", "Go to Symbol in Editor"),
    ("@:", "Go to Symbol in Editor by Category"),
    ("#", "Go to Symbol in Workspace"),
    ("edt ", "Show All Open Editors"),
    ("ext ", "Manage Extensions"),
    ("term ", "Switch Active Terminal"),
    ("task ", "Run Task"),
    ("debug ", "Start Debugging"),
    ("view ", "Open View"),
    ("help ", "Show Quick Access Help"),
];

/// Detect the active [`QuickInputMode`], canonical prefix prompt, and inner search query.
pub fn detect_quick_input_prefix(query: &str) -> (QuickInputMode, &'static str, &str) {
    if let Some(rest) = query.strip_prefix(">") {
        return (QuickInputMode::Command, ">", rest.trim());
    }
    if let Some(rest) = query.strip_prefix("@:") {
        return (QuickInputMode::DocumentSymbolByKind, "@:", rest.trim());
    }
    if let Some(rest) = query.strip_prefix('@') {
        return (QuickInputMode::DocumentSymbol, "@", rest.trim());
    }
    if let Some(rest) = query.strip_prefix('#') {
        return (QuickInputMode::WorkspaceSymbol, "#", rest.trim());
    }
    if let Some(rest) = query.strip_prefix(':') {
        return (QuickInputMode::Line, ":", rest.trim());
    }
    if let Some(rest) = query.strip_prefix('?') {
        return (QuickInputMode::Help, "?", rest.trim());
    }
    let lower = query.to_ascii_lowercase();
    if lower.starts_with("edt ") {
        return (QuickInputMode::OpenEditors, "edt ", query[4..].trim());
    }
    if lower.starts_with("ext ") {
        return (QuickInputMode::Extensions, "ext ", query[4..].trim());
    }
    if lower.starts_with("term ") {
        return (QuickInputMode::Terminals, "term ", query[5..].trim());
    }
    if lower.starts_with("task ") {
        return (QuickInputMode::Tasks, "task ", query[5..].trim());
    }
    if lower.starts_with("debug ") {
        return (QuickInputMode::Debug, "debug ", query[6..].trim());
    }
    if lower.starts_with("view ") {
        return (QuickInputMode::Views, "view ", query[5..].trim());
    }
    if lower.starts_with("help ") {
        return (QuickInputMode::Help, "help ", query[5..].trim());
    }
    (QuickInputMode::File, "", query.trim())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GotoLineParseResult {
    Empty,
    Valid {
        line_1based: usize,
        column_1based: Option<usize>,
    },
    Invalid,
}

pub fn parse_goto_line_query(query: &str) -> GotoLineParseResult {
    let stripped = query.strip_prefix(':').unwrap_or(query).trim();
    if stripped.is_empty() {
        return GotoLineParseResult::Empty;
    }
    let mut parts = stripped.split(':');
    let Some(line_str) = parts.next() else {
        return GotoLineParseResult::Empty;
    };
    let col_str_opt = parts.next();
    if parts.next().is_some() {
        return GotoLineParseResult::Invalid;
    }

    let parse_digits_saturating = |s: &str| -> Option<usize> {
        let trimmed = s.trim();
        if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        Some(trimmed.parse::<usize>().unwrap_or(usize::MAX))
    };

    let Some(line_1based) = parse_digits_saturating(line_str) else {
        return GotoLineParseResult::Invalid;
    };

    let column_1based = match col_str_opt {
        None => None,
        Some(col_s) if col_s.trim().is_empty() => None,
        Some(col_s) => match parse_digits_saturating(col_s) {
            Some(c) => Some(c),
            None => return GotoLineParseResult::Invalid,
        },
    };

    GotoLineParseResult::Valid {
        line_1based,
        column_1based,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaletteItem {
    pub command_id: String,
    pub label: String,
    pub category: Option<String>,
    pub keybinding: Option<String>,
    #[serde(default)]
    pub path: Option<PathBuf>,
    #[serde(default)]
    pub line: Option<usize>,
    #[serde(default)]
    pub column: Option<usize>,
    #[serde(default = "default_item_kind")]
    pub item_kind: PaletteItemKind,
}

fn default_item_kind() -> PaletteItemKind {
    PaletteItemKind::Command
}

impl Default for PaletteItem {
    fn default() -> Self {
        Self {
            command_id: String::new(),
            label: String::new(),
            category: None,
            keybinding: None,
            path: None,
            line: None,
            column: None,
            item_kind: PaletteItemKind::Command,
        }
    }
}

impl PaletteItem {
    pub fn command(
        command_id: impl Into<String>,
        label: impl Into<String>,
        category: Option<String>,
        keybinding: Option<String>,
    ) -> Self {
        Self {
            command_id: command_id.into(),
            label: label.into(),
            category,
            keybinding,
            path: None,
            line: None,
            column: None,
            item_kind: PaletteItemKind::Command,
        }
    }

    pub fn file(path: PathBuf, relative_label: impl Into<String>) -> Self {
        let file_name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "file".to_string());
        Self {
            command_id: format!("file:{}", path.to_string_lossy()),
            label: file_name,
            category: Some(relative_label.into()),
            keybinding: None,
            path: Some(path),
            line: None,
            column: None,
            item_kind: PaletteItemKind::File,
        }
    }

    pub fn symbol(
        name: impl Into<String>,
        container: Option<String>,
        path: PathBuf,
        line: usize,
        column: usize,
    ) -> Self {
        let name_str = name.into();
        let cat = match container {
            Some(c) => format!("{} ({}:{})", c, path.to_string_lossy(), line),
            None => format!("{}:{}", path.to_string_lossy(), line),
        };
        Self {
            command_id: format!("symbol:{}:{}:{}", path.to_string_lossy(), line, column),
            label: name_str,
            category: Some(cat),
            keybinding: None,
            path: Some(path),
            line: Some(line),
            column: Some(column),
            item_kind: PaletteItemKind::WorkspaceSymbol,
        }
    }

    pub fn document_symbol(
        name: impl Into<String>,
        container: Option<String>,
        line_1based: usize,
        column_1based: usize,
    ) -> Self {
        let name_str = name.into();
        let cat = match container {
            Some(c) if !c.is_empty() => format!("{} (Line {})", c, line_1based),
            _ => format!("Line {}", line_1based),
        };
        Self {
            command_id: format!("doc_symbol:{}:{}:{}", name_str, line_1based, column_1based),
            label: name_str,
            category: Some(cat),
            keybinding: None,
            path: None,
            line: Some(line_1based),
            column: Some(column_1based),
            item_kind: PaletteItemKind::DocumentSymbol,
        }
    }

    pub fn separator(label: impl Into<String>) -> Self {
        let lbl = label.into();
        Self {
            command_id: format!("separator:{lbl}"),
            label: lbl,
            category: None,
            keybinding: None,
            path: None,
            line: None,
            column: None,
            item_kind: PaletteItemKind::Separator,
        }
    }

    pub fn help_prefix(prefix: impl Into<String>, description: impl Into<String>) -> Self {
        let pref = prefix.into();
        Self {
            command_id: format!("prefix:{pref}"),
            label: pref,
            category: Some(description.into()),
            keybinding: None,
            path: None,
            line: None,
            column: None,
            item_kind: PaletteItemKind::HelpPrefix,
        }
    }

    pub fn open_editor(path: PathBuf, relative_label: impl Into<String>) -> Self {
        let file_name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "editor".to_string());
        Self {
            command_id: format!("edt:{}", path.to_string_lossy()),
            label: file_name,
            category: Some(relative_label.into()),
            keybinding: None,
            path: Some(path),
            line: None,
            column: None,
            item_kind: PaletteItemKind::OpenEditor,
        }
    }

    pub fn extension(
        ext_id: impl Into<String>,
        label: impl Into<String>,
        detail: Option<String>,
    ) -> Self {
        Self {
            command_id: ext_id.into(),
            label: label.into(),
            category: detail,
            keybinding: None,
            path: None,
            line: None,
            column: None,
            item_kind: PaletteItemKind::Extension,
        }
    }

    pub fn terminal(id: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            command_id: id.into(),
            label: label.into(),
            category: Some("Terminal".to_string()),
            keybinding: None,
            path: None,
            line: None,
            column: None,
            item_kind: PaletteItemKind::Terminal,
        }
    }

    pub fn task(
        task_id: impl Into<String>,
        label: impl Into<String>,
        group: Option<String>,
    ) -> Self {
        Self {
            command_id: task_id.into(),
            label: label.into(),
            category: group.or_else(|| Some("Task".to_string())),
            keybinding: None,
            path: None,
            line: None,
            column: None,
            item_kind: PaletteItemKind::Task,
        }
    }

    pub fn debug_config(id: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            command_id: id.into(),
            label: label.into(),
            category: Some("Debug".to_string()),
            keybinding: None,
            path: None,
            line: None,
            column: None,
            item_kind: PaletteItemKind::DebugConfig,
        }
    }

    pub fn view(view_id: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            command_id: view_id.into(),
            label: label.into(),
            category: Some("View".to_string()),
            keybinding: None,
            path: None,
            line: None,
            column: None,
            item_kind: PaletteItemKind::View,
        }
    }

    pub fn is_separator(&self) -> bool {
        self.item_kind == PaletteItemKind::Separator
    }

    pub fn quick_pick_kind(&self) -> QuickPickItemKind {
        if self.is_separator() {
            QuickPickItemKind::Separator
        } else {
            QuickPickItemKind::Default
        }
    }

    pub fn display_text(&self) -> String {
        if self.item_kind == PaletteItemKind::HelpPrefix {
            match &self.category {
                Some(desc) => format!("{}  {}", self.label, desc),
                None => self.label.clone(),
            }
        } else {
            match &self.category {
                Some(cat) if !cat.is_empty() => format!("{cat}: {}", self.label),
                _ => self.label.clone(),
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct CommandPalette {
    pub items: Vec<PaletteItem>,
    pub query: String,
    pub filtered: Vec<usize>,
    pub selected_index: usize,
    pub scroll_offset: usize,
    pub mode: QuickInputMode,
    /// Per-result matched character indices (into `item.display_text()`), parallel to `results()`.
    pub match_indices: Vec<Vec<usize>>,
    /// Per-item action buttons keyed by `PaletteItem::command_id`.
    pub item_buttons: HashMap<String, Vec<QuickInputButton>>,
    /// Optional multi-step indicator (`Step X of Y` + Back button).
    pub step_indicator: Option<QuickInputStepIndicator>,
    /// Synthesized result rows used for dynamic views (`?`/`help ` prefix list and `@:` grouped symbols).
    dynamic_items: Vec<PaletteItem>,
    using_dynamic_items: bool,
    /// Command ids run from the palette, most recent first.
    recent_commands: Vec<String>,
}

impl Default for CommandPalette {
    fn default() -> Self {
        Self::new()
    }
}

impl CommandPalette {
    pub fn new() -> Self {
        Self {
            items: Vec::new(),
            query: String::new(),
            filtered: Vec::new(),
            selected_index: 0,
            scroll_offset: 0,
            mode: QuickInputMode::Command,
            match_indices: Vec::new(),
            item_buttons: HashMap::new(),
            step_indicator: None,
            dynamic_items: Vec::new(),
            using_dynamic_items: false,
            recent_commands: Vec::new(),
        }
    }

    pub fn set_items(&mut self, items: Vec<PaletteItem>) {
        self.items = items;
        self.refilter();
    }

    pub fn set_item_buttons(&mut self, command_id: impl Into<String>, buttons: Vec<QuickInputButton>) {
        let key = command_id.into();
        if buttons.is_empty() {
            self.item_buttons.remove(&key);
        } else {
            self.item_buttons.insert(key, buttons);
        }
    }

    pub fn buttons_for_item(&self, item: &PaletteItem) -> &[QuickInputButton] {
        self.item_buttons
            .get(&item.command_id)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    pub fn set_step_indicator(
        &mut self,
        step: usize,
        total_steps: usize,
        can_go_back: bool,
        title: Option<String>,
    ) {
        self.step_indicator = Some(QuickInputStepIndicator {
            step,
            total_steps: total_steps.max(1),
            can_go_back,
            title,
        });
    }

    pub fn clear_step_indicator(&mut self) {
        self.step_indicator = None;
    }

    pub fn set_query(&mut self, query: &str) {
        self.query = query.to_string();
        self.refilter();
    }

    pub fn open_mode(&mut self, mode: QuickInputMode) {
        self.mode = mode;
        self.query = match mode {
            QuickInputMode::Command => ">".to_string(),
            QuickInputMode::WorkspaceSymbol => "#".to_string(),
            QuickInputMode::DocumentSymbol => "@".to_string(),
            QuickInputMode::DocumentSymbolByKind => "@:".to_string(),
            QuickInputMode::Line => ":".to_string(),
            QuickInputMode::Help => "?".to_string(),
            QuickInputMode::OpenEditors => "edt ".to_string(),
            QuickInputMode::Extensions => "ext ".to_string(),
            QuickInputMode::Terminals => "term ".to_string(),
            QuickInputMode::Tasks => "task ".to_string(),
            QuickInputMode::Debug => "debug ".to_string(),
            QuickInputMode::Views => "view ".to_string(),
            QuickInputMode::File => String::new(),
        };
        self.refilter();
    }

    pub fn results(&self) -> Vec<&PaletteItem> {
        if self.using_dynamic_items {
            self.dynamic_items.iter().collect()
        } else {
            self.filtered.iter().map(|&idx| &self.items[idx]).collect()
        }
    }

    pub fn result_count(&self) -> usize {
        if self.using_dynamic_items {
            self.dynamic_items.len()
        } else {
            self.filtered.len()
        }
    }

    fn item_at_result_pos(&self, pos: usize) -> Option<&PaletteItem> {
        if self.using_dynamic_items {
            self.dynamic_items.get(pos)
        } else {
            self.filtered.get(pos).and_then(|&idx| self.items.get(idx))
        }
    }

    pub fn match_indices_for(&self, result_pos: usize) -> &[usize] {
        self.match_indices
            .get(result_pos)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    pub fn selected_item(&self) -> Option<&PaletteItem> {
        self.item_at_result_pos(self.selected_index)
            .filter(|i| !i.is_separator())
    }

    fn first_selectable_index(&self) -> usize {
        let len = self.result_count();
        for i in 0..len {
            if self.item_at_result_pos(i).is_some_and(|it| !it.is_separator()) {
                return i;
            }
        }
        0
    }

    pub fn ensure_selected_visible(&mut self, max_visible: usize) {
        let len = self.result_count();
        if len == 0 || max_visible == 0 {
            self.scroll_offset = 0;
            return;
        }
        let max_scroll = len.saturating_sub(max_visible);
        self.scroll_offset = self.scroll_offset.min(max_scroll);
        if self.selected_index < self.scroll_offset {
            self.scroll_offset = self.selected_index;
        } else if self.selected_index >= self.scroll_offset + max_visible {
            self.scroll_offset = (self.selected_index + 1)
                .saturating_sub(max_visible)
                .min(max_scroll);
        }
    }

    pub fn scroll_by(&mut self, delta_rows: isize, max_visible: usize) {
        let len = self.result_count();
        let max_scroll = len.saturating_sub(max_visible.max(1));
        if delta_rows >= 0 {
            self.scroll_offset = self
                .scroll_offset
                .saturating_add(delta_rows as usize)
                .min(max_scroll);
        } else {
            self.scroll_offset = self
                .scroll_offset
                .saturating_sub(delta_rows.unsigned_abs());
        }
    }

    pub fn select_next(&mut self) {
        let len = self.result_count();
        if len == 0 {
            return;
        }
        for step in 1..=len {
            let candidate = (self.selected_index + step) % len;
            if self
                .item_at_result_pos(candidate)
                .is_some_and(|it| !it.is_separator())
            {
                self.selected_index = candidate;
                return;
            }
        }
    }

    pub fn select_prev(&mut self) {
        let len = self.result_count();
        if len == 0 {
            return;
        }
        for step in 1..=len {
            let candidate = (self.selected_index + len - (step % len)) % len;
            if self
                .item_at_result_pos(candidate)
                .is_some_and(|it| !it.is_separator())
            {
                self.selected_index = candidate;
                return;
            }
        }
    }

    pub fn select_page(&mut self, forward: bool, page_size: usize) {
        let len = self.result_count();
        if len == 0 {
            return;
        }
        let step = page_size.max(1);
        let mut target = if forward {
            (self.selected_index + step).min(len - 1)
        } else {
            self.selected_index.saturating_sub(step)
        };
        if self
            .item_at_result_pos(target)
            .is_some_and(PaletteItem::is_separator)
        {
            if forward {
                while target + 1 < len
                    && self
                        .item_at_result_pos(target)
                        .is_some_and(PaletteItem::is_separator)
                {
                    target += 1;
                }
            } else {
                while target > 0
                    && self
                        .item_at_result_pos(target)
                        .is_some_and(PaletteItem::is_separator)
                {
                    target -= 1;
                }
            }
        }
        if self
            .item_at_result_pos(target)
            .is_some_and(|it| !it.is_separator())
        {
            self.selected_index = target;
            self.ensure_selected_visible(step);
        }
    }

    pub fn line_prompt_text(&self) -> String {
        match parse_goto_line_query(&self.query) {
            GotoLineParseResult::Empty => {
                "Go to Line: Type a line number (e.g. :line or :line:column)".to_string()
            }
            GotoLineParseResult::Valid {
                line_1based,
                column_1based,
            } => match column_1based {
                Some(col) => format!("Go to Line {}, Column {}", line_1based.max(1), col.max(1)),
                None => format!("Go to Line {}", line_1based.max(1)),
            },
            GotoLineParseResult::Invalid => {
                "Invalid line number — enter a positive line number (e.g. :10 or :10:5)"
                    .to_string()
            }
        }
    }

    pub fn refilter(&mut self) {
        let (detected_mode, _, target_query) = detect_quick_input_prefix(&self.query);

        self.mode = detected_mode;
        self.filtered.clear();
        self.dynamic_items.clear();
        self.match_indices.clear();
        self.using_dynamic_items = false;
        self.scroll_offset = 0;

        // 1. Help mode (`?` or `help `): show interactive prefix guide
        if detected_mode == QuickInputMode::Help {
            self.using_dynamic_items = true;
            let all_help: Vec<PaletteItem> = QUICK_OPEN_HELP_PREFIXES
                .iter()
                .map(|(prefix, desc)| PaletteItem::help_prefix(*prefix, *desc))
                .collect();
            if target_query.is_empty() {
                self.match_indices = vec![Vec::new(); all_help.len()];
                self.dynamic_items = all_help;
            } else {
                let mut matcher = NucleoMatcher::new(Config::DEFAULT);
                let pattern = parse_nucleo_pattern(target_query);
                let mut char_buf = Vec::new();
                let mut indices = Vec::new();
                let mut scored: Vec<(u32, usize, PaletteItem, Vec<usize>)> = Vec::new();
                for (idx, item) in all_help.into_iter().enumerate() {
                    let display = item.display_text();
                    if let Some(score) = score_nucleo_match(
                        &pattern,
                        target_query,
                        &display,
                        &mut matcher,
                        &mut char_buf,
                        &mut indices,
                    ) {
                        let matched_chars: Vec<usize> =
                            indices.iter().map(|&i| i as usize).collect();
                        scored.push((score, idx, item, matched_chars));
                    }
                }
                scored.sort_by(|a, b| Reverse(a.0).cmp(&Reverse(b.0)).then_with(|| a.1.cmp(&b.1)));
                for (_, _, item, m_idx) in scored {
                    self.dynamic_items.push(item);
                    self.match_indices.push(m_idx);
                }
            }
            self.selected_index = self.first_selectable_index();
            return;
        }

        let has_files = self.items.iter().any(|i| i.item_kind == PaletteItemKind::File);
        let matching_indices: Vec<usize> = self
            .items
            .iter()
            .enumerate()
            .filter_map(|(idx, item)| {
                if item.is_separator() {
                    // Preserve explicit separators when query is empty (unless in symbol-by-kind mode)
                    return (target_query.is_empty()
                        && detected_mode != QuickInputMode::DocumentSymbolByKind
                        && detected_mode != QuickInputMode::Line)
                        .then_some(idx);
                }
                let kind_matches = match detected_mode {
                    QuickInputMode::Command => item.item_kind == PaletteItemKind::Command,
                    QuickInputMode::WorkspaceSymbol => {
                        item.item_kind == PaletteItemKind::WorkspaceSymbol
                    }
                    QuickInputMode::DocumentSymbol | QuickInputMode::DocumentSymbolByKind => {
                        item.item_kind == PaletteItemKind::DocumentSymbol
                    }
                    QuickInputMode::Line => item.item_kind == PaletteItemKind::Line,
                    QuickInputMode::OpenEditors => item.item_kind == PaletteItemKind::OpenEditor,
                    QuickInputMode::Extensions => item.item_kind == PaletteItemKind::Extension,
                    QuickInputMode::Terminals => item.item_kind == PaletteItemKind::Terminal,
                    QuickInputMode::Tasks => item.item_kind == PaletteItemKind::Task,
                    QuickInputMode::Debug => item.item_kind == PaletteItemKind::DebugConfig,
                    QuickInputMode::Views => item.item_kind == PaletteItemKind::View,
                    QuickInputMode::Help => false,
                    QuickInputMode::File => {
                        if has_files {
                            item.item_kind == PaletteItemKind::File
                        } else {
                            // Fallback for command-only tests; never leak document/workspace symbols
                            item.item_kind == PaletteItemKind::Command
                        }
                    }
                };
                kind_matches.then_some(idx)
            })
            .collect();

        // Filter & rank with nucleo-matcher and record exact match_indices into `display_text()`.
        let mut ranked_pairs: Vec<(usize, Vec<usize>)> = Vec::new();
        if target_query.is_empty() {
            for idx in matching_indices {
                ranked_pairs.push((idx, Vec::new()));
            }
        } else {
            let config = if matches!(
                detected_mode,
                QuickInputMode::File | QuickInputMode::OpenEditors
            ) {
                Config::DEFAULT.match_paths()
            } else {
                Config::DEFAULT
            };
            let mut matcher = NucleoMatcher::new(config);
            let pattern = parse_nucleo_pattern(target_query);
            let mut char_buf = Vec::new();
            let mut label_indices = Vec::new();
            let mut full_indices = Vec::new();
            let mut scored: Vec<(u32, usize, Vec<usize>)> = Vec::new();

            for idx in matching_indices {
                let item = &self.items[idx];
                if item.is_separator() {
                    continue;
                }
                let label_score = score_nucleo_match(
                    &pattern,
                    target_query,
                    &item.label,
                    &mut matcher,
                    &mut char_buf,
                    &mut label_indices,
                );
                let label_hits: Vec<usize> = label_indices.iter().map(|&i| i as usize).collect();

                let cat_score = item.category.as_ref().and_then(|cat| {
                    let full_text = format!("{cat}: {}", item.label);
                    score_nucleo_match(
                        &pattern,
                        target_query,
                        &full_text,
                        &mut matcher,
                        &mut char_buf,
                        &mut full_indices,
                    )
                });
                let full_hits: Vec<usize> = full_indices.iter().map(|&i| i as usize).collect();

                let label_offset_in_display = item
                    .category
                    .as_ref()
                    .filter(|c| !c.is_empty())
                    .map_or(0, |cat| cat.chars().count() + 2);

                let (combined, chosen_hits) = match (label_score, cat_score) {
                    (Some(ls), Some(cs)) => {
                        let boosted = ls.saturating_add(16);
                        if boosted >= cs {
                            (
                                Some(boosted),
                                label_hits
                                    .into_iter()
                                    .map(|i| i + label_offset_in_display)
                                    .collect(),
                            )
                        } else {
                            (Some(cs), full_hits)
                        }
                    }
                    (Some(ls), None) => (
                        Some(ls.saturating_add(16)),
                        label_hits
                            .into_iter()
                            .map(|i| i + label_offset_in_display)
                            .collect(),
                    ),
                    (None, Some(cs)) => (Some(cs), full_hits),
                    (None, None) => (None, Vec::new()),
                };

                // Commands use VS Code's word filter so scattered letters don't match; nucleo
                // still orders the commands that pass it.
                let (combined, chosen_hits) = if item.item_kind == PaletteItemKind::Command {
                    match command_word_filter(target_query, &item.display_text()) {
                        Some(hits) => (Some(combined.unwrap_or(0)), hits),
                        None => (None, Vec::new()),
                    }
                } else {
                    (combined, chosen_hits)
                };

                if let Some(score) = combined {
                    scored.push((score, idx, chosen_hits));
                }
            }

            scored.sort_by(|a, b| Reverse(a.0).cmp(&Reverse(b.0)).then_with(|| a.1.cmp(&b.1)));
            for (_, idx, hits) in scored {
                ranked_pairs.push((idx, hits));
            }
        }

        // 2. `@:` Document Symbols grouped by kind/category with non-selectable Separator rows
        if detected_mode == QuickInputMode::DocumentSymbolByKind {
            self.using_dynamic_items = true;
            let mut groups: BTreeMap<String, Vec<(PaletteItem, Vec<usize>)>> = BTreeMap::new();
            for (idx, hits) in ranked_pairs {
                let item = self.items[idx].clone();
                let group_name = infer_symbol_group_name(&item);
                groups.entry(group_name).or_default().push((item, hits));
            }
            for (group_label, entries) in groups {
                self.dynamic_items.push(PaletteItem::separator(format!(
                    "{group_label} ({})",
                    entries.len()
                )));
                self.match_indices.push(Vec::new());
                for (item, hits) in entries {
                    self.dynamic_items.push(item);
                    self.match_indices.push(hits);
                }
            }
            self.selected_index = self.first_selectable_index();
            return;
        }

        if detected_mode == QuickInputMode::Command && target_query.is_empty() {
            // Before anything is typed, VS Code lists the commands by name.
            ranked_pairs.sort_by_cached_key(|(idx, _)| {
                let item = &self.items[*idx];
                (item.item_kind != PaletteItemKind::Command, item.display_text().to_lowercase())
            });
        }

        if detected_mode == QuickInputMode::Command && !self.recent_commands.is_empty() {
            let recent_rank = |item: &PaletteItem| {
                (item.item_kind == PaletteItemKind::Command)
                    .then(|| self.recent_commands.iter().position(|id| id == &item.command_id))
                    .flatten()
            };
            let mut recent: Vec<(usize, usize, Vec<usize>)> = Vec::new();
            let mut other: Vec<(usize, Vec<usize>)> = Vec::new();
            for (idx, hits) in ranked_pairs.drain(..) {
                let item = &self.items[idx];
                if item.is_separator() {
                    continue;
                }
                match recent_rank(item) {
                    Some(rank) => recent.push((rank, idx, hits)),
                    None => other.push((idx, hits)),
                }
            }
            if !recent.is_empty() {
                recent.sort_by_key(|(rank, _, _)| *rank);
                self.using_dynamic_items = true;
                self.dynamic_items.push(PaletteItem::separator("recently used"));
                self.match_indices.push(Vec::new());
                for (_, idx, hits) in recent {
                    self.dynamic_items.push(self.items[idx].clone());
                    self.match_indices.push(hits);
                }
                if !other.is_empty() {
                    self.dynamic_items.push(PaletteItem::separator("other commands"));
                    self.match_indices.push(Vec::new());
                }
                for (idx, hits) in other {
                    self.dynamic_items.push(self.items[idx].clone());
                    self.match_indices.push(hits);
                }
                self.selected_index = self.first_selectable_index();
                return;
            }
            ranked_pairs = other;
        }

        for (idx, hits) in ranked_pairs {
            self.filtered.push(idx);
            self.match_indices.push(hits);
        }
        self.selected_index = self.first_selectable_index();
    }

    /// Command ids run from the palette, most recent first, shown under "recently used".
    pub fn set_recent_commands(&mut self, command_ids: Vec<String>) {
        self.recent_commands = command_ids;
        self.refilter();
    }
}

/// Characters VS Code's `filters.ts` treats as word separators in command labels.
fn is_command_word_separator(c: char) -> bool {
    c.is_whitespace() || "()[]{}<>`'\"-/;:,.?!_".contains(c)
}

fn fold_char(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

/// Start of the next word at or after `start`: a separator, or the character after one.
fn next_command_word(target: &[char], start: usize) -> usize {
    (start..target.len())
        .find(|&i| {
            is_command_word_separator(target[i])
                || (i > 0 && is_command_word_separator(target[i - 1]))
        })
        .unwrap_or(target.len())
}

fn command_words_from(word: &[char], target: &[char], i: usize, j: usize) -> Option<Vec<usize>> {
    if i == word.len() {
        return Some(Vec::new());
    }
    if j >= target.len() {
        return None;
    }
    let (a, b) = (word[i], target[j]);
    let chars_match = a == b || (is_command_word_separator(a) && is_command_word_separator(b));
    if !chars_match {
        return None;
    }
    let mut next = j + 1;
    let mut rest = command_words_from(word, target, i + 1, next);
    while rest.is_none() {
        next = next_command_word(target, next);
        if next >= target.len() {
            break;
        }
        rest = command_words_from(word, target, i + 1, next);
        next += 1;
    }
    rest.map(|mut hits| {
        hits.insert(0, j);
        hits
    })
}

/// VS Code's command palette filter: `or(matchesPrefix, matchesWords, matchesContiguousSubString)`.
///
/// Each query character must continue the current word or start a later word, so `server` does
/// not match "Accessible Diff Viewer: Go to Previous Difference". Returns the matched character
/// indices into `target` for highlighting.
pub fn command_word_filter(query: &str, target: &str) -> Option<Vec<usize>> {
    let word: Vec<char> = query.trim().chars().map(fold_char).collect();
    if word.is_empty() {
        return Some(Vec::new());
    }
    let target: Vec<char> = target.chars().map(fold_char).collect();
    if word.len() > target.len() {
        return None;
    }
    let contiguous_at = |start: usize| target[start..].starts_with(&word);
    if contiguous_at(0) {
        return Some((0..word.len()).collect());
    }
    if word.len() <= 64 {
        let mut start = 0;
        while start < target.len() {
            if let Some(hits) = command_words_from(&word, &target, 0, start) {
                return Some(hits);
            }
            start = next_command_word(&target, start + 1);
        }
    }
    (1..=target.len() - word.len())
        .find(|&start| contiguous_at(start))
        .map(|start| (start..start + word.len()).collect())
}

fn infer_symbol_group_name(item: &PaletteItem) -> String {
    if let Some(cat) = item.category.as_deref() {
        let base = cat.split(" (Line ").next().unwrap_or(cat).trim();
        if !base.is_empty() && !base.starts_with("Line ") {
            return base.to_string();
        }
    }
    "Symbols".to_string()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PaletteAction {
    Execute(String),
    OpenFile {
        path: PathBuf,
        line: Option<usize>,
        column: Option<usize>,
    },
    JumpToLine {
        line: usize,
        column: Option<usize>,
    },
    Close,
}

pub struct CommandPaletteView {
    pub model: CommandPalette,
    pub last_action: Option<PaletteAction>,
    pub last_aux_action: Option<QuickInputAuxAction>,
    pub localizer: Localizer,
    pub ime_composition: Option<ImeComposition>,
    pub ime_enabled: bool,
    pub file_icons: FileIcons,
    pub input_state: TextInputState,
    clipboard: Arc<dyn ClipboardBackend>,
    hovered_row: Option<usize>,
    hovered_button: Option<(usize, String)>,
    back_button_rect: RwLock<Option<Rect>>,
    item_button_rects: RwLock<Vec<(usize, String, String, Rect)>>,
    last_max_visible: RwLock<usize>,
    last_font: RwLock<FontMetrics>,
}

impl Default for CommandPaletteView {
    fn default() -> Self {
        Self::new(CommandPalette::new())
    }
}

/// Render `text` splitting matched char indices into bold accent-colored spans (UTF-8 safe).
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_highlighted_text(
    scene: &mut Scene,
    text: &str,
    match_indices: &[usize],
    origin: Point,
    clip_rect: Rect,
    font: &FontMetrics,
    font_size: f32,
    normal_color: Rgba,
    highlight_color: Rgba,
) {
    if !clip_rect.is_finite_positive() || text.is_empty() {
        return;
    }
    if match_indices.is_empty() || text.contains("$(") {
        let _ = push_label_glyph_runs(
            scene,
            text,
            origin,
            clip_rect,
            font,
            font_size,
            normal_color,
            false,
            false,
            false,
        );
        return;
    }

    let mut cur_x = origin.x;
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        let is_hit = match_indices.binary_search(&i).is_ok()
            || match_indices.contains(&i);
        let start = i;
        while i < chars.len()
            && (match_indices.binary_search(&i).is_ok() || match_indices.contains(&i)) == is_hit
        {
            i += 1;
        }
        let seg: String = chars[start..i].iter().collect();
        let seg_w = font.text_width_sized(&seg, font_size);
        let avail = (clip_rect.max_x() - cur_x).max(0.0);
        if avail <= 0.0 {
            break;
        }
        let run_rect = Rect::from_xywh(
            cur_x,
            origin.y,
            seg_w.min(avail),
            clip_rect.height().max(font.line_height),
        )
        .clamp_to_bounds(clip_rect);
        if run_rect.width() > 0.0 && run_rect.height() > 0.0 {
            scene.push_finite_text(
                GlyphRun::new(
                    seg,
                    Point::new(cur_x, origin.y),
                    run_rect,
                    if is_hit { highlight_color } else { normal_color },
                    font_size,
                )
                .with_font_metrics(font)
                .with_style(is_hit, false, false),
            );
        }
        cur_x += seg_w;
    }
}

impl CommandPaletteView {
    const ROW_HEIGHT: f32 = 28.0;
    const INPUT_HEIGHT: f32 = 36.0;
    const STEP_HEADER_HEIGHT: f32 = 26.0;

    pub fn new(model: CommandPalette) -> Self {
        let mut input_state = TextInputState::new();
        input_state.reset_to_end(&model.query);
        Self {
            model,
            last_action: None,
            last_aux_action: None,
            localizer: Localizer::default(),
            ime_composition: None,
            ime_enabled: false,
            file_icons: FileIcons::default(),
            input_state,
            clipboard: Arc::new(InMemoryClipboardBackend::new()),
            hovered_row: None,
            hovered_button: None,
            back_button_rect: RwLock::new(None),
            item_button_rects: RwLock::new(Vec::new()),
            last_max_visible: RwLock::new(10),
            last_font: RwLock::new(FontMetrics::default_monospace()),
        }
    }

    pub fn set_clipboard_backend(&mut self, backend: Arc<dyn ClipboardBackend>) {
        self.clipboard = backend;
    }

    pub fn take_aux_action(&mut self) -> Option<QuickInputAuxAction> {
        self.last_aux_action.take()
    }

    fn header_height(&self, bounds: Rect) -> f32 {
        if self.model.step_indicator.is_some() {
            Self::STEP_HEADER_HEIGHT.min(bounds.height())
        } else {
            0.0
        }
    }

    fn input_text_rect(&self, bounds: Rect) -> Rect {
        let header_h = self.header_height(bounds);
        let input_h = Self::INPUT_HEIGHT.min((bounds.height() - header_h).max(0.0));
        let input_y = bounds.min_y() + header_h;
        Rect::from_xywh(
            bounds.min_x() + 12.0,
            input_y + 2.0,
            (bounds.width() - 24.0).max(0.0),
            (input_h - 4.0).max(0.0),
        )
        .clamp_to_bounds(bounds)
    }

    fn list_rect(&self, bounds: Rect) -> Rect {
        let header_h = self.header_height(bounds);
        let input_h = Self::INPUT_HEIGHT.min((bounds.height() - header_h).max(0.0));
        let list_y = bounds.min_y() + header_h + input_h + 1.0;
        Rect::from_xywh(
            bounds.min_x(),
            list_y,
            bounds.width(),
            (bounds.max_y() - list_y).max(0.0),
        )
        .clamp_to_bounds(bounds)
    }

    fn max_visible_rows(&self, bounds: Rect) -> usize {
        let list = self.list_rect(bounds);
        (list.height() / Self::ROW_HEIGHT).floor().max(0.0) as usize
    }

    fn placeholder_for_mode(&self) -> String {
        match self.model.mode {
            QuickInputMode::Command => self
                .localizer
                .t("commandPalette.placeholder", "Type a command or search..."),
            QuickInputMode::File => self
                .localizer
                .t("commandPalette.filePlaceholder", "Search files by name..."),
            QuickInputMode::WorkspaceSymbol => self
                .localizer
                .t("commandPalette.symbolPlaceholder", "Search workspace symbols..."),
            QuickInputMode::DocumentSymbol => self
                .localizer
                .t("commandPalette.docSymbolPlaceholder", "Go to symbol in editor..."),
            QuickInputMode::DocumentSymbolByKind => self.localizer.t(
                "commandPalette.docSymbolByKindPlaceholder",
                "Go to symbol in editor (grouped by kind)...",
            ),
            QuickInputMode::Line => self
                .localizer
                .t("commandPalette.linePlaceholder", "Type a line number to go to..."),
            QuickInputMode::Help => self
                .localizer
                .t("commandPalette.helpPlaceholder", "Select a Quick Open prefix..."),
            QuickInputMode::OpenEditors => self
                .localizer
                .t("commandPalette.openEditorsPlaceholder", "Search open editors..."),
            QuickInputMode::Extensions => self
                .localizer
                .t("commandPalette.extensionsPlaceholder", "Search extensions..."),
            QuickInputMode::Terminals => self
                .localizer
                .t("commandPalette.terminalsPlaceholder", "Switch active terminal..."),
            QuickInputMode::Tasks => self
                .localizer
                .t("commandPalette.tasksPlaceholder", "Select a task to run..."),
            QuickInputMode::Debug => self
                .localizer
                .t("commandPalette.debugPlaceholder", "Select a debug configuration..."),
            QuickInputMode::Views => self
                .localizer
                .t("commandPalette.viewsPlaceholder", "Open a workbench view..."),
        }
    }

    fn activate_item(&mut self, item: &PaletteItem) -> bool {
        if item.is_separator() {
            return false;
        }
        if item.item_kind == PaletteItemKind::HelpPrefix {
            self.model.set_query(&item.label);
            self.input_state.reset_to_end(&self.model.query);
            return true;
        }
        if item.item_kind == PaletteItemKind::DocumentSymbol && item.path.is_none() {
            self.last_action = Some(PaletteAction::JumpToLine {
                line: item.line.unwrap_or(1),
                column: item.column,
            });
        } else if let Some(path) = &item.path {
            self.last_action = Some(PaletteAction::OpenFile {
                path: path.clone(),
                line: item.line,
                column: item.column,
            });
        } else {
            self.last_action = Some(PaletteAction::Execute(item.command_id.clone()));
        }
        true
    }

    pub fn ime_cursor_area(&self, bounds: Rect, font: &FontMetrics) -> Option<Rect> {
        if !bounds.is_finite_positive() || !font.is_finite() {
            return None;
        }
        let text_rect = self.input_text_rect(bounds);
        if !text_rect.is_finite_positive() {
            return None;
        }
        Some(
            self.input_state
                .ime_cursor_area(&self.model.query, text_rect, font, font.font_size),
        )
    }
}

impl View for CommandPaletteView {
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
        let mut back_rect_out = None;
        let mut btn_rects_out = Vec::new();

        // Shadow behind popup
        scene.push_shadow(Shadow {
            bounds,
            offset: Point::new(0.0, 6.0),
            blur: 16.0,
            spread: 0.0,
            color: Rgba::new(0.0, 0.0, 0.0, 0.4),
        });

        // Popup background with rounded border + High Contrast outline when configured
        scene.push_quad(
            Quad::new(bounds)
                .with_background(theme.command_palette_bg)
                .with_border(theme.command_palette_border, 1.0)
                .with_corner_radius(6.0),
        );
        theme.push_contrast_outline(scene, bounds, true);

        // Optional multi-step header bar (`<-  Title   Step X of Y`)
        let header_h = self.header_height(bounds);
        if let Some(step) = &self.model.step_indicator {
            if header_h > 4.0 {
                let header_rect =
                    Rect::from_xywh(bounds.min_x(), bounds.min_y(), bounds.width(), header_h);
                scene.push_finite_quad(
                    Quad::new(header_rect)
                        .with_background(theme.sidebar_bg)
                        .with_border(theme.command_palette_border, 1.0),
                );
                let mut title_x = bounds.min_x() + 10.0;
                if step.can_go_back || step.step > 1 {
                    let back_r = Rect::from_xywh(bounds.min_x() + 6.0, bounds.min_y() + 3.0, 22.0, (header_h - 6.0).max(12.0));
                    let _ = push_label_glyph_runs(
                        scene,
                        "$(arrow-left)",
                        Point::new(back_r.min_x() + 3.0, back_r.min_y() + 1.0),
                        back_r,
                        font,
                        font.font_size * 0.9,
                        theme.command_palette_fg,
                        false,
                        false,
                        false,
                    );
                    back_rect_out = Some(back_r);
                    title_x = back_r.max_x() + 6.0;
                }
                let step_label = format!("Step {} of {}", step.step, step.total_steps);
                let step_w = font.text_width_sized(&step_label, font.font_size * 0.85);
                let step_x = (bounds.max_x() - 10.0 - step_w).max(title_x);
                let header_text_y =
                    bounds.min_y() + ((header_h - font.line_height) * 0.5).max(0.0);
                if let Some(t) = step.title.as_deref().filter(|s| !s.is_empty()) {
                    let avail_title_w = (step_x - title_x - 8.0).max(0.0);
                    if avail_title_w > 4.0 {
                        scene.push_finite_text(
                            GlyphRun::new(
                                font.truncate_text_to_width(t, avail_title_w, font.font_size * 0.9),
                                Point::new(title_x, header_text_y),
                                Rect::from_xywh(title_x, header_text_y, avail_title_w, font.line_height),
                                theme.command_palette_fg,
                                font.font_size * 0.9,
                            )
                            .with_font_metrics(font)
                            .with_style(true, false, false),
                        );
                    }
                }
                scene.push_finite_text(
                    GlyphRun::new(
                        step_label,
                        Point::new(step_x, header_text_y),
                        Rect::from_xywh(step_x, header_text_y, step_w, font.line_height),
                        theme.chrome.description_fg,
                        font.font_size * 0.85,
                    )
                    .with_font_metrics(font),
                );
            }
        }
        *self.back_button_rect.write() = back_rect_out;

        // Input container via `TextInputState` (cursor, selection, word nav, clipboard, IME)
        let input_h = Self::INPUT_HEIGHT.min((bounds.height() - header_h).max(0.0));
        let input_y = bounds.min_y() + header_h;
        let text_rect = self.input_text_rect(bounds);
        let placeholder = self.placeholder_for_mode();

        let sel_luma = 0.299 * theme.editor_selection.r
            + 0.587 * theme.editor_selection.g
            + 0.114 * theme.editor_selection.b;
        let selection_fg = if sel_luma > 0.55 {
            theme.command_palette_fg
        } else {
            Rgba::white()
        };

        if let Some(comp) = self.ime_composition.as_ref().filter(|c| !c.text.is_empty()) {
            let text_y = input_y + ((input_h - font.line_height) * 0.5).max(0.0);
            if !self.model.query.is_empty() && text_rect.is_finite_positive() {
                scene.push_finite_text(
                    GlyphRun::new(
                        self.model.query.clone(),
                        Point::new(text_rect.min_x(), text_y),
                        text_rect,
                        theme.command_palette_fg,
                        font.font_size,
                    )
                    .with_font_metrics(font),
                );
            }
            let pre_x = text_rect.min_x() + font.line_full_width(&self.model.query, 4);
            render_ime_preedit(
                scene,
                comp,
                pre_x,
                text_y,
                text_rect,
                font,
                theme.command_palette_fg,
                theme.command_palette_fg,
                theme.editor_cursor,
            );
        } else {
            self.input_state.render(
                &self.model.query,
                text_rect,
                font,
                &TextInputRenderStyle {
                    placeholder: &placeholder,
                    font_size: font.font_size,
                    text_color: theme.command_palette_fg,
                    placeholder_color: theme.tab_inactive_fg,
                    selection_bg: theme.editor_selection,
                    selection_fg,
                    caret_color: theme.editor_cursor,
                    focused: true,
                    caret_visible: true,
                },
                scene,
            );
        }

        // Divider line below input
        if bounds.height() > header_h + input_h {
            let div_y = input_y + input_h;
            let div_h = 1.0f32.min((bounds.max_y() - div_y).max(0.0));
            let div_rect = Rect::from_xywh(bounds.min_x(), div_y, bounds.width(), div_h);
            scene.push_quad(Quad::new(div_rect).with_background(theme.command_palette_border));
        }

        // Scrollable result viewport
        let row_h = Self::ROW_HEIGHT;
        let list_rect = self.list_rect(bounds);
        let max_visible = self.max_visible_rows(bounds);
        *self.last_max_visible.write() = max_visible.max(1);
        if max_visible == 0 || !list_rect.is_finite_positive() {
            *self.item_button_rects.write() = btn_rects_out;
            return;
        }

        scene.push_clip(list_rect);

        if self.model.mode == QuickInputMode::Line {
            let row_y = list_rect.min_y();
            let clamped_row_h = row_h.min((list_rect.max_y() - row_y).max(0.0));
            let row_rect = Rect::from_xywh(
                bounds.min_x() + 4.0f32.min(bounds.width() * 0.5),
                row_y,
                (bounds.width() - 8.0).max(0.0),
                clamped_row_h,
            );
            scene.push_quad(
                Quad::new(row_rect)
                    .with_background(theme.command_palette_selected_bg)
                    .with_corner_radius(4.0),
            );
            let prompt_msg = self.model.line_prompt_text();
            let label_x = (bounds.min_x() + 14.0).min(bounds.max_x());
            let item_y = row_y + ((clamped_row_h - font.line_height) / 2.0).max(0.0);
            let avail_w = (bounds.max_x() - label_x - 8.0).max(0.0);
            let label_w = font.text_width(&prompt_msg).min(avail_w);
            let item_h = font.line_height.min((list_rect.max_y() - item_y).max(0.0));
            if label_w > 0.0 && item_h > 0.0 {
                let color = if matches!(
                    parse_goto_line_query(&self.model.query),
                    GotoLineParseResult::Invalid
                ) {
                    theme.editor_error_foreground
                } else {
                    theme.command_palette_fg
                };
                scene.push_text(
                    GlyphRun::new(
                        prompt_msg,
                        Point::new(label_x, item_y),
                        Rect::from_xywh(label_x, item_y, label_w, item_h),
                        color,
                        font.font_size,
                    )
                    .with_font_metrics(font),
                );
            }
            scene.pop_clip();
            *self.item_button_rects.write() = btn_rects_out;
            return;
        }

        let results = self.model.results();
        let empty_message = match self.model.mode {
            QuickInputMode::DocumentSymbol | QuickInputMode::DocumentSymbolByKind => {
                Some("No symbols found")
            }
            QuickInputMode::Command => Some("No matching commands"),
            QuickInputMode::File
                if !detect_quick_input_prefix(&self.model.query).2.trim().is_empty() =>
            {
                Some("No matching results")
            }
            _ => None,
        };
        if let Some(msg) = empty_message.filter(|_| results.is_empty()) {
            let row_y = list_rect.min_y();
            let clamped_row_h = row_h.min((list_rect.max_y() - row_y).max(0.0));
            let label_x = (bounds.min_x() + 14.0).min(bounds.max_x());
            let item_y = row_y + ((clamped_row_h - font.line_height) / 2.0).max(0.0);
            let avail_w = (bounds.max_x() - label_x - 8.0).max(0.0);
            let label_w = font.text_width(msg).min(avail_w);
            let item_h = font.line_height.min((list_rect.max_y() - item_y).max(0.0));
            if label_w > 0.0 && item_h > 0.0 {
                scene.push_text(
                    GlyphRun::new(
                        msg.to_string(),
                        Point::new(label_x, item_y),
                        Rect::from_xywh(label_x, item_y, label_w, item_h),
                        theme.tab_inactive_fg,
                        font.font_size,
                    )
                    .with_font_metrics(font),
                );
            }
            scene.pop_clip();
            *self.item_button_rects.write() = btn_rects_out;
            return;
        }

        let total_rows = results.len();
        let max_scroll = total_rows.saturating_sub(max_visible);
        let scroll_offset = self.model.scroll_offset.min(max_scroll);

        for (vis_idx, (actual_idx, item)) in results
            .iter()
            .enumerate()
            .skip(scroll_offset)
            .take(max_visible)
            .enumerate()
        {
            let row_y = list_rect.min_y() + vis_idx as f32 * row_h;
            let clamped_row_h = row_h.min((list_rect.max_y() - row_y).max(0.0));
            if clamped_row_h <= 0.0 {
                break;
            }
            let row_rect = Rect::from_xywh(
                bounds.min_x() + 4.0f32.min(bounds.width() * 0.5),
                row_y,
                (bounds.width() - 8.0).max(0.0),
                clamped_row_h,
            );

            // Non-selectable group separator header
            if item.is_separator() {
                let sep_y = row_y + clamped_row_h * 0.5;
                let sep_label_size = font.font_size * 0.8;
                let lbl_x = (bounds.min_x() + 12.0).min(bounds.max_x());
                let lbl_w = font.text_width_sized(&item.label, sep_label_size);
                if !item.label.is_empty() && lbl_w > 0.0 {
                    scene.push_finite_text(
                        GlyphRun::new(
                            item.label.clone(),
                            Point::new(lbl_x, row_y + ((clamped_row_h - font.line_height) * 0.5).max(0.0)),
                            Rect::from_xywh(lbl_x, row_y, lbl_w.min(row_rect.width()), clamped_row_h),
                            theme.chrome.description_fg,
                            sep_label_size,
                        )
                        .with_font_metrics(font),
                    );
                }
                let rule_x = (lbl_x + lbl_w + 8.0).min(row_rect.max_x());
                let rule_w = (row_rect.max_x() - rule_x - 8.0).max(0.0);
                if rule_w > 4.0 {
                    scene.push_finite_quad(
                        Quad::new(Rect::from_xywh(rule_x, sep_y, rule_w, 1.0))
                            .with_background(theme.command_palette_border),
                    );
                }
                continue;
            }

            let is_selected = actual_idx == self.model.selected_index;
            let is_hovered = self.hovered_row == Some(actual_idx);
            if is_selected {
                scene.push_quad(
                    Quad::new(row_rect)
                        .with_background(theme.command_palette_selected_bg)
                        .with_corner_radius(4.0),
                );
            } else if is_hovered {
                scene.push_quad(
                    Quad::new(row_rect)
                        .with_background(theme.list_hover_bg)
                        .with_corner_radius(4.0),
                );
            }

            // Right-edge elements: action buttons (on hovered/selected rows) + keybinding badge
            let mut right_edge = (bounds.max_x() - 14.0).max(bounds.min_x());
            let buttons = self.model.buttons_for_item(item);
            if !buttons.is_empty() && (is_selected || is_hovered) {
                let btn_size = 20.0f32.min(clamped_row_h - 4.0).max(14.0);
                let btn_y = row_y + ((clamped_row_h - btn_size) * 0.5).max(0.0);
                for btn in buttons.iter().rev() {
                    let btn_x = (right_edge - btn_size).max(row_rect.min_x());
                    let btn_rect = Rect::from_xywh(btn_x, btn_y, btn_size, btn_size);
                    let btn_hov = self
                        .hovered_button
                        .as_ref()
                        .is_some_and(|(r_i, b_id)| *r_i == actual_idx && b_id == &btn.id);
                    if btn_hov {
                        scene.push_finite_quad(
                            Quad::new(btn_rect)
                                .with_background(theme.list_hover_bg)
                                .with_corner_radius(3.0),
                        );
                    }
                    let icon_str = if btn.icon.starts_with("$(") {
                        btn.icon.clone()
                    } else {
                        format!("$({})", btn.icon)
                    };
                    let _ = push_label_glyph_runs(
                        scene,
                        &icon_str,
                        Point::new(btn_rect.min_x() + 2.0, btn_rect.min_y() + 1.0),
                        btn_rect,
                        font,
                        font.font_size * 0.88,
                        theme.command_palette_fg,
                        false,
                        false,
                        false,
                    );
                    btn_rects_out.push((
                        actual_idx,
                        item.command_id.clone(),
                        btn.id.clone(),
                        btn_rect,
                    ));
                    right_edge = (btn_x - 4.0).max(row_rect.min_x());
                }
            }

            let item_y = row_y + ((clamped_row_h - font.line_height) / 2.0).max(0.0);
            let item_h = font.line_height.min((list_rect.max_y() - item_y).max(0.0));
            if let Some(kb) = &item.keybinding {
                let kb_size = font.font_size * 0.9;
                let raw_kb_w = font.text_width_sized(kb, kb_size);
                let kb_x = (right_edge - raw_kb_w).max(bounds.min_x() + 14.0);
                let kb_w = raw_kb_w.min((right_edge - kb_x).max(0.0));
                if kb_w > 0.0 && item_h > 0.0 {
                    scene.push_text(
                        GlyphRun::new(
                            kb.clone(),
                            Point::new(kb_x, item_y),
                            Rect::from_xywh(kb_x, item_y, kb_w, item_h),
                            if is_selected {
                                theme.chrome.quick_selection_fg
                            } else {
                                theme.chrome.keybinding_label_fg
                            },
                            kb_size,
                        )
                        .with_font_metrics(font),
                    );
                    right_edge = (kb_x - 8.0).max(bounds.min_x() + 14.0);
                }
            }

            // Category + label with match character highlighting spans
            let display_str = item.display_text();
            let mut label_x = (bounds.min_x() + 14.0).min(bounds.max_x());
            if let Some(path) = item.path.as_ref().filter(|_| item.line.is_none()) {
                if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                    label_x += self.file_icons.push(
                        scene,
                        name,
                        Point::new(label_x, item_y),
                        font.line_height,
                        font.font_size,
                        theme.command_palette_fg,
                    );
                }
            }
            let avail_label_w = (right_edge - label_x).max(0.0);
            let label_w = measure_label_width(&display_str, font, font.font_size).min(avail_label_w);

            if label_w > 0.0 && item_h > 0.0 {
                let normal_fg = if is_selected {
                    theme.chrome.quick_selection_fg
                } else {
                    theme.command_palette_fg
                };
                let match_hits = self.model.match_indices_for(actual_idx);
                render_highlighted_text(
                    scene,
                    &display_str,
                    match_hits,
                    Point::new(label_x, item_y),
                    Rect::from_xywh(label_x, item_y, label_w, item_h),
                    font,
                    font.font_size,
                    normal_fg,
                    theme.interactive.list_highlight_fg,
                );
            }
        }

        // Scrollbar thumb when items overflow visible window
        theme.push_scrollbar(
            scene,
            list_rect,
            total_rows as f32 * row_h,
            scroll_offset as f32 * row_h,
        );
        scene.pop_clip();
        *self.item_button_rects.write() = btn_rects_out;
    }

    fn handle_event(&mut self, event: &InputEvent, bounds: Rect) -> EventResult {
        let computed_vis = self.max_visible_rows(bounds);
        let max_visible = if computed_vis > 0 {
            computed_vis
        } else {
            (*self.last_max_visible.read()).max(1)
        };
        match event {
            InputEvent::KeyDown(key) => match &key.key {
                KeyCode::ArrowDown => {
                    self.model.select_next();
                    self.model.ensure_selected_visible(max_visible);
                    EventResult::Consumed
                }
                KeyCode::ArrowUp => {
                    self.model.select_prev();
                    self.model.ensure_selected_visible(max_visible);
                    EventResult::Consumed
                }
                KeyCode::PageDown => {
                    self.model.select_page(true, max_visible);
                    EventResult::Consumed
                }
                KeyCode::PageUp => {
                    self.model.select_page(false, max_visible);
                    EventResult::Consumed
                }
                KeyCode::Enter => {
                    if self.model.mode == QuickInputMode::Line {
                        if let GotoLineParseResult::Valid {
                            line_1based,
                            column_1based,
                        } = parse_goto_line_query(&self.model.query)
                        {
                            self.last_action = Some(PaletteAction::JumpToLine {
                                line: line_1based,
                                column: column_1based,
                            });
                        }
                        return EventResult::Consumed;
                    }
                    if let Some(item) = self.model.selected_item().cloned() {
                        if self.activate_item(&item) {
                            return EventResult::Consumed;
                        }
                    }
                    EventResult::Ignored
                }
                KeyCode::Escape => {
                    self.last_action = Some(PaletteAction::Close);
                    EventResult::Consumed
                }
                KeyCode::Backspace if self.model.query.is_empty() => EventResult::Ignored,
                _ => {
                    let cb: &dyn ClipboardBackend = self.clipboard.as_ref();
                    let out =
                        self.input_state
                            .handle_key_down(&mut self.model.query, key, Some(cb));
                    if out.changed {
                        self.model.refilter();
                    }
                    if out.consumed {
                        EventResult::Consumed
                    } else {
                        EventResult::Ignored
                    }
                }
            },
            InputEvent::ScrollWheel(scroll)
                if bounds.contains(scroll.position) && scroll.delta_y.is_finite() =>
            {
                let step = (scroll.delta_y.abs() / Self::ROW_HEIGHT).ceil().max(1.0) as isize;
                let delta_rows = if scroll.delta_y < 0.0 { step } else { -step };
                self.model.scroll_by(delta_rows, max_visible);
                EventResult::Consumed
            }
            InputEvent::MouseMove(mm) => {
                if self.input_state.is_dragging() {
                    let font = self.last_font.read().clone();
                    let text_rect = self.input_text_rect(bounds);
                    self.input_state.handle_mouse_move(
                        &self.model.query,
                        mm.position,
                        text_rect,
                        &font,
                        font.font_size,
                    );
                    return EventResult::Consumed;
                }
                if !bounds.contains(mm.position) {
                    self.hovered_row = None;
                    self.hovered_button = None;
                    return EventResult::Ignored;
                }
                let list_rect = self.list_rect(bounds);
                if list_rect.contains(mm.position) {
                    let vis_idx = ((mm.position.y - list_rect.min_y()) / Self::ROW_HEIGHT)
                        .floor()
                        .max(0.0) as usize;
                    let actual_idx = self.model.scroll_offset + vis_idx;
                    self.hovered_row = (actual_idx < self.model.result_count()).then_some(actual_idx);
                    self.hovered_button = self
                        .item_button_rects
                        .read()
                        .iter()
                        .find(|(_, _, _, r)| r.contains(mm.position))
                        .map(|(idx, _, btn_id, _)| (*idx, btn_id.clone()));
                    return EventResult::Consumed;
                }
                self.hovered_row = None;
                self.hovered_button = None;
                EventResult::Ignored
            }
            InputEvent::MouseUp(_) => {
                if self.input_state.handle_mouse_up() {
                    EventResult::Consumed
                } else {
                    EventResult::Ignored
                }
            }
            InputEvent::MouseDown(mouse) => {
                if !bounds.contains(mouse.position) {
                    return EventResult::Ignored;
                }
                // Check multi-step Back button first
                if mouse.button == MouseButton::Left {
                    if let Some(back_r) = *self.back_button_rect.read() {
                        if back_r.contains(mouse.position) {
                            self.last_aux_action = Some(QuickInputAuxAction::StepBack);
                            return EventResult::Consumed;
                        }
                    }
                    // Check input box click for TextInputState caret / selection
                    let text_rect = self.input_text_rect(bounds);
                    if text_rect.contains(mouse.position) {
                        let font = self.last_font.read().clone();
                        self.input_state.handle_mouse_down(
                            &self.model.query,
                            mouse,
                            text_rect,
                            &font,
                            font.font_size,
                        );
                        return EventResult::Consumed;
                    }
                    // Check per-item action buttons before row activation
                    let clicked_btn = self
                        .item_button_rects
                        .read()
                        .iter()
                        .find(|(_, _, _, r)| r.contains(mouse.position))
                        .map(|(idx, cmd_id, btn_id, _)| (*idx, cmd_id.clone(), btn_id.clone()));
                    if let Some((item_index, command_id, button_id)) = clicked_btn {
                        self.last_aux_action = Some(QuickInputAuxAction::ItemButtonClicked {
                            item_index,
                            command_id,
                            button_id,
                        });
                        return EventResult::Consumed;
                    }
                }

                let list_rect = self.list_rect(bounds);
                if mouse.position.y >= list_rect.min_y() && mouse.position.y < list_rect.max_y() {
                    let vis_idx = ((mouse.position.y - list_rect.min_y()) / Self::ROW_HEIGHT)
                        .floor()
                        .max(0.0) as usize;
                    if self.model.mode == QuickInputMode::Line && vis_idx == 0 {
                        if let GotoLineParseResult::Valid {
                            line_1based,
                            column_1based,
                        } = parse_goto_line_query(&self.model.query)
                        {
                            self.last_action = Some(PaletteAction::JumpToLine {
                                line: line_1based,
                                column: column_1based,
                            });
                        }
                        return EventResult::Consumed;
                    }
                    let actual_idx = self.model.scroll_offset + vis_idx;
                    if let Some(item) = self.model.results().get(actual_idx).copied().cloned() {
                        if item.is_separator() {
                            return EventResult::Consumed;
                        }
                        self.model.selected_index = actual_idx;
                        if self.activate_item(&item) {
                            return EventResult::Consumed;
                        }
                    }
                }
                EventResult::Ignored
            }
            InputEvent::ImeEnabled => {
                self.ime_enabled = true;
                EventResult::Consumed
            }
            InputEvent::ImeDisabled => {
                self.ime_enabled = false;
                self.ime_composition = None;
                self.input_state.handle_ime_disabled();
                EventResult::Consumed
            }
            InputEvent::ImePreedit { text, cursor } => {
                if text.is_empty() {
                    self.ime_composition = None;
                } else {
                    self.ime_composition = Some(ImeComposition::new(text.clone(), *cursor));
                }
                self.input_state.handle_ime_preedit(text.clone(), *cursor);
                EventResult::Consumed
            }
            InputEvent::ImeCommit(text) => {
                self.ime_composition = None;
                if self.input_state.handle_ime_commit(&mut self.model.query, text) {
                    self.model.refilter();
                }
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
    use rustcode_platform::render::KeyEvent;

    #[test]
    fn test_command_palette_fuzzy_search() {
        let mut palette = CommandPalette::new();
        palette.set_items(vec![
            PaletteItem::command(
                "workbench.action.reloadWindow",
                "Reload Window",
                Some("Developer".to_string()),
                None,
            ),
            PaletteItem::command(
                "editor.action.formatDocument",
                "Format Document",
                None,
                Some("Shift+Alt+F".to_string()),
            ),
            PaletteItem::command(
                "git.commit",
                "Commit",
                Some("Git".to_string()),
                None,
            ),
        ]);

        assert_eq!(palette.results().len(), 3);

        palette.set_query("format");
        assert_eq!(palette.results().len(), 1);
        assert_eq!(
            palette.selected_item().unwrap().command_id,
            "editor.action.formatDocument"
        );

        palette.set_query("dev rel");
        assert_eq!(palette.results().len(), 1);
        assert_eq!(
            palette.selected_item().unwrap().command_id,
            "workbench.action.reloadWindow"
        );
    }

    #[test]
    fn command_palette_matches_word_starts_not_scattered_letters() {
        let mut palette = CommandPalette::new();
        palette.set_items(vec![
            PaletteItem::command(
                "editor.action.accessibleDiffViewer.prev",
                "Go to Previous Difference",
                Some("Accessible Diff Viewer".into()),
                None,
            ),
            PaletteItem::command(
                "rust.restartServer",
                "Restart Server",
                Some("Rust".into()),
                None,
            ),
            PaletteItem::command("git.pull", "Pull", Some("Git".into()), None),
            PaletteItem::command(
                "markdown.showPreview",
                "Open Preview",
                Some("Markdown".into()),
                None,
            ),
        ]);
        let ids = |p: &CommandPalette| -> Vec<String> {
            p.results().iter().map(|i| i.command_id.clone()).collect()
        };

        palette.set_query(">server");
        assert_eq!(ids(&palette), vec!["rust.restartServer"]);

        // Word starts across the category ("gpu" and "git pull" both find "Git: Pull").
        palette.set_query(">gpu");
        assert_eq!(ids(&palette), vec!["git.pull"]);
        palette.set_query(">git pull");
        assert_eq!(ids(&palette), vec!["git.pull"]);
        assert_eq!(palette.match_indices_for(0), &[0, 1, 2, 3, 5, 6, 7, 8]);

        palette.set_query(">markd");
        assert_eq!(ids(&palette), vec!["markdown.showPreview"]);

        // Contiguous substrings inside a word still match.
        palette.set_query(">ifferen");
        assert_eq!(
            ids(&palette),
            vec!["editor.action.accessibleDiffViewer.prev"]
        );
    }

    #[test]
    fn command_palette_lists_recently_used_commands_first() {
        let mut palette = CommandPalette::new();
        palette.set_items(vec![
            PaletteItem::command("a.close", "Close Editor", Some("View".into()), None),
            PaletteItem::command("b.format", "Format Document", None, None),
            PaletteItem::command("c.toggle", "Toggle Minimap", Some("View".into()), None),
        ]);
        palette.set_recent_commands(vec!["c.toggle".into(), "b.format".into()]);
        palette.open_mode(QuickInputMode::Command);
        let rows = |p: &CommandPalette| -> Vec<String> {
            p.results().iter().map(|i| i.label.clone()).collect()
        };
        assert_eq!(
            rows(&palette),
            vec![
                "recently used",
                "Toggle Minimap",
                "Format Document",
                "other commands",
                "Close Editor"
            ]
        );
        assert_eq!(palette.selected_item().unwrap().command_id, "c.toggle");

        // Filtering keeps the grouping and drops an empty "other commands" group.
        palette.set_query(">view");
        assert_eq!(
            rows(&palette),
            vec![
                "recently used",
                "Toggle Minimap",
                "other commands",
                "Close Editor"
            ]
        );
        palette.set_query(">format");
        assert_eq!(rows(&palette), vec!["recently used", "Format Document"]);
    }

    #[test]
    fn command_palette_says_no_matching_commands() {
        let mut palette = CommandPalette::new();
        palette.set_items(vec![PaletteItem::command("a", "Close Editor", None, None)]);
        palette.open_mode(QuickInputMode::Command);
        palette.set_query(">zzzz");
        assert_eq!(palette.result_count(), 0);
        let view = CommandPaletteView::new(palette);
        let mut scene = Scene::new();
        view.render(
            Rect::from_xywh(0.0, 0.0, 500.0, 300.0),
            &WorkbenchThemeStyles::dark_default(),
            &FontMetrics::default_monospace(),
            &mut scene,
        );
        assert!(scene.contains_text("No matching commands"));
    }

    #[test]
    fn test_command_palette_unicode_case_folding() {
        let mut palette = CommandPalette::new();
        palette.set_items(vec![
            PaletteItem::command(
                "workbench.action.openFile",
                "Öffnen",
                Some("Datei".to_string()),
                None,
            ),
            PaletteItem::command(
                "workbench.action.closeFile",
                "Schließen",
                Some("Datei".to_string()),
                None,
            ),
        ]);

        // Query with lowercase umlaut matching uppercase umlaut
        palette.set_query(">öffnen");
        assert_eq!(palette.results().len(), 1);
        assert_eq!(palette.results()[0].label, "Öffnen");

        // Query category with lowercase
        palette.set_query(">datei");
        assert_eq!(palette.results().len(), 2);

        // Query lowercase matching German eszett
        palette.set_query(">schließen");
        assert_eq!(palette.results().len(), 1);
        assert_eq!(palette.results()[0].label, "Schließen");
    }

    #[test]
    fn test_command_palette_view_interaction() {
        let mut palette = CommandPalette::new();
        palette.set_items(vec![
            PaletteItem::command(
                "workbench.action.toggleSidebar",
                "Toggle Sidebar",
                Some("View".to_string()),
                Some("Ctrl+B".to_string()),
            ),
            PaletteItem::command(
                "workbench.action.openSettings",
                "Open Settings",
                Some("Preferences".to_string()),
                Some("Ctrl+,".to_string()),
            ),
        ]);

        let mut view = CommandPaletteView::new(palette);
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();
        let bounds = Rect::from_xywh(100.0, 50.0, 600.0, 300.0);
        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);

        assert!(scene.contains_text("Toggle Sidebar"));
        assert!(scene.contains_text("Open Settings"));

        // Type "set"
        view.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('s'), Modifiers::none())),
            bounds,
        );
        view.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('e'), Modifiers::none())),
            bounds,
        );
        view.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('t'), Modifiers::none())),
            bounds,
        );

        assert_eq!(view.model.results().len(), 1);
        assert_eq!(
            view.model.selected_item().unwrap().command_id,
            "workbench.action.openSettings"
        );

        // Press Enter to execute
        view.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Enter, Modifiers::none())),
            bounds,
        );
        assert_eq!(
            view.last_action,
            Some(PaletteAction::Execute("workbench.action.openSettings".to_string()))
        );

        // Test space typing in command palette
        let mut space_palette = CommandPalette::new();
        space_palette.set_items(vec![
            PaletteItem::command(
                "workbench.action.toggleSidebar",
                "Toggle Sidebar",
                Some("View".to_string()),
                None,
            ),
        ]);
        let mut space_view = CommandPaletteView::new(space_palette);
        for key in [KeyCode::Char('v'), KeyCode::Space, KeyCode::Char('t')] {
            let res = space_view.handle_event(
                &InputEvent::KeyDown(KeyEvent::new(key, Modifiers::none())),
                bounds,
            );
            assert_eq!(res, EventResult::Consumed);
        }
        assert_eq!(space_view.model.query, "v t");
        assert_eq!(space_view.model.results().len(), 1);

        // Click outside bounds should be ignored
        let outside_ev = InputEvent::MouseDown(rustcode_platform::render::MouseEvent::new(
            Point::new(50.0, 20.0), // outside bounds
            rustcode_platform::render::MouseButton::Left,
        ));
        assert_eq!(space_view.handle_event(&outside_ev, bounds), EventResult::Ignored);
    }

    #[test]
    fn test_quick_open_multi_mode_and_open_file() {
        let mut palette = CommandPalette::new();
        palette.set_items(vec![
            PaletteItem::command(
                "workbench.action.reloadWindow",
                "Reload Window",
                Some("Developer".to_string()),
                None,
            ),
            PaletteItem::file(
                PathBuf::from("/project/backend/src/main.rs"),
                "backend/src/main.rs",
            ),
            PaletteItem::file(
                PathBuf::from("/project/frontend/src/app.tsx"),
                "frontend/src/app.tsx",
            ),
            PaletteItem::symbol(
                "process_order",
                Some("OrderService".to_string()),
                PathBuf::from("/project/backend/src/order.rs"),
                42,
                8,
            ),
        ]);

        // 1. Default / prefix-less: file search
        palette.set_query("main");
        assert_eq!(palette.mode, QuickInputMode::File);
        assert_eq!(palette.results().len(), 1);
        assert_eq!(palette.results()[0].label, "main.rs");

        // 2. Command mode with '>'
        palette.set_query(">reload");
        assert_eq!(palette.mode, QuickInputMode::Command);
        assert_eq!(palette.results().len(), 1);
        assert_eq!(palette.results()[0].command_id, "workbench.action.reloadWindow");

        // 3. Workspace symbol mode with '#'
        palette.set_query("#order");
        assert_eq!(palette.mode, QuickInputMode::WorkspaceSymbol);
        assert_eq!(palette.results().len(), 1);
        assert_eq!(palette.results()[0].label, "process_order");

        // 4. Test Enter emits OpenFile action
        let mut view = CommandPaletteView::new(palette);
        view.model.set_query("app");
        let bounds = Rect::from_xywh(100.0, 50.0, 600.0, 300.0);
        view.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Enter, Modifiers::none())),
            bounds,
        );
        assert_eq!(
            view.last_action,
            Some(PaletteAction::OpenFile {
                path: PathBuf::from("/project/frontend/src/app.tsx"),
                line: None,
                column: None,
            })
        );
    }

    #[test]
    fn test_command_palette_render_non_finite_bounds_emits_nothing() {
        use rustcode_platform::render::Size;

        let mut palette = CommandPalette::new();
        palette.set_items(vec![PaletteItem::command(
            "workbench.action.openSettings",
            "Open Settings",
            None,
            None,
        )]);
        let view = CommandPaletteView::new(palette);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();

        for bad_bounds in [
            Rect::new(Point::zero(), Size::new(f32::NAN, 320.0)),
            Rect::new(Point::new(0.0, f32::NAN), Size::new(600.0, 320.0)),
            Rect::from_xywh(0.0, 0.0, 600.0, f32::INFINITY),
        ] {
            let mut scene = Scene::new();
            view.render(bad_bounds, &theme, &font, &mut scene);
            assert!(scene.is_empty());
        }
    }

    #[test]
    fn test_quickinput_goto_line_parsing_and_dynamic_prefix_switching() {
        assert_eq!(parse_goto_line_query(":"), GotoLineParseResult::Empty);
        assert_eq!(
            parse_goto_line_query(":0"),
            GotoLineParseResult::Valid {
                line_1based: 0,
                column_1based: None
            }
        );
        assert_eq!(
            parse_goto_line_query(":999999"),
            GotoLineParseResult::Valid {
                line_1based: 999999,
                column_1based: None
            }
        );
        assert_eq!(
            parse_goto_line_query(":2:99999"),
            GotoLineParseResult::Valid {
                line_1based: 2,
                column_1based: Some(99999)
            }
        );
        assert_eq!(parse_goto_line_query(":abc"), GotoLineParseResult::Invalid);
        assert_eq!(parse_goto_line_query(":1:2:3"), GotoLineParseResult::Invalid);

        let mut palette = CommandPalette::new();
        palette.set_items(vec![
            PaletteItem::file(PathBuf::from("/w/main.rs"), "main.rs"),
            PaletteItem::document_symbol("alpha_fn", None, 4, 1),
            PaletteItem::command("workbench.action.toggleSidebar", "Toggle Sidebar", None, None),
        ]);
        palette.open_mode(QuickInputMode::File);
        assert_eq!(palette.mode, QuickInputMode::File);
        assert_eq!(palette.results().len(), 1);
        assert_eq!(palette.results()[0].label, "main.rs");

        // Prefix '@' switches to DocumentSymbol
        palette.set_query("@alpha");
        assert_eq!(palette.mode, QuickInputMode::DocumentSymbol);
        assert_eq!(palette.results().len(), 1);
        assert_eq!(palette.results()[0].label, "alpha_fn");

        // Prefix ':' switches to Line; non-numeric does not emit JumpToLine
        let mut view = CommandPaletteView::new(palette);
        view.model.set_query(":abc");
        assert_eq!(view.model.mode, QuickInputMode::Line);
        let bounds = Rect::from_xywh(20.0, 40.0, 200.0, 100.0);
        view.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Enter, Modifiers::none())),
            bounds,
        );
        assert!(view.last_action.is_none());

        // Valid ':3:5' emits JumpToLine
        view.model.set_query(":3:5");
        view.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Enter, Modifiers::none())),
            bounds,
        );
        assert_eq!(
            view.last_action,
            Some(PaletteAction::JumpToLine {
                line: 3,
                column: Some(5)
            })
        );

        // Tiny viewport renders finite non-negative bounds
        let mut scene = Scene::new();
        view.render(bounds, &WorkbenchThemeStyles::dark_default(), &FontMetrics::default_monospace(), &mut scene);
        for q in scene.quads() {
            assert!(
                q.bounds.origin.x.is_finite()
                    && q.bounds.origin.y.is_finite()
                    && q.bounds.width().is_finite()
                    && q.bounds.height().is_finite()
                    && q.bounds.width() >= 0.0
                    && q.bounds.height() >= 0.0
            );
        }
    }

    #[test]
    fn test_quickinput_nucleo_ranking_mru_and_unicode_safety() {
        // 1. Command Palette (Ctrl+Shift+P): exact prefix > word/camelCase boundary > scattered
        let mut cmd_palette = CommandPalette::new();
        cmd_palette.set_items(vec![
            PaletteItem::command("c.scattered", "f_x_o_x_o_bar", None, None),
            PaletteItem::command("c.camel", "openFooBarPanel", None, None),
            PaletteItem::command("c.prefix", "foobar_action", None, None),
        ]);

        // Without a query the commands are listed by name, as in VS Code.
        cmd_palette.set_query(">");
        let empty_order: Vec<&str> = cmd_palette
            .results()
            .into_iter()
            .map(|i| i.command_id.as_str())
            .collect();
        assert_eq!(empty_order, vec!["c.scattered", "c.prefix", "c.camel"]);

        // Ranked order: prefix > camelCase boundary > scattered
        cmd_palette.set_query(">foobar");
        let ranked_cmds: Vec<&str> = cmd_palette
            .results()
            .into_iter()
            .map(|i| i.command_id.as_str())
            .collect();
        assert_eq!(ranked_cmds, vec!["c.prefix", "c.camel", "c.scattered"]);

        // 2. Quick Open Files (Ctrl+P): prefix > boundary > scattered
        let mut file_palette = CommandPalette::new();
        file_palette.set_items(vec![
            PaletteItem::file(PathBuf::from("/w/src/m_a_i_n_x.rs"), "src/m_a_i_n_x.rs"),
            PaletteItem::file(PathBuf::from("/w/src/appMain.rs"), "src/appMain.rs"),
            PaletteItem::file(PathBuf::from("/w/src/main.rs"), "src/main.rs"),
        ]);
        file_palette.set_query("main");
        let ranked_files: Vec<&str> = file_palette
            .results()
            .into_iter()
            .map(|i| i.label.as_str())
            .collect();
        assert_eq!(ranked_files, vec!["main.rs", "appMain.rs", "m_a_i_n_x.rs"]);

        // 3. Document Symbols (Ctrl+Shift+O): prefix > camelCase > scattered
        let mut sym_palette = CommandPalette::new();
        sym_palette.set_items(vec![
            PaletteItem::document_symbol("r_e_n_d_e_r", None, 1, 1),
            PaletteItem::document_symbol("onRenderFrame", None, 10, 1),
            PaletteItem::document_symbol("render_scene", None, 20, 1),
        ]);
        sym_palette.set_query("@render");
        let ranked_syms: Vec<&str> = sym_palette
            .results()
            .into_iter()
            .map(|i| i.label.as_str())
            .collect();
        assert_eq!(
            ranked_syms,
            vec!["render_scene", "onRenderFrame", "r_e_n_d_e_r"]
        );

        // 4. Unicode & symbol queries never panic
        for q in [">🚀", ">!", ">^", ">$", ">'", ">äöü", ">(foo)", "@::", "#$"] {
            cmd_palette.set_query(q);
            file_palette.set_query(q);
            sym_palette.set_query(q);
        }
    }

    #[test]
    fn test_quickinput_scrolling_500_items_and_mouse_wheel() {
        use rustcode_platform::render::{MouseEvent, ScrollEvent};

        let mut palette = CommandPalette::new();
        let items: Vec<PaletteItem> = (0..550)
            .map(|i| PaletteItem::command(format!("cmd.{i}"), format!("Command Item {i:03}"), None, None))
            .collect();
        palette.set_items(items);
        palette.set_query(">");

        let mut view = CommandPaletteView::new(palette);
        let bounds = Rect::from_xywh(0.0, 0.0, 500.0, 220.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();

        // Advance selection past visible window (6 rows visible in ~183px list)
        for _ in 0..25 {
            view.handle_event(
                &InputEvent::KeyDown(KeyEvent::new(KeyCode::ArrowDown, Modifiers::none())),
                bounds,
            );
        }
        assert_eq!(view.model.selected_index, 25);
        assert!(view.model.scroll_offset >= 19);

        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);
        assert!(scene.contains_text("Command Item 025"));
        assert!(!scene.contains_text("Command Item 000"));

        // Mouse wheel scrolls list further down and clicking row activates scrolled item
        view.handle_event(
            &InputEvent::ScrollWheel(ScrollEvent::new(Point::new(100.0, 100.0), 0.0, -280.0)),
            bounds,
        );
        let scrolled = view.model.scroll_offset;
        assert!(scrolled > 25);

        let first_row_y = view.list_rect(bounds).min_y() + 8.0;
        view.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(
                Point::new(100.0, first_row_y),
                MouseButton::Left,
            )),
            bounds,
        );
        assert_eq!(
            view.last_action,
            Some(PaletteAction::Execute(format!("cmd.{scrolled}")))
        );
    }

    #[test]
    fn test_quickinput_all_prefixes_separators_highlights_buttons_steps_and_text_input() {
        use rustcode_platform::render::MouseEvent;

        let mut palette = CommandPalette::new();
        palette.set_items(vec![
            PaletteItem::separator("Navigation"),
            PaletteItem::command("cmd.open", "Open File", Some("File".into()), None),
            PaletteItem::document_symbol("parse_expr", Some("Function".into()), 10, 1),
            PaletteItem::document_symbol("TokenKind", Some("Enum".into()), 20, 1),
            PaletteItem::open_editor(PathBuf::from("/w/a.rs"), "a.rs"),
            PaletteItem::extension("rust-lang.rust-analyzer", "rust-analyzer", Some("LSP".into())),
            PaletteItem::terminal("term.1", "PowerShell"),
            PaletteItem::task("task.build", "cargo build", Some("Build".into())),
            PaletteItem::debug_config("dbg.main", "Launch main"),
            PaletteItem::view("workbench.view.explorer", "Explorer"),
        ]);
        palette.set_item_buttons(
            "cmd.open",
            vec![QuickInputButton::new("pin", "pin", "Pin command")],
        );
        palette.set_step_indicator(2, 4, true, Some("Create Project".into()));

        // Verify all dynamic prefixes
        for (query, expected_mode) in [
            (">open", QuickInputMode::Command),
            (":42", QuickInputMode::Line),
            ("@parse", QuickInputMode::DocumentSymbol),
            ("@:", QuickInputMode::DocumentSymbolByKind),
            ("#sym", QuickInputMode::WorkspaceSymbol),
            ("?", QuickInputMode::Help),
            ("help ", QuickInputMode::Help),
            ("edt a", QuickInputMode::OpenEditors),
            ("ext rust", QuickInputMode::Extensions),
            ("term pow", QuickInputMode::Terminals),
            ("task build", QuickInputMode::Tasks),
            ("debug main", QuickInputMode::Debug),
            ("view exp", QuickInputMode::Views),
        ] {
            palette.set_query(query);
            assert_eq!(palette.mode, expected_mode, "prefix mismatch for '{query}'");
        }

        // `@:` groups DocumentSymbols with non-selectable Separator rows and skips separator in selection
        palette.set_query("@:");
        assert!(palette.results().iter().any(|i| i.is_separator()));
        assert!(!palette.selected_item().unwrap().is_separator());

        // `?` help mode lists prefixes; selecting one switches query
        let mut view = CommandPaletteView::new(palette);
        view.model.set_query("?edt");
        assert_eq!(view.model.mode, QuickInputMode::Help);
        let bounds = Rect::from_xywh(0.0, 0.0, 600.0, 320.0);
        view.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Enter, Modifiers::none())),
            bounds,
        );
        assert_eq!(view.model.query, "edt ");
        assert_eq!(view.model.mode, QuickInputMode::OpenEditors);

        // Match highlighting + item buttons + multi-step Back button render & click
        view.model.set_query(">open");
        assert!(!view.model.match_indices_for(0).is_empty());
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();
        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);
        assert!(scene.contains_text("Step 2 of 4"));
        assert!(scene
            .glyph_runs()
            .iter()
            .any(|r| r.bold && r.color == theme.interactive.list_highlight_fg));

        // Click Back button
        let back_r = view.back_button_rect.read().expect("back button rect");
        view.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(
                Point::new(back_r.min_x() + 4.0, back_r.min_y() + 4.0),
                MouseButton::Left,
            )),
            bounds,
        );
        assert_eq!(view.take_aux_action(), Some(QuickInputAuxAction::StepBack));

        // Click per-item action button
        let btn_r = view
            .item_button_rects
            .read()
            .first()
            .map(|(_, _, _, r)| *r)
            .expect("item button rect");
        view.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(
                Point::new(btn_r.min_x() + 4.0, btn_r.min_y() + 4.0),
                MouseButton::Left,
            )),
            bounds,
        );
        assert_eq!(
            view.take_aux_action(),
            Some(QuickInputAuxAction::ItemButtonClicked {
                item_index: 0,
                command_id: "cmd.open".to_string(),
                button_id: "pin".to_string(),
            })
        );

        // Full TextInputState editing (Ctrl+A + Backspace clears entire query)
        view.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(
                KeyCode::Char('a'),
                Modifiers {
                    ctrl: true,
                    ..Modifiers::none()
                },
            )),
            bounds,
        );
        view.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Backspace, Modifiers::none())),
            bounds,
        );
        assert_eq!(view.model.query, "");
    }
}
