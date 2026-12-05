//! Interactive Status Bar pickers (Indentation, Encoding, EOL, Language Mode) and
//! right-click Hide/Show Status Bar Item context menu.

use rustcode_editor::document::TextEncoding;
use rustcode_editor::syntax::builtin_grammars::BUILTIN_TEXTMATE_GRAMMARS;
use rustcode_platform::render::{
    Edges, FontMetrics, GlyphRun, Point, Quad, Rect, Rgba, Scene, Shadow, WorkbenchThemeStyles,
};
use serde::{Deserialize, Serialize};

/// End-of-line sequence for Status Bar display and EOL picker selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum LineEnding {
    #[default]
    Lf,
    CrLf,
}

impl LineEnding {
    pub fn label(self) -> &'static str {
        match self {
            Self::Lf => "LF",
            Self::CrLf => "CRLF",
        }
    }

    pub fn sequence(self) -> &'static str {
        match self {
            Self::Lf => "\n",
            Self::CrLf => "\r\n",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        if s.trim().eq_ignore_ascii_case("crlf") || s == "\r\n" {
            Self::CrLf
        } else {
            Self::Lf
        }
    }
}

/// Whether the Encoding picker will reopen the file from disk or save with the chosen encoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EncodingPickerMode {
    Reopen,
    Save,
}

/// Active Status Bar interactive picker kind / step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusBarPickerKind {
    Indentation,
    IndentationTabSize { insert_spaces: bool },
    EncodingAction,
    EncodingList { mode: EncodingPickerMode },
    Eol,
    LanguageMode,
}

/// Concrete action produced when a user completes a Status Bar picker selection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StatusBarPickerResult {
    IndentUsingSpaces(usize),
    IndentUsingTabs(usize),
    ConvertIndentationToSpaces,
    ConvertIndentationToTabs,
    DetectIndentation,
    ReopenWithEncoding(TextEncoding),
    SaveWithEncoding(TextEncoding),
    ChangeEol(LineEnding),
    /// `None` means Auto Detect; `Some(language_id)` selects that language mode.
    ChangeLanguageMode(Option<String>),
}

/// A single entry in a Status Bar picker list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusBarPickerItem {
    pub id: String,
    pub label: String,
    pub detail: String,
}

/// Language catalog entry combining canonical VS Code language ID and display name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LanguageModeEntry {
    pub id: String,
    pub label: String,
}

/// Human-friendly display name for a VS Code language ID.
pub fn language_display_name(lang_id: &str) -> String {
    match lang_id.trim().to_ascii_lowercase().as_str() {
        "plaintext" => "Plain Text",
        "rust" => "Rust",
        "javascript" => "JavaScript",
        "javascriptreact" => "JavaScript React",
        "typescript" => "TypeScript",
        "typescriptreact" => "TypeScript React",
        "python" => "Python",
        "json" => "JSON",
        "jsonc" => "JSON with Comments",
        "markdown" => "Markdown",
        "go" => "Go",
        "c" => "C",
        "cpp" => "C++",
        "html" => "HTML",
        "css" => "CSS",
        "scss" => "SCSS",
        "less" => "Less",
        "toml" => "TOML",
        "yaml" => "YAML",
        "csharp" => "C#",
        "java" => "Java",
        "kotlin" => "Kotlin",
        "swift" => "Swift",
        "ruby" => "Ruby",
        "php" => "PHP",
        "xml" => "XML",
        "sql" => "SQL",
        "shellscript" => "Shell Script",
        "powershell" => "PowerShell",
        "bat" => "Batch",
        "dockerfile" => "Dockerfile",
        "makefile" => "Makefile",
        "cmake" => "CMake",
        "lua" => "Lua",
        "perl" => "Perl",
        "r" => "R",
        "dart" => "Dart",
        "elixir" => "Elixir",
        "erlang" => "Erlang",
        "haskell" => "Haskell",
        "scala" => "Scala",
        "zig" => "Zig",
        "nix" => "Nix",
        "proto" => "Protocol Buffers",
        "graphql" => "GraphQL",
        "ini" => "INI",
        "properties" => "Properties",
        "diff" => "Diff",
        "latex" => "LaTeX",
        "hcl" => "Terraform / HCL",
        "solidity" => "Solidity",
        "groovy" => "Groovy",
        "ignore" => "Ignore",
        "clojure" => "Clojure",
        "fsharp" => "F#",
        "ocaml" => "OCaml",
        "objective-c" => "Objective-C",
        "objective-cpp" => "Objective-C++",
        other => return other.to_string(),
    }
    .to_string()
}

