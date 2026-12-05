//! Inline Peek Hierarchy widget combining a source preview pane with an interactive
//! multi-level Call/Type Hierarchy tree.

use super::{
    HierarchyAction, HierarchyChildLoader, HierarchyLazyLoadRequest, HierarchyMode, HierarchyView,
};
use parking_lot::Mutex;
use rustcode_editor::{Position, Range};
use rustcode_platform::render::{
    push_label_glyph_runs, Edges, EventResult, FontMetrics, GlyphRun, InputEvent, KeyCode,
    MouseButton, Point, Quad, Rect, Rgba, Scene, Shadow, View, WorkbenchThemeStyles,
};
use rustcode_protocols::lsp::{
    CallHierarchyIncomingCall, CallHierarchyItem, CallHierarchyOutgoingCall, TypeHierarchyItem,
};
use std::collections::HashMap;

/// Action emitted by [`PeekHierarchyWidget`] for the hosting editor/workbench.
#[derive(Debug, Clone, PartialEq)]
pub enum PeekHierarchyAction {
    /// Navigate the main editor to the selected symbol and close the peek widget.
    NavigateAndClose { uri: String, range: Range },
    /// Preview the selected symbol inside the peek source pane (e.g. single click / arrow move).
    PreviewSelection { uri: String, range: Range },
    /// Flip direction (Incoming <-> Outgoing or Supertypes <-> Subtypes).
    SwitchMode(HierarchyMode),
    /// Request lazy children for a tree node when no synchronous loader satisfied it.
    LoadChildren(HierarchyLazyLoadRequest),
    /// Close the peek widget (`Esc` or close button).
    Close,
}

#[derive(Debug, Default)]
struct PeekLayoutCache {
    header_rect: Option<Rect>,
    flip_btn_rect: Option<Rect>,
    close_btn_rect: Option<Rect>,
    preview_rect: Option<Rect>,
    tree_rect: Option<Rect>,
    splitter_rect: Option<Rect>,
}

/// Inline Peek Hierarchy widget rendered inside an editor surface below a symbol line.
pub struct PeekHierarchyWidget {
    pub is_open: bool,
    pub anchor_line: usize,
    pub tree: HierarchyView,
    /// Optional cached document lines keyed by URI for inline source preview.
    pub preview_documents: HashMap<String, Vec<String>>,
    pub preview_uri: Option<String>,
    pub preview_range: Option<Range>,
    pub preview_scroll_line: usize,
    /// Fraction of width allocated to the left source preview pane (0.25..=0.80).
    pub split_ratio: f32,
    pub height: f32,
    pub last_action: Option<PeekHierarchyAction>,
    dragging_splitter: bool,
    layout: Mutex<PeekLayoutCache>,
}

impl Default for PeekHierarchyWidget {
    fn default() -> Self {
        Self::new()
    }
}

impl PeekHierarchyWidget {
    pub const HEADER_HEIGHT: f32 = 28.0;
    pub const DEFAULT_HEIGHT: f32 = 260.0;
    pub const MIN_HEIGHT: f32 = 120.0;
    pub const SPLITTER_HIT_WIDTH: f32 = 6.0;

    pub fn new() -> Self {
        Self {
            is_open: false,
            anchor_line: 0,
            tree: HierarchyView::new(),
            preview_documents: HashMap::new(),
            preview_uri: None,
            preview_range: None,
            preview_scroll_line: 0,
            split_ratio: 0.62,
            height: Self::DEFAULT_HEIGHT,
            last_action: None,
            dragging_splitter: false,
            layout: Mutex::new(PeekLayoutCache::default()),
        }
    }

    pub fn set_child_loader(&mut self, loader: HierarchyChildLoader) {
        self.tree.set_child_loader(loader);
    }

    pub fn set_preview_document(&mut self, uri: impl Into<String>, content: &str) {
        let lines = content.lines().map(ToString::to_string).collect();
        self.preview_documents.insert(uri.into(), lines);
    }

