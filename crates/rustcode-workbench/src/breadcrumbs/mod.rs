//! Editor breadcrumbs bar showing workspace-relative path, enclosing symbol hierarchy,
//! and clickable sibling picker dropdowns (`Ctrl+Shift+.`).

use crate::search::{document_symbol_end_lines, search_document_symbols};
use crate::workspace::Workspace;
use parking_lot::RwLock;
use rustcode_platform::render::{
    measure_label_width, push_label_glyph_runs, CursorShape, Edges, EventResult, FileIcons,
    FontMetrics, GlyphRun, InputEvent, KeyCode, MouseButton, Point, Quad, Rect, Rgba, Scene,
    Shadow, View, WorkbenchThemeStyles, FILE_ICON_ADVANCE,
};
use rustcode_protocols::lsp::types::SymbolKind;
use std::path::{Component, Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BreadcrumbKind {
    Workspace,
    Folder,
    File,
    Symbol(SymbolKind),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BreadcrumbItem {
    pub label: String,
    pub kind: BreadcrumbKind,
    pub path: Option<PathBuf>,
    pub line: Option<usize>,
    pub column: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BreadcrumbsAction {
    SelectItem { index: usize, item: BreadcrumbItem },
    NavigateToFile(PathBuf),
    NavigateToSymbol {
        path: Option<PathBuf>,
        line: usize,
        column: usize,
    },
}

/// Cached document symbol used to populate symbol breadcrumb sibling/child pickers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BreadcrumbCachedSymbol {
    pub name: String,
    pub kind: SymbolKind,
    pub container_name: Option<String>,
    pub path: Option<PathBuf>,
    pub line: usize,
    pub column: usize,
}

/// A single row displayed inside a Breadcrumb sibling picker dropdown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BreadcrumbPickerEntry {
    pub label: String,
    pub kind: BreadcrumbKind,
    pub path: Option<PathBuf>,
    pub line: Option<usize>,
    pub column: Option<usize>,
    pub is_current: bool,
    pub detail: Option<String>,
}

/// Interactive dropdown state for a clicked or `Ctrl+Shift+.`-focused breadcrumb segment.
#[derive(Debug, Clone, Default)]
pub struct BreadcrumbPickerState {
    pub open: bool,
    pub anchor_index: usize,
    pub entries: Vec<BreadcrumbPickerEntry>,
    pub selected_index: usize,
    pub scroll_offset: usize,
    pub filter_query: String,
}

impl BreadcrumbPickerState {
    pub const WIDTH: f32 = 280.0;
    pub const ROW_H: f32 = 22.0;
    pub const FILTER_H: f32 = 24.0;
    pub const MAX_VISIBLE_ROWS: usize = 12;

    pub fn filtered_indices(&self) -> Vec<usize> {
        let q = self.filter_query.trim().to_ascii_lowercase();
        if q.is_empty() {
            return (0..self.entries.len()).collect();
        }
        self.entries
            .iter()
            .enumerate()
            .filter(|(_, e)| {
                let lower = e.label.to_ascii_lowercase();
                if lower.contains(&q) {
                    return true;
                }
                // Subsequence match fallback
                let mut chars = q.chars().peekable();
                for c in lower.chars() {
                    if chars.peek() == Some(&c) {
                        chars.next();
                    }
                }
                chars.peek().is_none()
            })
            .map(|(idx, _)| idx)
            .collect()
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

    pub fn selected_entry(&self) -> Option<&BreadcrumbPickerEntry> {
        let filtered = self.filtered_indices();
        let &raw_idx = filtered.get(self.selected_index)?;
        self.entries.get(raw_idx)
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

    pub fn close(&mut self) {
        self.open = false;
        self.entries.clear();
        self.filter_query.clear();
        self.selected_index = 0;
        self.scroll_offset = 0;
    }
}

pub struct BreadcrumbsBar {
    pub items: Vec<BreadcrumbItem>,
    pub selected_index: Option<usize>,
    pub item_bounds: RwLock<Vec<(usize, Rect)>>,
    pub last_action: Option<BreadcrumbsAction>,
    last_font: RwLock<FontMetrics>,
    pub file_icons: FileIcons,
    /// Open sibling/child picker dropdown state.
    pub picker: BreadcrumbPickerState,
    /// Document outline symbols cached during `update(...)` for symbol sibling pickers.
    pub cached_symbols: Vec<BreadcrumbCachedSymbol>,
}

impl Default for BreadcrumbsBar {
    fn default() -> Self {
        Self::new()
    }
}

impl BreadcrumbsBar {
    pub fn new() -> Self {
        Self {
            items: Vec::new(),
            selected_index: None,
            item_bounds: RwLock::new(Vec::new()),
            last_action: None,
            last_font: RwLock::new(FontMetrics::default_monospace()),
            file_icons: FileIcons::default(),
            picker: BreadcrumbPickerState::default(),
            cached_symbols: Vec::new(),
        }
    }

    pub fn clear(&mut self) {
        self.items.clear();
        self.selected_index = None;
        self.item_bounds.write().clear();
        self.picker.close();
        self.cached_symbols.clear();
    }

    pub fn is_picker_open(&self) -> bool {
        self.picker.open
    }

    pub fn close_picker(&mut self) {
        self.picker.close();
    }

    /// Focus breadcrumbs and open the sibling picker (`Ctrl+Shift+.`), defaulting to the
    /// last segment when `index` is `None`.
    pub fn focus_and_open_picker(&mut self, index: Option<usize>) -> bool {
        if self.items.is_empty() {
            return false;
        }
        let target = index
            .unwrap_or_else(|| self.selected_index.unwrap_or(self.items.len() - 1))
            .min(self.items.len() - 1);
        self.open_picker_for_index(target)
    }

    /// Populate and open the sibling picker dropdown anchored at breadcrumb segment `index`.
    pub fn open_picker_for_index(&mut self, index: usize) -> bool {
        let Some(item) = self.items.get(index).cloned() else {
            return false;
        };
        self.selected_index = Some(index);
        let entries = self.build_picker_entries_for_item(&item);
        let current_idx = entries.iter().position(|e| e.is_current).unwrap_or(0);
        let max_scroll = entries
            .len()
            .saturating_sub(BreadcrumbPickerState::MAX_VISIBLE_ROWS);
        let scroll_offset = current_idx
            .saturating_sub(BreadcrumbPickerState::MAX_VISIBLE_ROWS / 2)
            .min(max_scroll);
        self.picker = BreadcrumbPickerState {
            open: true,
            anchor_index: index,
            entries,
            selected_index: current_idx,
            scroll_offset,
            filter_query: String::new(),
        };
        true
    }

    fn list_directory_entries(
        dir: &Path,
        current_path: Option<&Path>,
    ) -> Vec<BreadcrumbPickerEntry> {
        let Ok(read_dir) = std::fs::read_dir(dir) else {
            return Vec::new();
        };
        let mut entries: Vec<(bool, String, PathBuf)> = read_dir
            .filter_map(|e| e.ok())
            .map(|e| {
                let p = e.path();
                let is_dir = e.file_type().map(|ft| ft.is_dir()).unwrap_or(false);
                let name = e.file_name().to_string_lossy().into_owned();
                (is_dir, name, p)
            })
            .filter(|(_, name, _)| name != ".git" && name != "node_modules" && name != "target")
            .collect();

        entries.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| a.1.to_ascii_lowercase().cmp(&b.1.to_ascii_lowercase()))
        });

        entries
            .into_iter()
            .map(|(is_dir, name, path)| {
                let is_current = current_path
                    .is_some_and(|cur| rustcode_platform::paths_equivalent(&path, cur));
                BreadcrumbPickerEntry {
                    label: name,
                    kind: if is_dir {
                        BreadcrumbKind::Folder
                    } else {
                        BreadcrumbKind::File
                    },
                    path: Some(path),
                    line: None,
                    column: None,
                    is_current,
                    detail: None,
                }
            })
            .collect()
    }

    fn build_picker_entries_for_item(&self, item: &BreadcrumbItem) -> Vec<BreadcrumbPickerEntry> {
        match item.kind {
            BreadcrumbKind::Workspace => {
                if let Some(dir) = item.path.as_deref() {
                    Self::list_directory_entries(dir, None)
                } else {
                    Vec::new()
                }
            }
            BreadcrumbKind::Folder | BreadcrumbKind::File => {
                if let Some(path) = item.path.as_deref() {
                    if let Some(parent) = path.parent() {
                        return Self::list_directory_entries(parent, Some(path));
                    }
                }
                Vec::new()
            }
            BreadcrumbKind::Symbol(_) => {
                if self.cached_symbols.is_empty() {
                    return Vec::new();
                }
                let matched = self.cached_symbols.iter().find(|s| {
                    s.name == item.label && item.line.is_none_or(|l| s.line == l)
                });
                let target_container = matched.and_then(|s| s.container_name.clone());

                // Include siblings sharing the same container plus direct children when clicking a container symbol.
                let mut list: Vec<&BreadcrumbCachedSymbol> = self
                    .cached_symbols
                    .iter()
                    .filter(|s| {
                        s.container_name == target_container
                            || s.container_name.as_deref() == Some(item.label.as_str())
                    })
                    .collect();
                if list.is_empty() {
                    list = self.cached_symbols.iter().collect();
                }
                list.into_iter()
                    .map(|sym| {
                        let is_current = sym.name == item.label
                            && item.line.is_none_or(|l| sym.line == l);
                        BreadcrumbPickerEntry {
                            label: sym.name.clone(),
                            kind: BreadcrumbKind::Symbol(sym.kind),
                            path: sym.path.clone(),
                            line: Some(sym.line),
                            column: Some(sym.column),
                            is_current,
                            detail: sym.container_name.clone(),
                        }
                    })
                    .collect()
            }
        }
    }

    /// Confirm the currently selected entry inside the open sibling picker dropdown.
    pub fn confirm_picker_selection(&mut self) -> Option<BreadcrumbsAction> {
        let entry = self.picker.selected_entry()?.clone();
        match entry.kind {
            BreadcrumbKind::Folder | BreadcrumbKind::Workspace => {
                if let Some(dir) = entry.path.as_deref() {
                    let children = Self::list_directory_entries(dir, None);
                    if !children.is_empty() {
                        self.picker.entries = children;
                        self.picker.selected_index = 0;
                        self.picker.scroll_offset = 0;
                        self.picker.filter_query.clear();
                        return None;
                    }
                }
                let idx = self.picker.anchor_index;
                self.picker.close();
                let act = BreadcrumbsAction::SelectItem {
                    index: idx,
                    item: BreadcrumbItem {
                        label: entry.label,
                        kind: entry.kind,
                        path: entry.path,
                        line: entry.line,
                        column: entry.column,
                    },
                };
                self.last_action = Some(act.clone());
                Some(act)
            }
            BreadcrumbKind::File => {
                self.picker.close();
                if let Some(path) = entry.path {
                    let act = BreadcrumbsAction::NavigateToFile(path);
                    self.last_action = Some(act.clone());
                    Some(act)
                } else {
                    None
                }
            }
            BreadcrumbKind::Symbol(_) => {
                self.picker.close();
                let act = BreadcrumbsAction::NavigateToSymbol {
                    path: entry.path,
                    line: entry.line.unwrap_or(0),
                    column: entry.column.unwrap_or(0),
                };
                self.last_action = Some(act.clone());
                Some(act)
            }
        }
    }

    pub fn update(
        &mut self,
        uri: &str,
        title: &str,
        workspace: Option<&Workspace>,
        content_and_cursor: Option<(&str, usize)>,
    ) {
        self.items.clear();
        self.selected_index = None;
        self.item_bounds.write().clear();
        self.cached_symbols.clear();

        // Special non-file URIs such as rustcode://settings, untitled://..., or untitled:Untitled-1
        if (uri.contains("://") && !rustcode_platform::is_file_uri(uri))
            || uri.starts_with("untitled:")
        {
            let label = if title.is_empty() { uri } else { title };
            self.items.push(BreadcrumbItem {
                label: label.to_string(),
                kind: BreadcrumbKind::File,
                path: None,
                line: None,
                column: None,
            });
            return;
        }

        let path_buf = rustcode_platform::file_uri_to_path(uri);
        let path = path_buf.as_path();
        let clean = path_buf.to_string_lossy();

        if let Some((ws, folder)) =
            workspace.and_then(|ws| ws.get_folder_for_path(path).map(|f| (ws, f)))
        {
            // VS Code (`breadcrumbsModel.ts` `WorkbenchState.WORKSPACE`): prepend the workspace
            // folder segment ONLY in a multi-root workspace (`folders.len() > 1`).
            let include_workspace_folder = ws.is_multi_root();
            if include_workspace_folder {
                self.items.push(BreadcrumbItem {
                    label: folder.name.clone(),
                    kind: BreadcrumbKind::Workspace,
                    path: Some(folder.path.clone()),
                    line: None,
                    column: None,
                });
            }

            if let Some(rel) = folder.relative_path(path) {
                let comps: Vec<_> = rel
                    .components()
                    .filter_map(|c| match c {
                        Component::Normal(s) => Some(s),
                        _ => None,
                    })
                    .collect();

                if comps.is_empty() && !include_workspace_folder {
                    self.items.push(BreadcrumbItem {
                        label: folder.name.clone(),
                        kind: BreadcrumbKind::Workspace,
                        path: Some(folder.path.clone()),
                        line: None,
                        column: None,
                    });
                } else {
                    let mut accum = folder.path.clone();
                    for (idx, comp) in comps.iter().enumerate() {
                        accum.push(comp);
                        let kind = if idx + 1 < comps.len() {
                            BreadcrumbKind::Folder
                        } else {
                            BreadcrumbKind::File
                        };
                        self.items.push(BreadcrumbItem {
                            label: comp.to_string_lossy().to_string(),
                            kind,
                            path: Some(accum.clone()),
                            line: None,
                            column: None,
                        });
                    }
                }
            } else {
                let label = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or(title)
                    .to_string();
                self.items.push(BreadcrumbItem {
                    label,
                    kind: BreadcrumbKind::File,
                    path: Some(path.to_path_buf()),
                    line: None,
                    column: None,
                });
            }
        } else {
            let comps: Vec<_> = path
                .components()
                .filter_map(|c| match c {
                    Component::Normal(s) => Some(s),
                    _ => None,
                })
                .collect();

            if comps.is_empty() {
                let label = if title.is_empty() {
                    clean.as_ref()
                } else {
                    title
                };
                self.items.push(BreadcrumbItem {
                    label: label.to_string(),
                    kind: BreadcrumbKind::File,
                    path: Some(path.to_path_buf()),
                    line: None,
                    column: None,
                });
            } else {
                let mut accum = PathBuf::new();
                for comp in path.components() {
                    match comp {
                        Component::Prefix(p) => accum.push(p.as_os_str()),
                        Component::RootDir => accum.push(comp.as_os_str()),
                        _ => break,
                    }
                }
                for (idx, comp) in comps.iter().enumerate() {
                    accum.push(comp);
                    let kind = if idx + 1 < comps.len() {
                        BreadcrumbKind::Folder
                    } else {
                        BreadcrumbKind::File
                    };
                    self.items.push(BreadcrumbItem {
                        label: comp.to_string_lossy().to_string(),
                        kind,
                        path: Some(accum.clone()),
                        line: None,
                        column: None,
                    });
                }
            }
        }

        if let Some((content, cursor_line)) = content_and_cursor {
            let symbols = search_document_symbols(content, path);
            self.cached_symbols = symbols
                .iter()
                .map(|s| BreadcrumbCachedSymbol {
                    name: s.name.clone(),
                    kind: s.kind,
                    container_name: s.container_name.clone(),
                    path: Some(path.to_path_buf()),
                    line: s.location.range.start.line as usize,
                    column: s.location.range.start.character as usize,
                })
                .collect();

            // The innermost symbol whose whole range holds the cursor, as VS Code picks
            // it; a line after a function or class is outside it.
            let end_lines = document_symbol_end_lines(content, path, &symbols);
            if let Some(sym) = symbols
                .iter()
                .zip(&end_lines)
                .filter(|(s, end)| {
                    (s.location.range.start.line as usize) <= cursor_line && cursor_line <= **end
                })
                .max_by_key(|(s, _)| s.location.range.start.line)
                .map(|(s, _)| s)
            {
                if let Some(container) = &sym.container_name {
                    if container != &sym.name {
                        if let Some(c_sym) = symbols.iter().rfind(|s| {
                            s.name == *container
                                && s.location.range.start.line <= sym.location.range.start.line
                        }) {
                            self.items.push(BreadcrumbItem {
                                label: c_sym.name.clone(),
                                kind: BreadcrumbKind::Symbol(c_sym.kind),
                                path: Some(path.to_path_buf()),
                                line: Some(c_sym.location.range.start.line as usize),
                                column: Some(c_sym.location.range.start.character as usize),
                            });
                        } else {
                            self.items.push(BreadcrumbItem {
                                label: container.clone(),
                                kind: BreadcrumbKind::Symbol(SymbolKind::Struct),
                                path: Some(path.to_path_buf()),
                                line: Some(sym.location.range.start.line as usize),
                                column: Some(0),
                            });
                        }
                    }
                }
                self.items.push(BreadcrumbItem {
                    label: sym.name.clone(),
                    kind: BreadcrumbKind::Symbol(sym.kind),
                    path: Some(path.to_path_buf()),
                    line: Some(sym.location.range.start.line as usize),
                    column: Some(sym.location.range.start.character as usize),
                });
            }
        }
    }

    pub fn compute_item_rects(&self, bounds: Rect, font: &FontMetrics) -> Vec<(usize, Rect)> {
        let mut rects = Vec::new();
        if !bounds.is_finite_positive() || !font.is_finite() {
            return rects;
        }
        let mut cur_x = bounds.min_x() + 10.0;
        if !cur_x.is_finite() {
            return rects;
        }
        let item_font_size = font.font_size * 0.9;
        let sep_w = font.text_width_sized(" > ", item_font_size);
        for (idx, item) in self.items.iter().enumerate() {
            if !cur_x.is_finite() || cur_x >= bounds.max_x() - 4.0 {
                break;
            }
            let icon_w = match item.kind {
                BreadcrumbKind::File if self.file_icons.enabled() => FILE_ICON_ADVANCE,
                BreadcrumbKind::Workspace | BreadcrumbKind::Folder
                    if self.file_icons.has_folder_icons() =>
                {
                    FILE_ICON_ADVANCE
                }
                _ => 0.0,
            };
            let label_w =
                icon_w + measure_label_width(&item.label, font, item_font_size).max(8.0);
            let clamped_w = label_w.min((bounds.max_x() - cur_x).max(0.0));
            let rect = Rect::from_xywh(cur_x, bounds.min_y(), clamped_w, bounds.height());
            if !rect.is_finite() {
                break;
            }
            rects.push((idx, rect));
            cur_x += label_w + sep_w;
        }
        rects
    }

    /// Compute the viewport-clamped dropdown overlay rectangle for the open sibling picker.
    pub fn picker_rect(
        &self,
        bar_bounds: Rect,
        window_bounds: Rect,
        font: &FontMetrics,
    ) -> Option<Rect> {
        if !self.picker.open || !bar_bounds.is_finite_positive() {
            return None;
        }
        let rects = self.compute_item_rects(bar_bounds, font);
        let anchor = rects
            .iter()
            .find(|(idx, _)| *idx == self.picker.anchor_index)
            .map(|(_, r)| *r)
            .unwrap_or(bar_bounds);

        let visible_rows = self
            .picker
            .filtered_indices()
            .len()
            .clamp(1, BreadcrumbPickerState::MAX_VISIBLE_ROWS);
        let filter_h = if self.picker.filter_query.is_empty() {
            0.0
        } else {
            BreadcrumbPickerState::FILTER_H
        };
        let w = BreadcrumbPickerState::WIDTH.min(window_bounds.width().max(160.0));
        let raw_h = filter_h + (visible_rows as f32) * BreadcrumbPickerState::ROW_H + 8.0;
        let x = anchor
            .min_x()
            .min((window_bounds.max_x() - w - 4.0).max(window_bounds.min_x()))
            .max(window_bounds.min_x() + 4.0);
        let y = bar_bounds.max_y() + 1.0;
        let h = raw_h.min((window_bounds.max_y() - y - 4.0).max(BreadcrumbPickerState::ROW_H));
        Some(Rect::from_xywh(x, y, w, h))
    }

    /// Render the clickable sibling picker dropdown overlay into `scene`.
    pub fn render_picker(
        &self,
        bar_bounds: Rect,
        window_bounds: Rect,
        theme: &WorkbenchThemeStyles,
        font: &FontMetrics,
        scene: &mut Scene,
    ) {
        let Some(rect) = self.picker_rect(bar_bounds, window_bounds, font) else {
            return;
        };

        scene.push_shadow(Shadow {
            bounds: rect,
            offset: Point::new(0.0, 3.0),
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
        if !self.picker.filter_query.is_empty() {
            let filter_rect = Rect::from_xywh(
                rect.min_x() + 4.0,
                y,
                (rect.width() - 8.0).max(0.0),
                BreadcrumbPickerState::FILTER_H - 4.0,
            );
            scene.push_finite_quad(
                Quad::new(filter_rect)
                    .with_background(theme.widgets.input_bg)
                    .with_border(theme.activity_bar_active_border, 1.0),
            );
            let fy =
                filter_rect.min_y() + ((filter_rect.height() - font.line_height) * 0.5).max(0.0);
            scene.push_finite_text(
                GlyphRun::new(
                    self.picker.filter_query.clone(),
                    Point::new(filter_rect.min_x() + 6.0, fy),
                    filter_rect,
                    theme.command_palette_fg,
                    font.font_size * 0.9,
                )
                .with_font_metrics(font),
            );
            y += BreadcrumbPickerState::FILTER_H;
        }

        let filtered = self.picker.filtered_indices();
        if filtered.is_empty() {
            let empty_y = y + ((BreadcrumbPickerState::ROW_H - font.line_height) * 0.5).max(0.0);
            scene.push_finite_text(
                GlyphRun::new(
                    "No matching items".to_string(),
                    Point::new(rect.min_x() + 10.0, empty_y),
                    rect,
                    theme.breadcrumb_fg,
                    font.font_size * 0.9,
                )
                .with_font_metrics(font),
            );
            return;
        }

        let item_font_size = font.font_size * 0.9;
        for (vis_idx, &entry_idx) in filtered
            .iter()
            .skip(self.picker.scroll_offset)
            .take(BreadcrumbPickerState::MAX_VISIBLE_ROWS)
            .enumerate()
        {
            let flat_idx = self.picker.scroll_offset + vis_idx;
            let Some(entry) = self.picker.entries.get(entry_idx) else {
                continue;
            };
            let row_rect = Rect::from_xywh(
                rect.min_x() + 2.0,
                y,
                rect.width() - 4.0,
                BreadcrumbPickerState::ROW_H,
            );
            if flat_idx == self.picker.selected_index {
                scene.push_finite_quad(
                    Quad::new(row_rect).with_background(theme.command_palette_selected_bg),
                );
            }
            let ty = y + ((BreadcrumbPickerState::ROW_H - font.line_height) * 0.5).max(0.0);
            let fg = if entry.is_current || flat_idx == self.picker.selected_index {
                theme.breadcrumb_focus_fg
            } else {
                theme.command_palette_fg
            };
            let prefix = match entry.kind {
                BreadcrumbKind::Folder | BreadcrumbKind::Workspace => "$(folder) ",
                BreadcrumbKind::File => "$(file) ",
                BreadcrumbKind::Symbol(_) => "$(symbol-method) ",
            };
            let _ = push_label_glyph_runs(
                scene,
                &format!("{prefix}{}", entry.label),
                Point::new(row_rect.min_x() + 8.0, ty),
                row_rect,
                font,
                item_font_size,
                fg,
                entry.is_current,
                false,
                false,
            );
            y += BreadcrumbPickerState::ROW_H;
        }
    }

    pub fn cursor_shape_at_with_overlay(
        &self,
        pos: Point,
        bar_bounds: Rect,
        window_bounds: Rect,
    ) -> CursorShape {
        let font = self.last_font.read().clone();
        if let Some(pr) = self.picker_rect(bar_bounds, window_bounds, &font) {
            if pr.contains(pos) {
                return CursorShape::Pointer;
            }
        }
        if bar_bounds.is_finite_positive() && bar_bounds.contains(pos) {
            CursorShape::Pointer
        } else {
            CursorShape::Default
        }
    }

    /// Dispatch input events for both the Breadcrumbs bar AND its open sibling picker overlay
    /// (including `Ctrl+Shift+.`, filter-on-type, Up/Down/Left/Right/Enter/Esc, and clicks).
    pub fn handle_event_with_overlay(
        &mut self,
        event: &InputEvent,
        bar_bounds: Rect,
        window_bounds: Rect,
    ) -> EventResult {
        // Global shortcut `Ctrl+Shift+.` opens & focuses the breadcrumb picker.
        if let InputEvent::KeyDown(k) = event {
            if (k.modifiers.ctrl || k.modifiers.meta)
                && k.modifiers.shift
                && matches!(k.key, KeyCode::Char('.') | KeyCode::Char('>'))
                && self.focus_and_open_picker(None)
            {
                return EventResult::Consumed;
            }
        }

        if self.picker.open {
            let font = self.last_font.read().clone();
            match event {
                InputEvent::KeyDown(k) => match k.key {
                    KeyCode::Escape => {
                        if !self.picker.filter_query.is_empty() {
                            self.picker.filter_query.clear();
                            self.picker.selected_index = 0;
                            self.picker.scroll_offset = 0;
                        } else {
                            self.picker.close();
                        }
                        return EventResult::Consumed;
                    }
                    KeyCode::ArrowDown => {
                        self.picker.move_selection(1);
                        return EventResult::Consumed;
                    }
                    KeyCode::ArrowUp => {
                        self.picker.move_selection(-1);
                        return EventResult::Consumed;
                    }
                    KeyCode::ArrowLeft if !self.items.is_empty() => {
                        let prev = self.picker.anchor_index.saturating_sub(1);
                        self.open_picker_for_index(prev);
                        return EventResult::Consumed;
                    }
                    KeyCode::ArrowRight if !self.items.is_empty() => {
                        let next = (self.picker.anchor_index + 1).min(self.items.len() - 1);
                        self.open_picker_for_index(next);
                        return EventResult::Consumed;
                    }
                    KeyCode::Enter => {
                        let _ = self.confirm_picker_selection();
                        return EventResult::Consumed;
                    }
                    KeyCode::Backspace => {
                        self.picker.pop_filter_char();
                        return EventResult::Consumed;
                    }
                    KeyCode::Space if !k.modifiers.ctrl && !k.modifiers.alt && !k.modifiers.meta => {
                        self.picker.push_filter_char(' ');
                        return EventResult::Consumed;
                    }
                    KeyCode::Char(ch)
                        if !k.modifiers.ctrl && !k.modifiers.alt && !k.modifiers.meta =>
                    {
                        if let Some(text) = k.text.as_deref().filter(|s| !s.is_empty()) {
                            for c in text.chars() {
                                self.picker.push_filter_char(c);
                            }
                        } else {
                            self.picker.push_filter_char(ch);
                        }
                        return EventResult::Consumed;
                    }
                    _ => return EventResult::Consumed,
                },
                InputEvent::MouseMove(mm) => {
                    if let Some(pr) = self.picker_rect(bar_bounds, window_bounds, &font) {
                        if pr.contains(mm.position) {
                            let filter_h = if self.picker.filter_query.is_empty() {
                                0.0
                            } else {
                                BreadcrumbPickerState::FILTER_H
                            };
                            let rel_y = mm.position.y - (pr.min_y() + 4.0 + filter_h);
                            if rel_y >= 0.0 {
                                let row = (rel_y / BreadcrumbPickerState::ROW_H).floor() as usize;
                                let idx = self.picker.scroll_offset + row;
                                if idx < self.picker.filtered_indices().len() {
                                    self.picker.selected_index = idx;
                                }
                            }
                            return EventResult::Consumed;
                        }
                    }
                }
                InputEvent::MouseDown(mouse) if mouse.button == MouseButton::Left => {
                    if let Some(pr) = self.picker_rect(bar_bounds, window_bounds, &font) {
                        if pr.contains(mouse.position) {
                            let filter_h = if self.picker.filter_query.is_empty() {
                                0.0
                            } else {
                                BreadcrumbPickerState::FILTER_H
                            };
                            let rel_y = mouse.position.y - (pr.min_y() + 4.0 + filter_h);
                            if rel_y >= 0.0 {
                                let row = (rel_y / BreadcrumbPickerState::ROW_H).floor() as usize;
                                let idx = self.picker.scroll_offset + row;
                                if idx < self.picker.filtered_indices().len() {
                                    self.picker.selected_index = idx;
                                    let _ = self.confirm_picker_selection();
                                }
                            }
                            return EventResult::Consumed;
                        }
                    }
                    if !bar_bounds.contains(mouse.position) {
                        self.picker.close();
                        return EventResult::Consumed;
                    }
                }
                _ => {}
            }
        }

        self.handle_event(event, bar_bounds)
    }
}

impl View for BreadcrumbsBar {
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

        scene.push_quad(
            Quad::new(bounds)
                .with_background(theme.breadcrumb_bg)
                .with_border_edges(theme.tab_border, Edges::new(0.0, 0.0, 1.0, 0.0)),
        );

        let rects = self.compute_item_rects(bounds, font);
        *self.item_bounds.write() = rects.clone();

        let text_y = bounds.min_y() + ((bounds.height() - font.line_height) / 2.0).max(0.0);
        let item_font_size = font.font_size * 0.9;
        let sep_w = font.text_width_sized(" > ", item_font_size);
        let total = rects.len();

        scene.push_clip(bounds);
        for (pos_idx, (item_idx, rect)) in rects.iter().enumerate() {
            if let Some(item) = self.items.get(*item_idx) {
                let is_last = *item_idx + 1 == self.items.len();
                let is_selected = self.selected_index == Some(*item_idx);
                let fg = if is_last || is_selected {
                    theme.breadcrumb_focus_fg
                } else {
                    theme.breadcrumb_fg
                };

                let icon_w = match item.kind {
                    BreadcrumbKind::File => self.file_icons.push(
                        scene,
                        &item.label,
                        Point::new(rect.min_x(), text_y),
                        font.line_height,
                        item_font_size,
                        fg,
                    ),
                    BreadcrumbKind::Workspace | BreadcrumbKind::Folder
                        if self.file_icons.has_folder_icons() =>
                    {
                        self.file_icons.push_folder(
                            scene,
                            &item.label,
                            false,
                            item.kind == BreadcrumbKind::Workspace,
                            Point::new(rect.min_x(), text_y),
                            font.line_height,
                            item_font_size,
                            fg,
                        )
                    }
                    _ => 0.0,
                };
                let label_x = rect.min_x() + icon_w;
                let label_w = (rect.width() - icon_w).max(0.0);
                let _ = push_label_glyph_runs(
                    scene,
                    &item.label,
                    Point::new(label_x, text_y),
                    Rect::from_xywh(label_x, text_y, label_w, font.line_height),
                    font,
                    item_font_size,
                    fg,
                    false,
                    false,
                    false,
                );

                if pos_idx + 1 < total && rect.max_x() + sep_w < bounds.max_x() {
                    // VS Code separates crumbs with the `chevron-right` codicon.
                    let sep_rect = Rect::from_xywh(rect.max_x(), text_y, sep_w, font.line_height);
                    let chevron_w = measure_label_width("$(chevron-right)", font, font.font_size);
                    let _ = push_label_glyph_runs(
                        scene,
                        "$(chevron-right)",
                        Point::new(rect.max_x() + ((sep_w - chevron_w) * 0.5).max(0.0), text_y),
                        sep_rect,
                        font,
                        font.font_size,
                        theme.breadcrumb_fg,
                        false,
                        false,
                        false,
                    );
                }
            }
        }
        scene.pop_clip();
    }

    fn handle_event(&mut self, event: &InputEvent, bounds: Rect) -> EventResult {
        match event {
            InputEvent::MouseDown(mouse) => {
                if !bounds.is_finite_positive()
                    || !mouse.position.x.is_finite()
                    || !mouse.position.y.is_finite()
                    || !bounds.contains(mouse.position)
                {
                    return EventResult::Ignored;
                }
                let font = self.last_font.read().clone();
                let rects = self.compute_item_rects(bounds, &font);
                *self.item_bounds.write() = rects.clone();
                for (idx, rect) in rects {
                    if rect.contains(mouse.position) {
                        if let Some(item) = self.items.get(idx).cloned() {
                            if self.picker.open && self.picker.anchor_index == idx {
                                self.picker.close();
                            } else {
                                self.open_picker_for_index(idx);
                            }
                            self.selected_index = Some(idx);
                            self.last_action =
                                Some(BreadcrumbsAction::SelectItem { index: idx, item });
                            return EventResult::Consumed;
                        }
                    }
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
    use rustcode_platform::render::{KeyEvent, MouseButton, MouseEvent};

    #[test]
    fn test_breadcrumbs_workspace_relative_and_rust_symbols() {
        let ws = Workspace::from_folder(PathBuf::from("/my-proj"));
        let mut bar = BreadcrumbsBar::new();
        let src = "pub struct Engine {\n    pub count: usize,\n}\n\nimpl Engine {\n    pub fn tick(&mut self) {\n        let x = 1;\n    }\n}\n";
        bar.update(
            "file:///my-proj/src/engine.rs",
            "engine.rs",
            Some(&ws),
            Some((src, 6)),
        );

        let labels: Vec<&str> = bar.items.iter().map(|i| i.label.as_str()).collect();
        assert_eq!(labels, vec!["src", "engine.rs", "Engine", "tick"]);
        assert_eq!(bar.items[0].kind, BreadcrumbKind::Folder);
        assert_eq!(bar.items[1].kind, BreadcrumbKind::File);
        assert_eq!(bar.items[2].kind, BreadcrumbKind::Symbol(SymbolKind::Struct));
        assert_eq!(bar.items[2].line, Some(0));
        assert_eq!(bar.items[3].kind, BreadcrumbKind::Symbol(SymbolKind::Method));
        assert_eq!(bar.items[3].line, Some(5));
    }

    #[test]
    fn test_breadcrumbs_use_symbol_range_not_nearest_symbol_above() {
        let ws = Workspace::from_folder(PathBuf::from("/proj"));
        let src = "class Counter:\n    def bump(self):\n        self.n += 1\n\n\ncount = Counter()\ncount.bump()\n";
        let mut bar = BreadcrumbsBar::new();
        bar.update("file:///proj/py/app.py", "app.py", Some(&ws), Some((src, 2)));
        let labels: Vec<&str> = bar.items.iter().map(|i| i.label.as_str()).collect();
        assert_eq!(labels, vec!["py", "app.py", "Counter", "bump"]);

        bar.update("file:///proj/py/app.py", "app.py", Some(&ws), Some((src, 6)));
        let labels: Vec<&str> = bar.items.iter().map(|i| i.label.as_str()).collect();
        assert_eq!(labels, vec!["py", "app.py"], "line 7 is outside the class");
    }

    #[test]
    fn test_breadcrumbs_special_uri_and_non_workspace_fallback() {
        let mut bar = BreadcrumbsBar::new();
        bar.update("rustcode://settings", "Settings", None, None);
        assert_eq!(bar.items.len(), 1);
        assert_eq!(bar.items[0].label, "Settings");
        assert!(bar.items[0].path.is_none());

        bar.update(
            "file:///tmp/demo/app.py",
            "app.py",
            None,
            Some(("class Runner:\n    def run(self):\n        pass\n", 2)),
        );
        let labels: Vec<&str> = bar.items.iter().map(|i| i.label.as_str()).collect();
        assert_eq!(labels, vec!["tmp", "demo", "app.py", "Runner", "run"]);

        #[cfg(windows)]
        {
            bar.update("file:///C:/Users/demo/app.py", "app.py", None, None);
            let win_labels: Vec<&str> = bar.items.iter().map(|i| i.label.as_str()).collect();
            assert_eq!(win_labels, vec!["Users", "demo", "app.py"]);
            assert_eq!(
                bar.items[2].path.as_deref(),
                Some(std::path::Path::new(r"C:\Users\demo\app.py"))
            );
        }
    }

    #[test]
    fn test_breadcrumbs_render_and_click_emits_action() {
        let ws = Workspace::from_folder(PathBuf::from("/proj"));
        let mut bar = BreadcrumbsBar::new();
        bar.update(
            "file:///proj/src/lib.rs",
            "lib.rs",
            Some(&ws),
            Some(("pub fn alpha() {}\n", 0)),
        );

        let bounds = Rect::from_xywh(0.0, 35.0, 600.0, 22.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();
        let mut scene = Scene::new();
        bar.render(bounds, &theme, &font, &mut scene);

        assert!(!scene.contains_text("proj"));
        assert!(scene.contains_text("src"));
        assert!(scene.contains_text("lib.rs"));
        assert!(scene.contains_text("alpha"));

        let rects = bar.compute_item_rects(bounds, &font);
        let (alpha_idx, alpha_rect) = *rects.last().unwrap();
        let click = InputEvent::MouseDown(MouseEvent {
            position: Point::new(alpha_rect.min_x() + 4.0, alpha_rect.min_y() + 10.0),
            button: MouseButton::Left,
            modifiers: Modifiers::default(),
            click_count: 1,
        });
        assert_eq!(bar.handle_event(&click, bounds), EventResult::Consumed);
        assert_eq!(bar.selected_index, Some(alpha_idx));
        match bar.last_action.as_ref().unwrap() {
            BreadcrumbsAction::SelectItem { index, item } => {
                assert_eq!(*index, alpha_idx);
                assert_eq!(item.label, "alpha");
                assert_eq!(item.line, Some(0));
            }
            other => panic!("unexpected action: {other:?}"),
        }
    }

    #[test]
    fn test_breadcrumbs_untitled_without_slashes_has_no_path() {
        let mut bar = BreadcrumbsBar::new();
        bar.update("untitled:Untitled-1", "Untitled-1", None, None);
        assert_eq!(bar.items.len(), 1);
        assert_eq!(bar.items[0].label, "Untitled-1");
        assert!(bar.items[0].path.is_none());

        bar.update("untitled:nested/doc", "", None, None);
        assert_eq!(bar.items.len(), 1);
        assert_eq!(bar.items[0].label, "untitled:nested/doc");
        assert!(bar.items[0].path.is_none());
    }

    #[test]
    fn test_breadcrumbs_click_after_update_and_bounds_shift_without_render() {
        let ws = Workspace::from_folder(PathBuf::from("/proj"));
        let mut bar = BreadcrumbsBar::new();
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();

        bar.update("file:///proj/a.rs", "a.rs", Some(&ws), None);
        let bounds_a = Rect::from_xywh(298.0, 35.0, 600.0, 22.0);
        bar.render(bounds_a, &theme, &font, &mut Scene::new());
        assert!(!bar.item_bounds.read().is_empty());

        bar.update(
            "file:///proj/longer_subdir/mod_file.rs",
            "mod_file.rs",
            Some(&ws),
            Some(("pub fn target_fn() {}\n", 0)),
        );
        assert!(bar.item_bounds.read().is_empty());

        let rects_b = bar.compute_item_rects(bounds_a, &font);
        let (sym_idx, sym_rect) = *rects_b.last().unwrap();
        assert_eq!(bar.items[sym_idx].label, "target_fn");
        let click_b = InputEvent::MouseDown(MouseEvent {
            position: Point::new(sym_rect.min_x() + 4.0, sym_rect.min_y() + 10.0),
            button: MouseButton::Left,
            modifiers: Modifiers::default(),
            click_count: 1,
        });
        assert_eq!(bar.handle_event(&click_b, bounds_a), EventResult::Consumed);
        match bar.last_action.as_ref().unwrap() {
            BreadcrumbsAction::SelectItem { index, item } => {
                assert_eq!(*index, sym_idx);
                assert_eq!(item.label, "target_fn");
            }
            other => panic!("unexpected action: {other:?}"),
        }

        bar.last_action = None;
        let bounds_shifted = Rect::from_xywh(48.0, 35.0, 850.0, 22.0);
        let rects_shifted = bar.compute_item_rects(bounds_shifted, &font);
        let (shifted_idx, shifted_rect) = *rects_shifted.last().unwrap();
        let click_shifted = InputEvent::MouseDown(MouseEvent {
            position: Point::new(shifted_rect.min_x() + 4.0, shifted_rect.min_y() + 10.0),
            button: MouseButton::Left,
            modifiers: Modifiers::default(),
            click_count: 1,
        });
        assert_eq!(
            bar.handle_event(&click_shifted, bounds_shifted),
            EventResult::Consumed
        );
        match bar.last_action.as_ref().unwrap() {
            BreadcrumbsAction::SelectItem { index, item } => {
                assert_eq!(*index, shifted_idx);
                assert_eq!(item.label, "target_fn");
            }
            other => panic!("unexpected action: {other:?}"),
        }
    }

    #[test]
    fn test_breadcrumbs_render_clips_to_bounds() {
        use rustcode_platform::render::SceneNode;

        let ws = Workspace::from_folder(PathBuf::from("/very_long_workspace_name"));
        let mut bar = BreadcrumbsBar::new();
        bar.update(
            "file:///very_long_workspace_name/src/main.rs",
            "main.rs",
            Some(&ws),
            None,
        );
        let bounds = Rect::from_xywh(20.0, 35.0, 120.0, 22.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();
        let mut scene = Scene::new();
        bar.render(bounds, &theme, &font, &mut scene);

        let push_clips: Vec<Rect> = scene
            .nodes()
            .iter()
            .filter_map(|n| match n {
                SceneNode::PushClip(r) => Some(*r),
                _ => None,
            })
            .collect();
        let pop_count = scene
            .nodes()
            .iter()
            .filter(|n| matches!(n, SceneNode::PopClip))
            .count();
        assert_eq!(push_clips, vec![bounds]);
        assert_eq!(pop_count, 1);
    }

    #[test]
    fn test_breadcrumbs_render_non_finite_bounds_emits_nothing() {
        use rustcode_platform::render::Size;

        let ws = Workspace::from_folder(PathBuf::from("/demo"));
        let mut bar = BreadcrumbsBar::new();
        bar.update("file:///demo/a.rs", "a.rs", Some(&ws), None);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();

        for bad_bounds in [
            Rect::new(Point::zero(), Size::new(400.0, f32::NAN)),
            Rect::new(Point::new(f32::NAN, 0.0), Size::new(400.0, 22.0)),
            Rect::from_xywh(0.0, 0.0, f32::INFINITY, 22.0),
        ] {
            let mut scene = Scene::new();
            bar.render(bad_bounds, &theme, &font, &mut scene);
            assert!(scene.is_empty());
        }
    }

    #[test]
    fn test_breadcrumbs_sibling_picker_files_symbols_filter_and_keyboard() {
        let tmp = std::env::temp_dir().join(format!(
            "rustcode_bc_picker_{}",
            uuid::Uuid::new_v4().simple()
        ));
        let src_dir = tmp.join("src");
        std::fs::create_dir_all(src_dir.join("sub")).unwrap();
        let file_a = src_dir.join("alpha.rs");
        let file_b = src_dir.join("beta.rs");
        let code = "pub fn first_fn() {}\npub fn second_fn() {}\npub fn third_fn() {}\n";
        std::fs::write(&file_a, code).unwrap();
        std::fs::write(&file_b, "pub fn other() {}\n").unwrap();

        let ws = Workspace::from_folder(tmp.clone());
        let mut bar = BreadcrumbsBar::new();
        let uri_a = rustcode_platform::path_to_file_uri(&file_a);
        bar.update(&uri_a, "alpha.rs", Some(&ws), Some((code, 0)));

        let bar_bounds = Rect::from_xywh(0.0, 35.0, 700.0, 22.0);
        let win_bounds = Rect::from_xywh(0.0, 0.0, 1000.0, 700.0);
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();

        // Ctrl+Shift+. opens symbol sibling picker at last segment ("first_fn")
        let mut cs_mods = Modifiers::none();
        cs_mods.ctrl = true;
        cs_mods.shift = true;
        assert_eq!(
            bar.handle_event_with_overlay(
                &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('.'), cs_mods)),
                bar_bounds,
                win_bounds
            ),
            EventResult::Consumed
        );
        assert!(bar.is_picker_open());
        assert_eq!(bar.picker.entries.len(), 3);

        // Filter-on-type "third" -> narrows to third_fn, Enter navigates to line 2
        for c in "third".chars() {
            bar.handle_event_with_overlay(
                &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char(c), Modifiers::none())),
                bar_bounds,
                win_bounds,
            );
        }
        let mut scene = Scene::new();
        bar.render_picker(bar_bounds, win_bounds, &theme, &font, &mut scene);
        assert!(scene.contains_text("third_fn"));

        bar.handle_event_with_overlay(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Enter, Modifiers::none())),
            bar_bounds,
            win_bounds,
        );
        assert!(!bar.is_picker_open());
        assert_eq!(
            bar.last_action,
            Some(BreadcrumbsAction::NavigateToSymbol {
                path: Some(file_a.clone()),
                line: 2,
                column: 7,
            })
        );

        // Open file segment picker ("alpha.rs") -> lists sibling dirs ("sub") & files ("alpha.rs", "beta.rs")
        let file_seg_idx = bar
            .items
            .iter()
            .position(|i| i.kind == BreadcrumbKind::File)
            .unwrap();
        assert!(bar.open_picker_for_index(file_seg_idx));
        let labels: Vec<&str> = bar.picker.entries.iter().map(|e| e.label.as_str()).collect();
        assert_eq!(labels, vec!["sub", "alpha.rs", "beta.rs"]);
        assert!(bar.picker.entries[1].is_current);

        // ArrowDown from alpha.rs -> beta.rs, Enter navigates to beta.rs
        bar.handle_event_with_overlay(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::ArrowDown, Modifiers::none())),
            bar_bounds,
            win_bounds,
        );
        bar.handle_event_with_overlay(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Enter, Modifiers::none())),
            bar_bounds,
            win_bounds,
        );
        assert_eq!(
            bar.last_action,
            Some(BreadcrumbsAction::NavigateToFile(file_b))
        );

        // Escape clears filter first, then closes picker
        assert!(bar.open_picker_for_index(file_seg_idx));
        bar.picker.push_filter_char('b');
        bar.handle_event_with_overlay(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Escape, Modifiers::none())),
            bar_bounds,
            win_bounds,
        );
        assert!(bar.is_picker_open());
        assert!(bar.picker.filter_query.is_empty());
        bar.handle_event_with_overlay(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Escape, Modifiers::none())),
            bar_bounds,
            win_bounds,
        );
        assert!(!bar.is_picker_open());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_breadcrumbs_picker_clamps_initial_scroll_when_all_entries_fit() {
        let mut bar = BreadcrumbsBar::new();
        let code = "fn f0() {}\nfn f1() {}\nfn f2() {}\nfn f3() {}\nfn f4() {}\nfn f5() {}\nfn f6() {}\nfn f7() {}\nfn f8() {}\nfn f9() {}\n";
        bar.update("file:///demo/many.rs", "many.rs", None, Some((code, 9)));
        assert!(bar.focus_and_open_picker(None));
        assert_eq!(bar.picker.entries.len(), 10);
        assert_eq!(bar.picker.selected_index, 9);
        // All 10 entries fit inside MAX_VISIBLE_ROWS (12), so scroll_offset MUST be 0 (top items visible).
        assert_eq!(bar.picker.scroll_offset, 0);
    }

    #[test]
    fn test_breadcrumbs_single_folder_vs_multi_root_workspace_prefix() {
        let bounds = Rect::from_xywh(0.0, 35.0, 600.0, 22.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();

        // Single-folder workspace: omit workspace folder segment
        let single_ws = Workspace::from_folder(PathBuf::from("/vscode-in-rust"));
        let mut bar = BreadcrumbsBar::new();

        bar.update(
            "file:///vscode-in-rust/README.md",
            "README.md",
            Some(&single_ws),
            None,
        );
        let labels: Vec<&str> = bar.items.iter().map(|i| i.label.as_str()).collect();
        assert_eq!(labels, vec!["README.md"]);
        assert_eq!(bar.items[0].kind, BreadcrumbKind::File);
        let mut single_scene = Scene::new();
        bar.render(bounds, &theme, &font, &mut single_scene);
        assert!(single_scene.contains_text("README.md"));
        assert!(!single_scene.contains_text("vscode-in-rust"));

        bar.update(
            "file:///vscode-in-rust/src/main.rs",
            "main.rs",
            Some(&single_ws),
            None,
        );
        let nested_labels: Vec<&str> = bar.items.iter().map(|i| i.label.as_str()).collect();
        assert_eq!(nested_labels, vec!["src", "main.rs"]);
        assert_eq!(bar.items[0].kind, BreadcrumbKind::Folder);
        assert_eq!(bar.items[1].kind, BreadcrumbKind::File);

        // Multi-root workspace: prepend matching workspace folder segment
        let multi_ws = Workspace::from_folders(vec![
            PathBuf::from("/proj-alpha"),
            PathBuf::from("/proj-beta"),
        ]);
        bar.update(
            "file:///proj-alpha/README.md",
            "README.md",
            Some(&multi_ws),
            None,
        );
        let multi_root_labels: Vec<&str> = bar.items.iter().map(|i| i.label.as_str()).collect();
        assert_eq!(multi_root_labels, vec!["proj-alpha", "README.md"]);
        assert_eq!(bar.items[0].kind, BreadcrumbKind::Workspace);
        assert_eq!(bar.items[1].kind, BreadcrumbKind::File);
        let mut multi_scene = Scene::new();
        bar.render(bounds, &theme, &font, &mut multi_scene);
        assert!(multi_scene.contains_text("proj-alpha"));
        assert!(multi_scene.contains_text("README.md"));

        bar.update(
            "file:///proj-beta/src/main.rs",
            "main.rs",
            Some(&multi_ws),
            None,
        );
        let multi_nested_labels: Vec<&str> = bar.items.iter().map(|i| i.label.as_str()).collect();
        assert_eq!(multi_nested_labels, vec!["proj-beta", "src", "main.rs"]);
        assert_eq!(bar.items[0].kind, BreadcrumbKind::Workspace);
        assert_eq!(bar.items[1].kind, BreadcrumbKind::Folder);
        assert_eq!(bar.items[2].kind, BreadcrumbKind::File);
    }
}