/// Returns all 58+ built-in languages sorted alphabetically by display label.
pub fn builtin_language_entries() -> Vec<LanguageModeEntry> {
    const CORE_14: &[&str] = &[
        "plaintext",
        "rust",
        "javascript",
        "typescript",
        "python",
        "json",
        "markdown",
        "go",
        "c",
        "cpp",
        "html",
        "css",
        "toml",
        "yaml",
    ];
    let mut seen = std::collections::HashSet::new();
    let mut entries = Vec::with_capacity(CORE_14.len() + BUILTIN_TEXTMATE_GRAMMARS.len());
    for &id in CORE_14 {
        if seen.insert(id.to_string()) {
            entries.push(LanguageModeEntry {
                id: id.to_string(),
                label: language_display_name(id),
            });
        }
    }
    for spec in BUILTIN_TEXTMATE_GRAMMARS {
        if seen.insert(spec.language_id.to_string()) {
            entries.push(LanguageModeEntry {
                id: spec.language_id.to_string(),
                label: language_display_name(spec.language_id),
            });
        }
    }
    entries.sort_by(|a, b| {
        a.label
            .to_ascii_lowercase()
            .cmp(&b.label.to_ascii_lowercase())
    });
    entries
}

/// Interactive dropdown/quick-pick overlay for Status Bar items.
#[derive(Debug, Clone)]
pub struct StatusBarPicker {
    pub kind: StatusBarPickerKind,
    pub title: String,
    pub items: Vec<StatusBarPickerItem>,
    pub filter_query: String,
    pub selected_index: usize,
    pub scroll_offset: usize,
}

impl StatusBarPicker {
    pub const WIDTH: f32 = 380.0;
    pub const ROW_H: f32 = 24.0;
    pub const HEADER_H: f32 = 30.0;
    pub const MAX_VISIBLE_ROWS: usize = 12;

    pub fn indentation() -> Self {
        Self {
            kind: StatusBarPickerKind::Indentation,
            title: "Select Indentation Action".to_string(),
            items: vec![
                StatusBarPickerItem {
                    id: "indent.spaces".to_string(),
                    label: "Indent Using Spaces".to_string(),
                    detail: "Change view indentation to spaces".to_string(),
                },
                StatusBarPickerItem {
                    id: "indent.tabs".to_string(),
                    label: "Indent Using Tabs".to_string(),
                    detail: "Change view indentation to tabs".to_string(),
                },
                StatusBarPickerItem {
                    id: "indent.detect".to_string(),
                    label: "Detect Indentation from Content".to_string(),
                    detail: "Infer spaces/tabs and width from active file".to_string(),
                },
                StatusBarPickerItem {
                    id: "indent.convertSpaces".to_string(),
                    label: "Convert Indentation to Spaces".to_string(),
                    detail: "Rewrite leading tabs as spaces".to_string(),
                },
                StatusBarPickerItem {
                    id: "indent.convertTabs".to_string(),
                    label: "Convert Indentation to Tabs".to_string(),
                    detail: "Rewrite leading spaces as tabs".to_string(),
                },
            ],
            filter_query: String::new(),
            selected_index: 0,
            scroll_offset: 0,
        }
    }