    pub fn open_call_incoming(
        &mut self,
        anchor_line: usize,
        root: CallHierarchyItem,
        calls: Vec<CallHierarchyIncomingCall>,
    ) {
        self.anchor_line = anchor_line;
        self.tree.set_call_incoming(root, calls);
        self.is_open = true;
        self.last_action = None;
        self.sync_preview_to_selection();
    }

    pub fn open_call_outgoing(
        &mut self,
        anchor_line: usize,
        root: CallHierarchyItem,
        calls: Vec<CallHierarchyOutgoingCall>,
    ) {
        self.anchor_line = anchor_line;
        self.tree.set_call_outgoing(root, calls);
        self.is_open = true;
        self.last_action = None;
        self.sync_preview_to_selection();
    }

    pub fn open_type_hierarchy(
        &mut self,
        anchor_line: usize,
        mode: HierarchyMode,
        root: TypeHierarchyItem,
        relatives: Vec<TypeHierarchyItem>,
    ) {
        self.anchor_line = anchor_line;
        self.tree.set_type_hierarchy(mode, root, relatives);
        self.is_open = true;
        self.last_action = None;
        self.sync_preview_to_selection();
    }

    pub fn close(&mut self) {
        self.is_open = false;
        self.dragging_splitter = false;
        self.tree.clear();
        self.preview_uri = None;
        self.preview_range = None;
        self.preview_scroll_line = 0;
    }

    pub fn take_last_action(&mut self) -> Option<PeekHierarchyAction> {
        self.last_action.take()
    }

    /// Synchronize the preview pane to the currently selected row in the hierarchy tree.
    pub fn sync_preview_to_selection(&mut self) {
        let Some(row) = self.tree.selected_row().cloned() else {
            self.preview_uri = None;
            self.preview_range = None;
            self.preview_scroll_line = 0;
            return;
        };
        let uri_changed = self.preview_uri.as_deref() != Some(row.uri.as_str());
        self.preview_uri = Some(row.uri.clone());
        self.preview_range = Some(row.range);
        self.preview_scroll_line = row.range.start.line.saturating_sub(3);

        // Opportunistically load file lines from disk if not already cached in memory.
        if uri_changed && !self.preview_documents.contains_key(&row.uri) {
            let path = rustcode_platform::file_uri_to_path(&row.uri);
            if let Ok(content) = std::fs::read_to_string(&path) {
                self.set_preview_document(row.uri, &content);
            }
        }
    }