    pub fn indentation_tab_size(insert_spaces: bool) -> Self {
        let items = (1usize..=8)
            .map(|n| StatusBarPickerItem {
                id: format!("tabSize.{n}"),
                label: n.to_string(),
                detail: if insert_spaces {
                    format!("{n} spaces")
                } else {
                    format!("Tab width {n}")
                },
            })
            .collect();
        Self {
            kind: StatusBarPickerKind::IndentationTabSize { insert_spaces },
            title: if insert_spaces {
                "Select Space Width".to_string()
            } else {
                "Select Tab Width".to_string()
            },
            items,
            filter_query: String::new(),
            selected_index: 3, // default to 4
            scroll_offset: 0,
        }
    }

    pub fn encoding_action() -> Self {
        Self {
            kind: StatusBarPickerKind::EncodingAction,
            title: "Select Encoding Action".to_string(),
            items: vec![
                StatusBarPickerItem {
                    id: "encoding.reopen".to_string(),
                    label: "Reopen with Encoding".to_string(),
                    detail: "Reload file from disk using a specific encoding".to_string(),
                },
                StatusBarPickerItem {
                    id: "encoding.save".to_string(),
                    label: "Save with Encoding".to_string(),
                    detail: "Save active file using a specific encoding".to_string(),
                },
            ],
            filter_query: String::new(),
            selected_index: 0,
            scroll_offset: 0,
        }
    }

    pub fn encoding_list(mode: EncodingPickerMode) -> Self {
        let items = TextEncoding::all()
            .iter()
            .map(|enc| StatusBarPickerItem {
                id: enc.id().to_string(),
                label: enc.label().to_string(),
                detail: enc.id().to_string(),
            })
            .collect();
        let title = match mode {
            EncodingPickerMode::Reopen => "Select File Encoding to Reopen File".to_string(),
            EncodingPickerMode::Save => "Select File Encoding to Save with".to_string(),
        };
        Self {
            kind: StatusBarPickerKind::EncodingList { mode },
            title,
            items,
            filter_query: String::new(),
            selected_index: 0,
            scroll_offset: 0,
        }
    }

    pub fn eol() -> Self {
        Self {
            kind: StatusBarPickerKind::Eol,
            title: "Select End of Line Sequence".to_string(),
            items: vec![
                StatusBarPickerItem {
                    id: "lf".to_string(),
                    label: "LF".to_string(),
                    detail: "\\n (Unix / macOS)".to_string(),
                },
                StatusBarPickerItem {
                    id: "crlf".to_string(),
                    label: "CRLF".to_string(),
                    detail: "\\r\\n (Windows)".to_string(),
                },
            ],
            filter_query: String::new(),
            selected_index: 0,
            scroll_offset: 0,
        }
    }

    pub fn language_mode(extra_languages: &[LanguageModeEntry]) -> Self {
        let mut items = Vec::with_capacity(1 + 58 + extra_languages.len());
        items.push(StatusBarPickerItem {
            id: "auto".to_string(),
            label: "Auto Detect".to_string(),
            detail: "Infer language from file name and contents".to_string(),
        });
        let mut seen = std::collections::HashSet::new();
        for entry in builtin_language_entries() {
            if seen.insert(entry.id.clone()) {
                items.push(StatusBarPickerItem {
                    id: entry.id.clone(),
                    label: entry.label,
                    detail: entry.id,
                });
            }
        }
        for entry in extra_languages {
            if seen.insert(entry.id.clone()) {
                items.push(StatusBarPickerItem {
                    id: entry.id.clone(),
                    label: entry.label.clone(),
                    detail: entry.id.clone(),
                });
            }
        }
        Self {
            kind: StatusBarPickerKind::LanguageMode,
            title: "Select Language Mode".to_string(),
            items,
            filter_query: String::new(),
            selected_index: 0,
            scroll_offset: 0,
        }
    }

    pub fn filtered_indices(&self) -> Vec<usize> {
        let q = self.filter_query.trim().to_ascii_lowercase();
        if q.is_empty() {
            return (0..self.items.len()).collect();
        }
        self.items
            .iter()
            .enumerate()
            .filter(|(_, item)| {
                item.label.to_ascii_lowercase().contains(&q)
                    || item.detail.to_ascii_lowercase().contains(&q)
                    || item.id.to_ascii_lowercase().contains(&q)
            })
            .map(|(idx, _)| idx)
            .collect()
    }

    pub fn set_filter(&mut self, query: impl Into<String>) {
        self.filter_query = query.into();
        self.selected_index = 0;
        self.scroll_offset = 0;
    }

    pub fn push_filter_char(&mut self, ch: char) {
        self.filter_query.push(ch);
        self.selected_index = 0;
        self.scroll_offset = 0;
    }

    pub fn pop_filter_char(&mut self) {
        self.filter_query.pop();
        self.selected_index = 0;
        self.scroll_offset = 0;
    }

    pub fn move_selection(&mut self, delta: isize) {
        let count = self.filtered_indices().len();
        if count == 0 {
            self.selected_index = 0;
            self.scroll_offset = 0;
            return;
        }
        let next = if delta >= 0 {
            (self.selected_index + (delta as usize)) % count
        } else {
            let step = (-delta) as usize % count;
            (self.selected_index + count - step) % count
        };
        self.selected_index = next;
        if self.selected_index < self.scroll_offset {
            self.scroll_offset = self.selected_index;
        } else if self.selected_index >= self.scroll_offset + Self::MAX_VISIBLE_ROWS {
            self.scroll_offset = self.selected_index + 1 - Self::MAX_VISIBLE_ROWS;
        }
    }

    /// Confirm the currently selected entry. Returns:
    /// - `Some(result)` when the picker finishes with a concrete action,
    /// - `None` when the picker transitioned to a second step (e.g. EncodingAction -> EncodingList,
    ///   or IndentUsingSpaces -> IndentationTabSize) or no item is selectable.
    pub fn confirm_selected(&mut self) -> Option<StatusBarPickerResult> {
        let filtered = self.filtered_indices();
        let &item_idx = filtered.get(self.selected_index)?;
        let item = self.items[item_idx].clone();
        match self.kind {
            StatusBarPickerKind::Indentation => match item.id.as_str() {
                "indent.spaces" => {
                    *self = Self::indentation_tab_size(true);
                    None
                }
                "indent.tabs" => {
                    *self = Self::indentation_tab_size(false);
                    None
                }
                "indent.convertSpaces" => Some(StatusBarPickerResult::ConvertIndentationToSpaces),
                "indent.convertTabs" => Some(StatusBarPickerResult::ConvertIndentationToTabs),
                "indent.detect" => Some(StatusBarPickerResult::DetectIndentation),
                _ => None,
            },
            StatusBarPickerKind::IndentationTabSize { insert_spaces } => {
                let size = item
                    .id
                    .strip_prefix("tabSize.")
                    .and_then(|s| s.parse::<usize>().ok())
                    .unwrap_or(4);
                if insert_spaces {
                    Some(StatusBarPickerResult::IndentUsingSpaces(size))
                } else {
                    Some(StatusBarPickerResult::IndentUsingTabs(size))
                }
            }
            StatusBarPickerKind::EncodingAction => match item.id.as_str() {
                "encoding.reopen" => {
                    *self = Self::encoding_list(EncodingPickerMode::Reopen);
                    None
                }
                "encoding.save" => {
                    *self = Self::encoding_list(EncodingPickerMode::Save);
                    None
                }
                _ => None,
            },
            StatusBarPickerKind::EncodingList { mode } => {
                let enc = TextEncoding::all()
                    .iter()
                    .copied()
                    .find(|e| e.id() == item.id)?;
                match mode {
                    EncodingPickerMode::Reopen => {
                        Some(StatusBarPickerResult::ReopenWithEncoding(enc))
                    }
                    EncodingPickerMode::Save => {
                        Some(StatusBarPickerResult::SaveWithEncoding(enc))
                    }
                }
            }
            StatusBarPickerKind::Eol => {
                let eol = LineEnding::from_str_lossy(&item.id);
                Some(StatusBarPickerResult::ChangeEol(eol))
            }
            StatusBarPickerKind::LanguageMode => {
                if item.id == "auto" {
                    Some(StatusBarPickerResult::ChangeLanguageMode(None))
                } else {
                    Some(StatusBarPickerResult::ChangeLanguageMode(Some(item.id)))
                }
            }
        }
    }