    fn preview_lines_for_current(&self) -> &[String] {
        self.preview_uri
            .as_deref()
            .and_then(|uri| self.preview_documents.get(uri))
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    fn display_title(&self) -> String {
        let file = self
            .preview_uri
            .as_deref()
            .map(|u| {
                rustcode_platform::file_uri_to_path(u)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .map(ToString::to_string)
                    .unwrap_or_else(|| u.to_string())
            })
            .unwrap_or_default();
        if file.is_empty() {
            format!("Peek {}", self.tree.mode.title())
        } else {
            format!("{} — {}", self.tree.mode.title(), file)
        }
    }

    fn forward_tree_side_effects(&mut self, navigate_closes: bool) {
        if let Some(req) = self.tree.take_pending_load_requests().into_iter().next() {
            self.last_action = Some(PeekHierarchyAction::LoadChildren(req));
        }
        if let Some(act) = self.tree.last_action.take() {
            match act {
                HierarchyAction::NavigateTo { uri, range } => {
                    self.sync_preview_to_selection();
                    if navigate_closes {
                        self.last_action =
                            Some(PeekHierarchyAction::NavigateAndClose { uri, range });
                    } else {
                        self.last_action =
                            Some(PeekHierarchyAction::PreviewSelection { uri, range });
                    }
                }
                HierarchyAction::SwitchMode(mode) => {
                    self.last_action = Some(PeekHierarchyAction::SwitchMode(mode));
                }
            }
        } else {
            self.sync_preview_to_selection();
        }
    }
}

impl View for PeekHierarchyWidget {
    fn render(
        &self,
        bounds: Rect,
        theme: &WorkbenchThemeStyles,
        font: &FontMetrics,
        scene: &mut Scene,
    ) {
        if !self.is_open || !bounds.is_finite_positive() || !font.is_finite() {
            return;
        }

        scene.push_finite_shadow(Shadow {
            bounds,
            offset: Point::new(0.0, 4.0),
            blur: 10.0,
            spread: 0.0,
            color: Rgba::new(0.0, 0.0, 0.0, 0.35),
        });
        scene.push_finite_quad(
            Quad::new(bounds)
                .with_background(theme.editor_background)
                .with_border_edges(theme.activity_bar_active_border, Edges::symmetric(2.0, 1.0)),
        );

        let header_h = Self::HEADER_HEIGHT.min(bounds.height());
        let header_rect = Rect::from_xywh(bounds.min_x(), bounds.min_y(), bounds.width(), header_h);
        scene.push_finite_quad(
            Quad::new(header_rect)
                .with_background(theme.panel_bg)
                .with_border_edges(theme.panel_border, Edges::new(0.0, 0.0, 1.0, 0.0)),
        );

        let title = self.display_title();
        let title_w = (bounds.width() - 96.0).max(20.0);
        let _ = push_label_glyph_runs(
            scene,
            &title,
            Point::new(header_rect.min_x() + 10.0, header_rect.min_y() + 6.0),
            Rect::from_xywh(
                header_rect.min_x() + 10.0,
                header_rect.min_y() + 4.0,
                title_w,
                header_h - 4.0,
            ),
            font,
            font.font_size * 0.85,
            theme.editor_foreground,
            true,
            false,
            false,
        );

        let flip_btn = Rect::from_xywh(
            header_rect.max_x() - 74.0,
            header_rect.min_y() + 4.0,
            40.0,
            (header_h - 8.0).max(12.0),
        );
        let close_btn = Rect::from_xywh(
            header_rect.max_x() - 28.0,
            header_rect.min_y() + 4.0,
            22.0,
            (header_h - 8.0).max(12.0),
        );
        if flip_btn.is_finite_positive() {
            scene.push_finite_quad(
                Quad::new(flip_btn)
                    .with_background(theme.activity_bar_bg)
                    .with_border_edges(theme.panel_border, Edges::all(1.0))
                    .with_corner_radius(3.0),
            );
            scene.push_finite_text(
                GlyphRun::new(
                    "Flip".to_string(),
                    Point::new(flip_btn.min_x() + 7.0, flip_btn.min_y() + 2.0),
                    flip_btn,
                    theme.editor_foreground,
                    font.font_size * 0.8,
                )
                .with_font_metrics(font),
            );
        }
        if close_btn.is_finite_positive() {
            scene.push_finite_quad(
                Quad::new(close_btn)
                    .with_background(theme.activity_bar_bg)
                    .with_border_edges(theme.panel_border, Edges::all(1.0))
                    .with_corner_radius(3.0),
            );
            scene.push_finite_text(
                GlyphRun::new(
                    "×".to_string(),
                    Point::new(close_btn.min_x() + 6.0, close_btn.min_y() + 1.0),
                    close_btn,
                    theme.editor_foreground,
                    font.font_size * 0.9,
                )
                .with_font_metrics(font),
            );
        }

        let body_y = bounds.min_y() + header_h;
        let body_h = (bounds.height() - header_h).max(0.0);
        let ratio = if self.split_ratio.is_finite() {
            self.split_ratio.clamp(0.25, 0.80)
        } else {
            0.62
        };
        let preview_w = (bounds.width() * ratio).floor().max(40.0);
        let tree_w = (bounds.width() - preview_w).max(40.0);

        let preview_rect = Rect::from_xywh(bounds.min_x(), body_y, preview_w, body_h);
        let tree_rect = Rect::from_xywh(bounds.min_x() + preview_w, body_y, tree_w, body_h);
        let splitter_rect = Rect::from_xywh(
            bounds.min_x() + preview_w - Self::SPLITTER_HIT_WIDTH * 0.5,
            body_y,
            Self::SPLITTER_HIT_WIDTH,
            body_h,
        );

        {
            let mut cache = self.layout.lock();
            cache.header_rect = Some(header_rect);
            cache.flip_btn_rect = Some(flip_btn);
            cache.close_btn_rect = Some(close_btn);
            cache.preview_rect = Some(preview_rect);
            cache.tree_rect = Some(tree_rect);
            cache.splitter_rect = Some(splitter_rect);
        }

        // Left pane: inline source preview
        if preview_rect.is_finite_positive() {
            scene.push_clip(preview_rect);
            let lines = self.preview_lines_for_current();
            let line_h = font.line_height.max(16.0);
            let gutter_w = 42.0;
            if lines.is_empty() {
                let placeholder = match (&self.preview_uri, self.preview_range) {
                    (Some(uri), Some(range)) => format!(
                        "{}:{}",
                        uri,
                        range.start.line + 1
                    ),
                    _ => "Select a hierarchy item to preview".to_string(),
                };
                scene.push_finite_text(
                    GlyphRun::new(
                        placeholder,
                        Point::new(preview_rect.min_x() + 12.0, preview_rect.min_y() + 10.0),
                        preview_rect,
                        theme.editor_line_number,
                        font.font_size * 0.9,
                    )
                    .with_font_metrics(font),
                );
            } else {
                let visible = (preview_rect.height() / line_h).ceil() as usize + 1;
                let start = self.preview_scroll_line.min(lines.len().saturating_sub(1));
                let end = (start + visible).min(lines.len());
                let highlight_line = self.preview_range.map(|r| r.start.line);

                for (vis_idx, line_text) in lines[start..end].iter().enumerate() {
                    let line_idx = start + vis_idx;
                    let ry = preview_rect.min_y() + vis_idx as f32 * line_h;
                    let row_rect = Rect::from_xywh(
                        preview_rect.min_x(),
                        ry,
                        preview_rect.width(),
                        line_h,
                    );
                    if highlight_line == Some(line_idx) {
                        scene.push_finite_quad(
                            Quad::new(row_rect).with_background(theme.editor_selection),
                        );
                    }
                    scene.push_finite_text(
                        GlyphRun::new(
                            (line_idx + 1).to_string(),
                            Point::new(preview_rect.min_x() + 6.0, ry + 1.0),
                            Rect::from_xywh(preview_rect.min_x() + 2.0, ry, gutter_w - 6.0, line_h),
                            theme.editor_line_number,
                            font.font_size * 0.85,
                        )
                        .with_font_metrics(font),
                    );
                    scene.push_finite_text(
                        GlyphRun::new(
                            line_text.clone(),
                            Point::new(preview_rect.min_x() + gutter_w + 4.0, ry + 1.0),
                            Rect::from_xywh(
                                preview_rect.min_x() + gutter_w,
                                ry,
                                (preview_rect.width() - gutter_w).max(0.0),
                                line_h,
                            ),
                            theme.editor_foreground,
                            font.font_size * 0.9,
                        )
                        .with_font_metrics(font),
                    );
                }
            }
            scene.pop_clip();
        }

        // Divider between preview and hierarchy tree
        scene.push_finite_quad(
            Quad::new(Rect::from_xywh(bounds.min_x() + preview_w, body_y, 1.0, body_h))
                .with_background(theme.panel_border),
        );

        // Right pane: interactive hierarchy tree
        if tree_rect.is_finite_positive() {
            self.tree.render(tree_rect, theme, font, scene);
        }
    }