    pub fn bounds(&self, window_bounds: Rect) -> Rect {
        let visible_rows = self
            .filtered_indices()
            .len()
            .clamp(1, Self::MAX_VISIBLE_ROWS);
        let w = Self::WIDTH.min((window_bounds.width() - 24.0).max(160.0));
        let h = (Self::HEADER_H + (visible_rows as f32) * Self::ROW_H + 8.0)
            .min((window_bounds.height() - 48.0).max(Self::HEADER_H + Self::ROW_H));
        let x = window_bounds.min_x() + ((window_bounds.width() - w) * 0.5).max(0.0);
        let y = window_bounds.min_y() + 36.0;
        Rect::from_xywh(x, y, w, h)
    }

    pub fn render(
        &self,
        window_bounds: Rect,
        theme: &WorkbenchThemeStyles,
        font: &FontMetrics,
        scene: &mut Scene,
    ) {
        if !window_bounds.is_finite_positive() {
            return;
        }
        let rect = self.bounds(window_bounds);
        scene.push_shadow(Shadow {
            bounds: rect,
            offset: Point::new(0.0, 4.0),
            blur: 14.0,
            spread: 0.0,
            color: Rgba::new(0.0, 0.0, 0.0, 0.45),
        });
        scene.push_finite_quad(
            Quad::new(rect)
                .with_background(theme.command_palette_bg)
                .with_border_edges(theme.command_palette_border, Edges::all(1.0)),
        );

        let header_rect = Rect::from_xywh(
            rect.min_x() + 6.0,
            rect.min_y() + 4.0,
            (rect.width() - 12.0).max(0.0),
            Self::HEADER_H - 6.0,
        );
        scene.push_finite_quad(
            Quad::new(header_rect)
                .with_background(theme.widgets.input_bg)
                .with_border(theme.activity_bar_active_border, 1.0),
        );
        let header_text = if self.filter_query.is_empty() {
            self.title.clone()
        } else {
            self.filter_query.clone()
        };
        let header_fg = if self.filter_query.is_empty() {
            theme.breadcrumb_fg
        } else {
            theme.command_palette_fg
        };
        let hy = header_rect.min_y() + ((header_rect.height() - font.line_height) * 0.5).max(0.0);
        scene.push_finite_text(
            GlyphRun::new(
                header_text,
                Point::new(header_rect.min_x() + 6.0, hy),
                header_rect,
                header_fg,
                font.font_size,
            )
            .with_font_metrics(font),
        );

        let filtered = self.filtered_indices();
        let mut y = rect.min_y() + Self::HEADER_H + 2.0;
        for (vis_offset, &item_idx) in filtered
            .iter()
            .skip(self.scroll_offset)
            .take(Self::MAX_VISIBLE_ROWS)
            .enumerate()
        {
            let flat_idx = self.scroll_offset + vis_offset;
            let row_rect = Rect::from_xywh(rect.min_x() + 2.0, y, rect.width() - 4.0, Self::ROW_H);
            if flat_idx == self.selected_index {
                scene.push_finite_quad(
                    Quad::new(row_rect).with_background(theme.command_palette_selected_bg),
                );
            }
            let item = &self.items[item_idx];
            let ty = y + ((Self::ROW_H - font.line_height) * 0.5).max(0.0);
            scene.push_finite_text(
                GlyphRun::new(
                    item.label.clone(),
                    Point::new(row_rect.min_x() + 8.0, ty),
                    row_rect,
                    theme.command_palette_fg,
                    font.font_size,
                )
                .with_font_metrics(font),
            );
            if !item.detail.is_empty() {
                let dw = font.text_width_sized(&item.detail, font.font_size * 0.85);
                let dx = (row_rect.max_x() - dw - 8.0).max(row_rect.min_x() + 140.0);
                scene.push_finite_text(
                    GlyphRun::new(
                        item.detail.clone(),
                        Point::new(dx, ty),
                        row_rect,
                        theme.breadcrumb_fg,
                        font.font_size * 0.85,
                    )
                    .with_font_metrics(font),
                );
            }
            y += Self::ROW_H;
        }
    }
}

/// Entry inside the right-click Status Bar hide/show context menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusBarContextMenuEntry {
    pub item_id: String,
    pub label: String,
    pub visible: bool,
}

/// Right-click context menu on the Status Bar allowing users to hide/show individual items.
#[derive(Debug, Clone)]
pub struct StatusBarContextMenu {
    pub anchor: Point,
    pub entries: Vec<StatusBarContextMenuEntry>,
    pub hovered_index: Option<usize>,
}

impl StatusBarContextMenu {
    pub const WIDTH: f32 = 240.0;
    pub const ROW_H: f32 = 24.0;

    pub fn bounds(&self, window_bounds: Rect) -> Rect {
        let w = Self::WIDTH.min(window_bounds.width().max(120.0));
        let h = ((self.entries.len().max(1) as f32) * Self::ROW_H + 8.0)
            .min((window_bounds.height() - 16.0).max(Self::ROW_H));
        let x = self
            .anchor
            .x
            .min((window_bounds.max_x() - w - 4.0).max(window_bounds.min_x()))
            .max(window_bounds.min_x() + 4.0);
        // Open upwards above the bottom status bar if there isn't room below.
        let y = if self.anchor.y + h <= window_bounds.max_y() {
            self.anchor.y
        } else {
            (self.anchor.y - h).max(window_bounds.min_y() + 4.0)
        };
        Rect::from_xywh(x, y, w, h)
    }

    pub fn row_index_at(&self, pos: Point, window_bounds: Rect) -> Option<usize> {
        let rect = self.bounds(window_bounds);
        if !rect.contains(pos) {
            return None;
        }
        let rel_y = pos.y - (rect.min_y() + 4.0);
        if rel_y < 0.0 {
            return None;
        }
        let idx = (rel_y / Self::ROW_H).floor() as usize;
        (idx < self.entries.len()).then_some(idx)
    }

    pub fn render(
        &self,
        window_bounds: Rect,
        theme: &WorkbenchThemeStyles,
        font: &FontMetrics,
        scene: &mut Scene,
    ) {
        if !window_bounds.is_finite_positive() {
            return;
        }
        let rect = self.bounds(window_bounds);
        scene.push_shadow(Shadow {
            bounds: rect,
            offset: Point::new(0.0, -2.0),
            blur: 10.0,
            spread: 0.0,
            color: Rgba::new(0.0, 0.0, 0.0, 0.4),
        });
        scene.push_finite_quad(
            Quad::new(rect)
                .with_background(theme.command_palette_bg)
                .with_border_edges(theme.command_palette_border, Edges::all(1.0)),
        );
        let mut y = rect.min_y() + 4.0;
        for (idx, entry) in self.entries.iter().enumerate() {
            if y + Self::ROW_H > rect.max_y() + 1.0 {
                break;
            }
            let row_rect = Rect::from_xywh(rect.min_x() + 2.0, y, rect.width() - 4.0, Self::ROW_H);
            if self.hovered_index == Some(idx) {
                scene.push_finite_quad(
                    Quad::new(row_rect).with_background(theme.command_palette_selected_bg),
                );
            }
            let prefix = if entry.visible { "✓ " } else { "   " };
            let ty = y + ((Self::ROW_H - font.line_height) * 0.5).max(0.0);
            scene.push_finite_text(
                GlyphRun::new(
                    format!("{prefix}{}", entry.label),
                    Point::new(row_rect.min_x() + 8.0, ty),
                    row_rect,
                    theme.command_palette_fg,
                    font.font_size,
                )
                .with_font_metrics(font),
            );
            y += Self::ROW_H;
        }
    }
}