    fn handle_event(&mut self, event: &InputEvent, bounds: Rect) -> EventResult {
        if !self.is_open || !bounds.is_finite_positive() {
            return EventResult::Ignored;
        }
        let header_h = Self::HEADER_HEIGHT.min(bounds.height());
        let body_y = bounds.min_y() + header_h;
        let body_h = (bounds.height() - header_h).max(0.0);
        let ratio = if self.split_ratio.is_finite() {
            self.split_ratio.clamp(0.25, 0.80)
        } else {
            0.62
        };
        let preview_w = (bounds.width() * ratio).floor().max(40.0);
        let tree_w = (bounds.width() - preview_w).max(40.0);
        let preview_rect = Rect::from_xywh(bounds.min_x(), body_y, preview_w, body_h);
        let tree_rect = Rect::from_xywh(bounds.min_x() + preview_w, body_y, tree_w, body_h);
        let splitter_rect = Rect::from_xywh(
            bounds.min_x() + preview_w - Self::SPLITTER_HIT_WIDTH * 0.5,
            body_y,
            Self::SPLITTER_HIT_WIDTH,
            body_h,
        );
        let flip_btn = Rect::from_xywh(
            bounds.max_x() - 74.0,
            bounds.min_y() + 4.0,
            40.0,
            (header_h - 8.0).max(12.0),
        );
        let close_btn = Rect::from_xywh(
            bounds.max_x() - 28.0,
            bounds.min_y() + 4.0,
            22.0,
            (header_h - 8.0).max(12.0),
        );

        match event {
            InputEvent::MouseDown(mouse) if mouse.button == MouseButton::Left => {
                if !bounds.contains(mouse.position) {
                    return EventResult::Ignored;
                }
                if close_btn.contains(mouse.position) {
                    self.last_action = Some(PeekHierarchyAction::Close);
                    self.close();
                    return EventResult::Consumed;
                }
                if flip_btn.contains(mouse.position) {
                    let next = self.tree.mode.opposite();
                    self.last_action = Some(PeekHierarchyAction::SwitchMode(next));
                    return EventResult::Consumed;
                }
                if splitter_rect.contains(mouse.position) {
                    self.dragging_splitter = true;
                    return EventResult::Consumed;
                }
                if tree_rect.contains(mouse.position) {
                    let res = self.tree.handle_event(event, tree_rect);
                    if res == EventResult::Consumed {
                        let is_double = mouse.is_double_click();
                        self.forward_tree_side_effects(is_double);
                    }
                    return EventResult::Consumed;
                }
                if preview_rect.contains(mouse.position) && mouse.is_double_click() {
                    if let (Some(uri), Some(range)) =
                        (self.preview_uri.clone(), self.preview_range)
                    {
                        self.last_action = Some(PeekHierarchyAction::NavigateAndClose {
                            uri,
                            range: Range::new(
                                Position::new(range.start.line, range.start.column),
                                Position::new(range.end.line, range.end.column),
                            ),
                        });
                    }
                    return EventResult::Consumed;
                }
                EventResult::Consumed
            }
            InputEvent::MouseMove(mouse) => {
                if self.dragging_splitter
                    && mouse.position.x.is_finite()
                    && bounds.width() > 80.0
                {
                    let next_ratio = ((mouse.position.x - bounds.min_x()) / bounds.width())
                        .clamp(0.25, 0.80);
                    if next_ratio.is_finite() {
                        self.split_ratio = next_ratio;
                    }
                    return EventResult::Consumed;
                }
                EventResult::Ignored
            }
            InputEvent::MouseUp(_) => {
                if self.dragging_splitter {
                    self.dragging_splitter = false;
                    return EventResult::Consumed;
                }
                EventResult::Ignored
            }
            InputEvent::ScrollWheel(scroll) => {
                if !scroll.position.x.is_finite()
                    || !scroll.position.y.is_finite()
                    || !scroll.delta_y.is_finite()
                    || !bounds.contains(scroll.position)
                {
                    return EventResult::Ignored;
                }
                if tree_rect.contains(scroll.position) {
                    return self.tree.handle_event(event, tree_rect);
                }
                if preview_rect.contains(scroll.position) {
                    let total = self.preview_lines_for_current().len();
                    if total > 0 {
                        let delta_lines = (-scroll.delta_y / 18.0).round() as isize;
                        let next = (self.preview_scroll_line as isize + delta_lines)
                            .clamp(0, total.saturating_sub(1) as isize)
                            as usize;
                        self.preview_scroll_line = next;
                    }
                    return EventResult::Consumed;
                }
                EventResult::Ignored
            }
            InputEvent::KeyDown(key) => {
                if key.key == KeyCode::Escape {
                    self.last_action = Some(PeekHierarchyAction::Close);
                    self.close();
                    return EventResult::Consumed;
                }
                let is_enter = key.key == KeyCode::Enter;
                let res = self.tree.handle_event(event, tree_rect);
                if res == EventResult::Consumed {
                    self.forward_tree_side_effects(is_enter);
                }
                res
            }
            _ => EventResult::Ignored,
        }
    }
}
