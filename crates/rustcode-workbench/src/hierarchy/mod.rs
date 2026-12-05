//! Call Hierarchy and Type Hierarchy view for LSP M6.1 navigation.
//!
//! Supports multi-level lazy tree expansion with ancestor cycle guards, vertical
//! wheel + keyboard scrolling (`Up`/`Down`/`Left`/`Right`/`PageUp`/`PageDown`/`Home`/`End`/`Enter`),
//! and an inline [`PeekHierarchyWidget`] with synchronized source preview.

pub mod peek;

pub use peek::{PeekHierarchyAction, PeekHierarchyWidget};

use parking_lot::Mutex;
use rustcode_editor::{Position, Range};
use rustcode_platform::render::{
    push_label_glyph_runs, Edges, EventResult, FontMetrics, GlyphRun, InputEvent, KeyCode,
    MouseButton, Point, Quad, Rect, Scene, View, WorkbenchThemeStyles,
};
use rustcode_protocols::lsp::{
    CallHierarchyIncomingCall, CallHierarchyItem, CallHierarchyOutgoingCall, LspRange, SymbolKind,
    TypeHierarchyItem,
};
use std::collections::HashSet;
use std::sync::Arc;

const MAX_HIERARCHY_DEPTH: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HierarchyMode {
    CallIncoming,
    CallOutgoing,
    TypeSupertypes,
    TypeSubtypes,
}

impl HierarchyMode {
    pub fn title(&self) -> &'static str {
        match self {
            Self::CallIncoming => "CALL HIERARCHY: INCOMING",
            Self::CallOutgoing => "CALL HIERARCHY: OUTGOING",
            Self::TypeSupertypes => "TYPE HIERARCHY: SUPERTYPES",
            Self::TypeSubtypes => "TYPE HIERARCHY: SUBTYPES",
        }
    }

    pub fn is_call(&self) -> bool {
        matches!(self, Self::CallIncoming | Self::CallOutgoing)
    }

    pub fn opposite(&self) -> Self {
        match self {
            Self::CallIncoming => Self::CallOutgoing,
            Self::CallOutgoing => Self::CallIncoming,
            Self::TypeSupertypes => Self::TypeSubtypes,
            Self::TypeSubtypes => Self::TypeSupertypes,
        }
    }
}

/// Request emitted when expanding an unloaded hierarchy node without a synchronous loader.
#[derive(Debug, Clone, PartialEq)]
pub enum HierarchyLazyLoadRequest {
    CallIncoming {
        path: Vec<usize>,
        item: CallHierarchyItem,
    },
    CallOutgoing {
        path: Vec<usize>,
        item: CallHierarchyItem,
    },
    TypeSupertypes {
        path: Vec<usize>,
        item: TypeHierarchyItem,
    },
    TypeSubtypes {
        path: Vec<usize>,
        item: TypeHierarchyItem,
    },
}

/// Optional synchronous lazy child loader callback (useful for cached providers and tests).
pub type HierarchyChildLoader =
    Arc<dyn Fn(&HierarchyLazyLoadRequest) -> Option<Vec<HierarchyItemNode>> + Send + Sync>;

#[derive(Debug, Clone, PartialEq)]
pub struct HierarchyItemNode {
    pub name: String,
    pub detail: Option<String>,
    pub kind_label: String,
    pub uri: String,
    pub range: Range,
    pub selection_range: Range,
    pub children: Vec<HierarchyItemNode>,
    pub expanded: bool,
    pub loaded: bool,
    /// True while an asynchronous lazy-load request for this node is in flight.
    pub loading: bool,
    /// True when expanding this node would form a cycle with one of its ancestors.
    pub cycle_detected: bool,
    /// Raw LSP call hierarchy item for lazy expansion of nested callers/callees.
    pub raw_call_item: Option<CallHierarchyItem>,
    /// Raw LSP type hierarchy item for lazy expansion of nested supertypes/subtypes.
    pub raw_type_item: Option<TypeHierarchyItem>,
    /// All call site ranges recorded on an incoming/outgoing edge.
    pub call_sites: Vec<Range>,
}

impl HierarchyItemNode {
    /// Canonical identity key used to detect cycles along the ancestor chain.
    pub fn canonical_key(&self) -> String {
        format!(
            "{}:{}:{}:{}",
            self.uri, self.range.start.line, self.range.start.column, self.name
        )
    }

    /// True if this node can potentially be expanded (already has children, or not yet loaded and non-cyclic).
    pub fn is_expandable(&self) -> bool {
        if self.cycle_detected {
            return false;
        }
        !self.children.is_empty()
            || (!self.loaded && (self.raw_call_item.is_some() || self.raw_type_item.is_some()))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlatHierarchyRow {
    pub depth: usize,
    pub label: String,
    pub detail: String,
    pub uri: String,
    pub range: Range,
    pub has_children: bool,
    pub expanded: bool,
    /// Child-index path from root (`[]` for root, `[0, 2]` for 3rd child of 1st child).
    pub path: Vec<usize>,
    pub loaded: bool,
    pub loading: bool,
    pub cycle_detected: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HierarchyAction {
    NavigateTo { uri: String, range: Range },
    SwitchMode(HierarchyMode),
}

fn lsp_range_to_editor(r: LspRange) -> Range {
    Range::new(
        Position::new(r.start.line as usize, r.start.character as usize),
        Position::new(r.end.line as usize, r.end.character as usize),
    )
}

fn symbol_kind_label(kind: &SymbolKind) -> String {
    match kind {
        SymbolKind::Function | SymbolKind::Method => "fn".to_string(),
        SymbolKind::Struct => "struct".to_string(),
        SymbolKind::Enum => "enum".to_string(),
        SymbolKind::Interface => "trait".to_string(),
        SymbolKind::Class => "class".to_string(),
        SymbolKind::Module => "mod".to_string(),
        _ => "sym".to_string(),
    }
}

fn call_item_to_node(item: &CallHierarchyItem, expanded: bool, loaded: bool) -> HierarchyItemNode {
    HierarchyItemNode {
        name: item.name.clone(),
        detail: item.detail.clone(),
        kind_label: symbol_kind_label(&item.kind),
        uri: item.uri.clone(),
        range: lsp_range_to_editor(item.range),
        selection_range: lsp_range_to_editor(item.selection_range),
        children: Vec::new(),
        expanded,
        loaded,
        loading: false,
        cycle_detected: false,
        raw_call_item: Some(item.clone()),
        raw_type_item: None,
        call_sites: Vec::new(),
    }
}

fn type_item_to_node(item: &TypeHierarchyItem, expanded: bool, loaded: bool) -> HierarchyItemNode {
    HierarchyItemNode {
        name: item.name.clone(),
        detail: item.detail.clone(),
        kind_label: symbol_kind_label(&item.kind),
        uri: item.uri.clone(),
        range: lsp_range_to_editor(item.range),
        selection_range: lsp_range_to_editor(item.selection_range),
        children: Vec::new(),
        expanded,
        loaded,
        loading: false,
        cycle_detected: false,
        raw_call_item: None,
        raw_type_item: Some(item.clone()),
        call_sites: Vec::new(),
    }
}

pub struct HierarchyView {
    pub is_open: bool,
    pub mode: HierarchyMode,
    pub root: Option<HierarchyItemNode>,
    pub raw_call_root: Option<CallHierarchyItem>,
    pub raw_type_root: Option<TypeHierarchyItem>,
    pub flat_rows: Vec<FlatHierarchyRow>,
    pub selected_index: usize,
    pub scroll_offset: usize,
    pub last_action: Option<HierarchyAction>,
    pub last_bounds: Mutex<Option<Rect>>,
    /// Queued lazy child-load requests awaiting async LSP responses.
    pub pending_load_requests: Vec<HierarchyLazyLoadRequest>,
    child_loader: Option<HierarchyChildLoader>,
}

impl Default for HierarchyView {
    fn default() -> Self {
        Self::new()
    }
}

impl HierarchyView {
    pub const HEADER_HEIGHT: f32 = 28.0;
    pub const ROW_HEIGHT: f32 = 22.0;

    pub fn new() -> Self {
        Self {
            is_open: false,
            mode: HierarchyMode::CallIncoming,
            root: None,
            raw_call_root: None,
            raw_type_root: None,
            flat_rows: Vec::new(),
            selected_index: 0,
            scroll_offset: 0,
            last_action: None,
            last_bounds: Mutex::new(None),
            pending_load_requests: Vec::new(),
            child_loader: None,
        }
    }

    pub fn set_child_loader(&mut self, loader: HierarchyChildLoader) {
        self.child_loader = Some(loader);
    }

    pub fn clear_child_loader(&mut self) {
        self.child_loader = None;
    }

    pub fn take_pending_load_requests(&mut self) -> Vec<HierarchyLazyLoadRequest> {
        std::mem::take(&mut self.pending_load_requests)
    }

    pub fn clear(&mut self) {
        self.is_open = false;
        self.root = None;
        self.raw_call_root = None;
        self.raw_type_root = None;
        self.flat_rows.clear();
        self.selected_index = 0;
        self.scroll_offset = 0;
        self.pending_load_requests.clear();
    }

    pub fn set_call_incoming(
        &mut self,
        root: CallHierarchyItem,
        calls: Vec<CallHierarchyIncomingCall>,
    ) {
        self.mode = HierarchyMode::CallIncoming;
        self.raw_call_root = Some(root.clone());
        self.pending_load_requests.clear();
        let mut node = call_item_to_node(&root, true, true);
        let root_key = node.canonical_key();
        let mut ancestors = HashSet::new();
        ancestors.insert(root_key);
        node.children = calls
            .into_iter()
            .map(|c| {
                let mut child = call_item_to_node(&c.from, false, false);
                child.call_sites = c.from_ranges.iter().copied().map(lsp_range_to_editor).collect();
                if let Some(first_range) = child.call_sites.first().copied() {
                    child.selection_range = first_range;
                }
                if ancestors.contains(&child.canonical_key()) {
                    child.cycle_detected = true;
                    child.loaded = true;
                }
                child
            })
            .collect();
        self.root = Some(node);
        self.is_open = true;
        self.selected_index = 0;
        self.scroll_offset = 0;
        self.rebuild_flat_rows();
    }

    pub fn set_call_outgoing(
        &mut self,
        root: CallHierarchyItem,
        calls: Vec<CallHierarchyOutgoingCall>,
    ) {
        self.mode = HierarchyMode::CallOutgoing;
        self.raw_call_root = Some(root.clone());
        self.pending_load_requests.clear();
        let mut node = call_item_to_node(&root, true, true);
        let mut ancestors = HashSet::new();
        ancestors.insert(node.canonical_key());
        node.children = calls
            .into_iter()
            .map(|c| {
                let mut child = call_item_to_node(&c.to, false, false);
                child.call_sites = c.from_ranges.iter().copied().map(lsp_range_to_editor).collect();
                if ancestors.contains(&child.canonical_key()) {
                    child.cycle_detected = true;
                    child.loaded = true;
                }
                child
            })
            .collect();
        self.root = Some(node);
        self.is_open = true;
        self.selected_index = 0;
        self.scroll_offset = 0;
        self.rebuild_flat_rows();
    }

    pub fn set_type_hierarchy(
        &mut self,
        mode: HierarchyMode,
        root: TypeHierarchyItem,
        relatives: Vec<TypeHierarchyItem>,
    ) {
        self.mode = if matches!(mode, HierarchyMode::TypeSubtypes) {
            HierarchyMode::TypeSubtypes
        } else {
            HierarchyMode::TypeSupertypes
        };
        self.raw_type_root = Some(root.clone());
        self.pending_load_requests.clear();
        let mut node = type_item_to_node(&root, true, true);
        let mut ancestors = HashSet::new();
        ancestors.insert(node.canonical_key());
        node.children = relatives
            .into_iter()
            .map(|item| {
                let mut child = type_item_to_node(&item, false, false);
                if ancestors.contains(&child.canonical_key()) {
                    child.cycle_detected = true;
                    child.loaded = true;
                }
                child
            })
            .collect();
        self.root = Some(node);
        self.is_open = true;
        self.selected_index = 0;
        self.scroll_offset = 0;
        self.rebuild_flat_rows();
    }

    fn collect_ancestor_keys(&self, path: &[usize]) -> HashSet<String> {
        let mut keys = HashSet::new();
        let Some(mut cur) = self.root.as_ref() else {
            return keys;
        };
        keys.insert(cur.canonical_key());
        for &idx in path {
            let Some(next) = cur.children.get(idx) else {
                break;
            };
            keys.insert(next.canonical_key());
            cur = next;
        }
        keys
    }

    fn node_at_path_mut(&mut self, path: &[usize]) -> Option<&mut HierarchyItemNode> {
        let mut cur = self.root.as_mut()?;
        for &idx in path {
            cur = cur.children.get_mut(idx)?;
        }
        Some(cur)
    }

    fn node_at_path(&self, path: &[usize]) -> Option<&HierarchyItemNode> {
        let mut cur = self.root.as_ref()?;
        for &idx in path {
            cur = cur.children.get(idx)?;
        }
        Some(cur)
    }

    /// Populate children for any node at `path`, applying ancestor cycle guards automatically.
    pub fn set_node_children(
        &mut self,
        path: &[usize],
        mut children: Vec<HierarchyItemNode>,
    ) -> bool {
        if path.len() >= MAX_HIERARCHY_DEPTH {
            if let Some(node) = self.node_at_path_mut(path) {
                node.loading = false;
                node.loaded = true;
                node.expanded = false;
            }
            self.rebuild_flat_rows();
            return false;
        }
        let ancestors = self.collect_ancestor_keys(path);
        for child in &mut children {
            if ancestors.contains(&child.canonical_key()) {
                child.cycle_detected = true;
                child.loaded = true;
                child.expanded = false;
                child.children.clear();
            }
        }
        let Some(node) = self.node_at_path_mut(path) else {
            return false;
        };
        node.children = children;
        node.loaded = true;
        node.loading = false;
        node.expanded = !node.children.is_empty();
        self.rebuild_flat_rows();
        true
    }

    /// Apply async `callHierarchy/incomingCalls` results to the node at `path`.
    pub fn apply_call_incoming_children(
        &mut self,
        path: &[usize],
        calls: Vec<CallHierarchyIncomingCall>,
    ) -> bool {
        let children = calls
            .into_iter()
            .map(|c| {
                let mut child = call_item_to_node(&c.from, false, false);
                child.call_sites = c.from_ranges.iter().copied().map(lsp_range_to_editor).collect();
                if let Some(first_range) = child.call_sites.first().copied() {
                    child.selection_range = first_range;
                }
                child
            })
            .collect();
        self.set_node_children(path, children)
    }

    /// Apply async `callHierarchy/outgoingCalls` results to the node at `path`.
    pub fn apply_call_outgoing_children(
        &mut self,
        path: &[usize],
        calls: Vec<CallHierarchyOutgoingCall>,
    ) -> bool {
        let children = calls
            .into_iter()
            .map(|c| {
                let mut child = call_item_to_node(&c.to, false, false);
                child.call_sites = c.from_ranges.iter().copied().map(lsp_range_to_editor).collect();
                child
            })
            .collect();
        self.set_node_children(path, children)
    }

    /// Apply async `typeHierarchy/{supertypes,subtypes}` results to the node at `path`.
    pub fn apply_type_children(
        &mut self,
        path: &[usize],
        relatives: Vec<TypeHierarchyItem>,
    ) -> bool {
        let children = relatives
            .into_iter()
            .map(|item| type_item_to_node(&item, false, false))
            .collect();
        self.set_node_children(path, children)
    }

    /// Clear `loading` flag if an async child request failed so the user can retry later.
    pub fn mark_node_load_failed(&mut self, path: &[usize]) {
        if let Some(node) = self.node_at_path_mut(path) {
            node.loading = false;
            node.expanded = false;
        }
        self.rebuild_flat_rows();
    }

    /// Expand the node at `path`, triggering lazy loading via the installed callback or
    /// enqueueing a [`HierarchyLazyLoadRequest`] when the node has not yet been loaded.
    pub fn expand_node(&mut self, path: &[usize]) -> bool {
        if path.len() >= MAX_HIERARCHY_DEPTH {
            return false;
        }
        let mode = self.mode;
        let req_opt = {
            let Some(node) = self.node_at_path_mut(path) else {
                return false;
            };
            if node.cycle_detected {
                return false;
            }
            if node.loaded {
                if !node.children.is_empty() && !node.expanded {
                    node.expanded = true;
                    None
                } else {
                    return false;
                }
            } else if node.loading {
                return false;
            } else {
                let req = match mode {
                    HierarchyMode::CallIncoming => {
                        node.raw_call_item
                            .clone()
                            .map(|item| HierarchyLazyLoadRequest::CallIncoming {
                                path: path.to_vec(),
                                item,
                            })
                    }
                    HierarchyMode::CallOutgoing => {
                        node.raw_call_item
                            .clone()
                            .map(|item| HierarchyLazyLoadRequest::CallOutgoing {
                                path: path.to_vec(),
                                item,
                            })
                    }
                    HierarchyMode::TypeSupertypes => {
                        node.raw_type_item
                            .clone()
                            .map(|item| HierarchyLazyLoadRequest::TypeSupertypes {
                                path: path.to_vec(),
                                item,
                            })
                    }
                    HierarchyMode::TypeSubtypes => {
                        node.raw_type_item
                            .clone()
                            .map(|item| HierarchyLazyLoadRequest::TypeSubtypes {
                                path: path.to_vec(),
                                item,
                            })
                    }
                };
                if req.is_some() {
                    node.loading = true;
                }
                req
            }
        };

        if let Some(req) = req_opt {
            if let Some(loader) = self.child_loader.clone() {
                if let Some(children) = loader(&req) {
                    return self.set_node_children(path, children);
                }
            }
            self.pending_load_requests.push(req);
        }

        self.rebuild_flat_rows();
        true
    }

    /// Collapse the node at `path`.
    pub fn collapse_node(&mut self, path: &[usize]) -> bool {
        let Some(node) = self.node_at_path_mut(path) else {
            return false;
        };
        if !node.expanded {
            return false;
        }
        node.expanded = false;
        self.rebuild_flat_rows();
        true
    }

    /// Toggle expansion state for the row at `flat_idx`.
    pub fn toggle_row(&mut self, flat_idx: usize) -> bool {
        let Some(row) = self.flat_rows.get(flat_idx).cloned() else {
            return false;
        };
        if row.expanded {
            self.collapse_node(&row.path)
        } else {
            self.expand_node(&row.path)
        }
    }

    pub fn rebuild_flat_rows(&mut self) {
        self.flat_rows.clear();
        if let Some(root) = &self.root {
            let mut path = Vec::new();
            Self::flatten_node(root, 0, &mut path, &mut self.flat_rows);
        }
        if self.selected_index >= self.flat_rows.len() {
            self.selected_index = self.flat_rows.len().saturating_sub(1);
        }
        if self.scroll_offset >= self.flat_rows.len() && !self.flat_rows.is_empty() {
            self.scroll_offset = self.flat_rows.len().saturating_sub(1);
        }
    }

    fn flatten_node(
        node: &HierarchyItemNode,
        depth: usize,
        path: &mut Vec<usize>,
        out: &mut Vec<FlatHierarchyRow>,
    ) {
        out.push(FlatHierarchyRow {
            depth,
            label: format!("[{}] {}", node.kind_label, node.name),
            detail: node.detail.clone().unwrap_or_default(),
            uri: node.uri.clone(),
            range: node.selection_range,
            has_children: node.is_expandable(),
            expanded: node.expanded,
            path: path.clone(),
            loaded: node.loaded,
            loading: node.loading,
            cycle_detected: node.cycle_detected,
        });
        if node.expanded && depth < MAX_HIERARCHY_DEPTH {
            for (idx, child) in node.children.iter().enumerate() {
                path.push(idx);
                Self::flatten_node(child, depth + 1, path, out);
                path.pop();
            }
        }
    }

    pub fn selected_row(&self) -> Option<&FlatHierarchyRow> {
        self.flat_rows.get(self.selected_index)
    }

    fn visible_row_capacity(&self, bounds: Rect) -> usize {
        let list_h = (bounds.height() - Self::HEADER_HEIGHT).max(0.0);
        ((list_h / Self::ROW_HEIGHT).floor() as usize).max(1)
    }

    fn max_scroll_offset(&self, bounds: Rect) -> usize {
        let cap = self.visible_row_capacity(bounds);
        self.flat_rows.len().saturating_sub(cap)
    }

    pub fn ensure_selected_visible(&mut self, bounds: Rect) {
        if self.flat_rows.is_empty() {
            self.scroll_offset = 0;
            return;
        }
        let cap = self.visible_row_capacity(bounds);
        if self.selected_index < self.scroll_offset {
            self.scroll_offset = self.selected_index;
        } else if self.selected_index >= self.scroll_offset + cap {
            self.scroll_offset = self.selected_index + 1 - cap;
        }
        self.scroll_offset = self.scroll_offset.min(self.max_scroll_offset(bounds));
    }

    fn select_parent_of_current(&mut self, bounds: Rect) {
        let Some(cur_path) = self.flat_rows.get(self.selected_index).map(|r| r.path.clone()) else {
            return;
        };
        if cur_path.is_empty() {
            return;
        }
        let parent_path = &cur_path[..cur_path.len() - 1];
        if let Some(parent_idx) = self.flat_rows.iter().position(|r| r.path.as_slice() == parent_path)
        {
            self.selected_index = parent_idx;
            self.ensure_selected_visible(bounds);
        }
    }
}

impl View for HierarchyView {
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
        *self.last_bounds.lock() = Some(bounds);

        scene.push_finite_quad(Quad::new(bounds).with_background(theme.sidebar_bg));
        let header = Rect::from_xywh(
            bounds.min_x(),
            bounds.min_y(),
            bounds.width(),
            Self::HEADER_HEIGHT,
        );
        scene.push_finite_quad(
            Quad::new(header)
                .with_background(theme.panel_bg)
                .with_border_edges(theme.panel_border, Edges::new(0.0, 0.0, 1.0, 0.0)),
        );
        scene.push_finite_text(
            GlyphRun::new(
                self.mode.title().to_string(),
                Point::new(header.min_x() + 8.0, header.min_y() + 6.0),
                Rect::from_xywh(
                    header.min_x() + 8.0,
                    header.min_y() + 4.0,
                    (header.width() - 72.0).max(20.0),
                    font.line_height,
                ),
                theme.editor_foreground,
                font.font_size * 0.85,
            )
            .with_font_metrics(font),
        );

        // Switch direction button at top-right of header
        let toggle_label = "Flip";
        let btn_rect = Rect::from_xywh(
            header.max_x() - 48.0,
            header.min_y() + 4.0,
            40.0,
            Self::HEADER_HEIGHT - 8.0,
        );
        if btn_rect.is_finite_positive() {
            scene.push_finite_quad(
                Quad::new(btn_rect)
                    .with_background(theme.activity_bar_bg)
                    .with_border_edges(theme.panel_border, Edges::all(1.0))
                    .with_corner_radius(3.0),
            );
            scene.push_finite_text(
                GlyphRun::new(
                    toggle_label.to_string(),
                    Point::new(btn_rect.min_x() + 6.0, btn_rect.min_y() + 2.0),
                    btn_rect,
                    theme.editor_foreground,
                    font.font_size * 0.8,
                )
                .with_font_metrics(font),
            );
        }

        if self.flat_rows.is_empty() {
            scene.push_finite_text(
                GlyphRun::new(
                    "No hierarchy results".to_string(),
                    Point::new(
                        bounds.min_x() + 12.0,
                        bounds.min_y() + Self::HEADER_HEIGHT + 12.0,
                    ),
                    Rect::from_xywh(
                        bounds.min_x() + 12.0,
                        bounds.min_y() + Self::HEADER_HEIGHT + 12.0,
                        (bounds.width() - 24.0).max(20.0),
                        font.line_height,
                    ),
                    theme.editor_line_number,
                    font.font_size,
                )
                .with_font_metrics(font),
            );
            return;
        }

        let list_y = bounds.min_y() + Self::HEADER_HEIGHT;
        let list_h = (bounds.height() - Self::HEADER_HEIGHT).max(0.0);
        let list_rect = Rect::from_xywh(bounds.min_x(), list_y, bounds.width(), list_h);
        let max_rows = self.visible_row_capacity(bounds);
        let clamped_scroll = self.scroll_offset.min(self.max_scroll_offset(bounds));

        if list_rect.is_finite_positive() {
            scene.push_clip(list_rect);
        }

        for (vis_idx, row) in self
            .flat_rows
            .iter()
            .skip(clamped_scroll)
            .take(max_rows)
            .enumerate()
        {
            let actual_idx = clamped_scroll + vis_idx;
            let ry = list_y + vis_idx as f32 * Self::ROW_HEIGHT;
            let rrect = Rect::from_xywh(bounds.min_x(), ry, bounds.width(), Self::ROW_HEIGHT);
            if actual_idx == self.selected_index {
                scene.push_finite_quad(Quad::new(rrect).with_background(theme.editor_selection));
            }
            let indent = 8.0 + row.depth as f32 * 14.0;
            let prefix = if row.loading {
                "⟳ "
            } else if row.cycle_detected {
                "↺ "
            } else if row.has_children {
                if row.expanded {
                    "▾ "
                } else {
                    "▸ "
                }
            } else {
                "  "
            };
            let suffix = if row.cycle_detected {
                " (cycle)".to_string()
            } else if row.detail.is_empty() {
                String::new()
            } else {
                format!(" ({})", row.detail)
            };
            let text = format!("{}{}{}", prefix, row.label, suffix);
            let fg = if row.cycle_detected {
                theme.editor_line_number
            } else {
                theme.editor_foreground
            };
            let _ = push_label_glyph_runs(
                scene,
                &text,
                Point::new(bounds.min_x() + indent, ry + 3.0),
                Rect::from_xywh(
                    bounds.min_x() + indent,
                    ry + 3.0,
                    (bounds.width() - indent - 10.0).max(16.0),
                    Self::ROW_HEIGHT,
                ),
                font,
                font.font_size * 0.9,
                fg,
                false,
                false,
                false,
            );
        }

        if list_rect.is_finite_positive() {
            scene.pop_clip();
            theme.push_scrollbar(
                scene,
                list_rect,
                self.flat_rows.len() as f32 * Self::ROW_HEIGHT,
                clamped_scroll as f32 * Self::ROW_HEIGHT,
            );
        }
    }

    fn handle_event(&mut self, event: &InputEvent, bounds: Rect) -> EventResult {
        if !bounds.is_finite_positive() {
            return EventResult::Ignored;
        }
        match event {
            InputEvent::ScrollWheel(scroll) => {
                if !scroll.position.x.is_finite()
                    || !scroll.position.y.is_finite()
                    || !scroll.delta_y.is_finite()
                    || !bounds.contains(scroll.position)
                {
                    return EventResult::Ignored;
                }
                let max_off = self.max_scroll_offset(bounds);
                let delta_rows = (-scroll.delta_y / Self::ROW_HEIGHT).round() as isize;
                let step = if delta_rows == 0 && scroll.delta_y.abs() > 0.0 {
                    if scroll.delta_y < 0.0 { 1 } else { -1 }
                } else {
                    delta_rows
                };
                let next = (self.scroll_offset as isize + step).clamp(0, max_off as isize) as usize;
                self.scroll_offset = next;
                EventResult::Consumed
            }
            InputEvent::MouseDown(mouse) if mouse.button == MouseButton::Left => {
                if !mouse.position.x.is_finite()
                    || !mouse.position.y.is_finite()
                    || !bounds.contains(mouse.position)
                {
                    return EventResult::Ignored;
                }
                let btn_rect = Rect::from_xywh(
                    bounds.max_x() - 48.0,
                    bounds.min_y() + 4.0,
                    40.0,
                    Self::HEADER_HEIGHT - 8.0,
                );
                if btn_rect.contains(mouse.position) {
                    let next_mode = self.mode.opposite();
                    self.last_action = Some(HierarchyAction::SwitchMode(next_mode));
                    return EventResult::Consumed;
                }
                if mouse.position.y >= bounds.min_y() + Self::HEADER_HEIGHT {
                    let idx = self.scroll_offset
                        + ((mouse.position.y - bounds.min_y() - Self::HEADER_HEIGHT)
                            / Self::ROW_HEIGHT)
                            .floor()
                            .max(0.0) as usize;
                    if let Some(row) = self.flat_rows.get(idx).cloned() {
                        self.selected_index = idx;
                        let chevron_x = bounds.min_x() + 8.0 + row.depth as f32 * 14.0;
                        let clicked_chevron = row.has_children
                            && mouse.position.x >= chevron_x - 4.0
                            && mouse.position.x <= chevron_x + 18.0;
                        if clicked_chevron {
                            self.toggle_row(idx);
                            self.ensure_selected_visible(bounds);
                        } else {
                            if mouse.is_double_click() && row.has_children {
                                self.toggle_row(idx);
                            }
                            self.last_action = Some(HierarchyAction::NavigateTo {
                                uri: row.uri,
                                range: row.range,
                            });
                        }
                    }
                }
                EventResult::Consumed
            }
            InputEvent::KeyDown(key) => match key.key {
                KeyCode::ArrowDown => {
                    if !self.flat_rows.is_empty() {
                        self.selected_index =
                            (self.selected_index + 1).min(self.flat_rows.len() - 1);
                        self.ensure_selected_visible(bounds);
                    }
                    EventResult::Consumed
                }
                KeyCode::ArrowUp => {
                    self.selected_index = self.selected_index.saturating_sub(1);
                    self.ensure_selected_visible(bounds);
                    EventResult::Consumed
                }
                KeyCode::ArrowRight => {
                    if let Some(row) = self.flat_rows.get(self.selected_index).cloned() {
                        if !row.expanded && row.has_children {
                            self.expand_node(&row.path);
                            self.ensure_selected_visible(bounds);
                        } else if row.expanded
                            && self
                                .node_at_path(&row.path)
                                .is_some_and(|n| !n.children.is_empty())
                            && self.selected_index + 1 < self.flat_rows.len()
                        {
                            self.selected_index += 1;
                            self.ensure_selected_visible(bounds);
                        }
                    }
                    EventResult::Consumed
                }
                KeyCode::ArrowLeft => {
                    if let Some(row) = self.flat_rows.get(self.selected_index).cloned() {
                        if row.expanded {
                            self.collapse_node(&row.path);
                            self.ensure_selected_visible(bounds);
                        } else {
                            self.select_parent_of_current(bounds);
                        }
                    }
                    EventResult::Consumed
                }
                KeyCode::PageDown => {
                    if !self.flat_rows.is_empty() {
                        let step = self.visible_row_capacity(bounds);
                        self.selected_index =
                            (self.selected_index + step).min(self.flat_rows.len() - 1);
                        self.ensure_selected_visible(bounds);
                    }
                    EventResult::Consumed
                }
                KeyCode::PageUp => {
                    let step = self.visible_row_capacity(bounds);
                    self.selected_index = self.selected_index.saturating_sub(step);
                    self.ensure_selected_visible(bounds);
                    EventResult::Consumed
                }
                KeyCode::Home => {
                    self.selected_index = 0;
                    self.ensure_selected_visible(bounds);
                    EventResult::Consumed
                }
                KeyCode::End => {
                    if !self.flat_rows.is_empty() {
                        self.selected_index = self.flat_rows.len() - 1;
                        self.ensure_selected_visible(bounds);
                    }
                    EventResult::Consumed
                }
                KeyCode::Enter => {
                    if let Some(row) = self.flat_rows.get(self.selected_index) {
                        self.last_action = Some(HierarchyAction::NavigateTo {
                            uri: row.uri.clone(),
                            range: row.range,
                        });
                    }
                    EventResult::Consumed
                }
                _ => EventResult::Ignored,
            },
            _ => EventResult::Ignored,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustcode_platform::keybindings::Modifiers;
    use rustcode_platform::render::{KeyEvent, MouseEvent, ScrollEvent};
    use rustcode_protocols::lsp::LspPosition;

    fn make_call_item(name: &str, file: &str, line: u32) -> CallHierarchyItem {
        CallHierarchyItem {
            name: name.to_string(),
            kind: SymbolKind::Function,
            tags: None,
            detail: Some(file.to_string()),
            uri: format!("file:///{file}"),
            range: LspRange::new(LspPosition::new(line, 0), LspPosition::new(line + 3, 1)),
            selection_range: LspRange::new(
                LspPosition::new(line, 3),
                LspPosition::new(line, 3 + name.len() as u32),
            ),
            data: None,
        }
    }

    fn make_type_item(name: &str, file: &str, line: u32) -> TypeHierarchyItem {
        TypeHierarchyItem {
            name: name.to_string(),
            kind: SymbolKind::Struct,
            tags: None,
            detail: Some(file.to_string()),
            uri: format!("file:///{file}"),
            range: LspRange::new(LspPosition::new(line, 0), LspPosition::new(line + 5, 1)),
            selection_range: LspRange::new(
                LspPosition::new(line, 7),
                LspPosition::new(line, 7 + name.len() as u32),
            ),
            data: None,
        }
    }

    #[test]
    fn test_hierarchy_view_call_and_type_modes() {
        let mut view = HierarchyView::new();
        let root = make_call_item("compute", "src/lib.rs", 1);
        let caller = CallHierarchyIncomingCall {
            from: make_call_item("main", "src/main.rs", 10),
            from_ranges: vec![LspRange::new(
                LspPosition::new(12, 4),
                LspPosition::new(12, 11),
            )],
        };
        view.set_call_incoming(root, vec![caller]);
        assert_eq!(view.flat_rows.len(), 2);
        assert_eq!(view.flat_rows[1].depth, 1);

        let bounds = Rect::from_xywh(0.0, 0.0, 300.0, 400.0);
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();
        let mut scene = Scene::new();
        view.render(bounds, &theme, &font, &mut scene);
        assert!(scene.contains_text("CALL HIERARCHY: INCOMING"));
        assert!(scene.contains_text("main"));
    }

    #[test]
    fn test_hierarchy_multi_level_lazy_expansion_and_cycle_guard() {
        let mut view = HierarchyView::new();
        let root = make_call_item("leaf", "src/lib.rs", 1);
        let mid = make_call_item("middle", "src/mid.rs", 5);
        let top = make_call_item("entry", "src/main.rs", 20);

        view.set_call_incoming(
            root.clone(),
            vec![CallHierarchyIncomingCall {
                from: mid.clone(),
                from_ranges: vec![LspRange::new(
                    LspPosition::new(7, 2),
                    LspPosition::new(7, 6),
                )],
            }],
        );
        assert_eq!(view.flat_rows.len(), 2);
        assert!(view.flat_rows[1].has_children);
        assert!(!view.flat_rows[1].loaded);

        // Expand `middle` via async request queue
        assert!(view.expand_node(&[0]));
        let reqs = view.take_pending_load_requests();
        assert_eq!(reqs.len(), 1);
        assert!(matches!(
            &reqs[0],
            HierarchyLazyLoadRequest::CallIncoming { path, item }
                if path == &[0] && item.name == "middle"
        ));
        assert!(view.flat_rows[1].loading);

        // Apply incoming calls returning `entry` AND a cyclic back-edge to `leaf`
        assert!(view.apply_call_incoming_children(
            &[0],
            vec![
                CallHierarchyIncomingCall {
                    from: top.clone(),
                    from_ranges: vec![],
                },
                CallHierarchyIncomingCall {
                    from: root.clone(),
                    from_ranges: vec![],
                },
            ]
        ));
        assert_eq!(view.flat_rows.len(), 4);
        assert_eq!(view.flat_rows[2].depth, 2);
        assert!(view.flat_rows[2].label.contains("entry"));
        assert!(!view.flat_rows[2].cycle_detected);

        // Ancestor cycle guard must flag `leaf` as cycle and refuse further expansion
        assert!(view.flat_rows[3].cycle_detected);
        assert!(!view.flat_rows[3].has_children);
        assert!(!view.expand_node(&[0, 1]));
        assert!(view.take_pending_load_requests().is_empty());
    }

    #[test]
    fn test_hierarchy_sync_callback_type_hierarchy_and_keyboard_navigation() {
        let mut view = HierarchyView::new();
        let child = make_type_item("AdminUser", "src/user.rs", 30);
        let base = make_type_item("User", "src/user.rs", 10);
        let entity = make_type_item("Entity", "src/entity.rs", 1);

        let entity_clone = entity.clone();
        view.set_child_loader(Arc::new(move |req| match req {
            HierarchyLazyLoadRequest::TypeSupertypes { item, .. } if item.name == "User" => {
                Some(vec![type_item_to_node(&entity_clone, false, true)])
            }
            _ => Some(Vec::new()),
        }));

        view.set_type_hierarchy(HierarchyMode::TypeSupertypes, child, vec![base]);
        let bounds = Rect::from_xywh(0.0, 0.0, 320.0, 140.0);

        // ArrowDown -> select User, ArrowRight -> lazily loads Entity synchronously
        view.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::ArrowDown, Modifiers::none())),
            bounds,
        );
        assert_eq!(view.selected_index, 1);
        view.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::ArrowRight, Modifiers::none())),
            bounds,
        );
        assert_eq!(view.flat_rows.len(), 3);
        assert!(view.flat_rows[2].label.contains("Entity"));

        // ArrowRight again steps into first child (Entity)
        view.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::ArrowRight, Modifiers::none())),
            bounds,
        );
        assert_eq!(view.selected_index, 2);

        // ArrowLeft from leaf jumps back to parent (User)
        view.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::ArrowLeft, Modifiers::none())),
            bounds,
        );
        assert_eq!(view.selected_index, 1);

        // ArrowLeft on expanded User collapses it
        view.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::ArrowLeft, Modifiers::none())),
            bounds,
        );
        assert_eq!(view.flat_rows.len(), 2);

        // Enter navigates to User
        view.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Enter, Modifiers::none())),
            bounds,
        );
        assert!(matches!(
            view.last_action,
            Some(HierarchyAction::NavigateTo { ref uri, .. }) if uri == "file:///src/user.rs"
        ));
    }

    #[test]
    fn test_hierarchy_vertical_scrolling_wheel_and_keyboard() {
        let mut view = HierarchyView::new();
        let root = make_call_item("root", "src/lib.rs", 0);
        let callers: Vec<CallHierarchyIncomingCall> = (0..25)
            .map(|i| CallHierarchyIncomingCall {
                from: make_call_item(&format!("caller_{i}"), "src/callers.rs", i * 5 + 1),
                from_ranges: vec![],
            })
            .collect();
        view.set_call_incoming(root, callers);
        assert_eq!(view.flat_rows.len(), 26);

        // Small viewport fitting ~4 rows
        let bounds = Rect::from_xywh(0.0, 0.0, 280.0, 120.0);
        let res = view.handle_event(
            &InputEvent::ScrollWheel(ScrollEvent::new(Point::new(100.0, 80.0), 0.0, -88.0)),
            bounds,
        );
        assert_eq!(res, EventResult::Consumed);
        assert!(view.scroll_offset > 0);

        // NaN delta must not crash or corrupt scroll_offset
        let res_nan = view.handle_event(
            &InputEvent::ScrollWheel(ScrollEvent::new(Point::new(100.0, 80.0), 0.0, f32::NAN)),
            bounds,
        );
        assert_eq!(res_nan, EventResult::Ignored);

        // End jumps to bottom and scrolls into view
        view.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::End, Modifiers::none())),
            bounds,
        );
        assert_eq!(view.selected_index, 25);
        assert!(view.scroll_offset >= 20);
    }

    #[test]
    fn test_peek_hierarchy_widget_preview_and_actions() {
        let mut peek = PeekHierarchyWidget::new();
        peek.set_preview_document(
            "file:///src/main.rs",
            "fn helper() {}\nfn main() {\n    compute();\n}\n",
        );
        let root = make_call_item("compute", "src/lib.rs", 1);
        let caller = CallHierarchyIncomingCall {
            from: make_call_item("main", "src/main.rs", 1),
            from_ranges: vec![LspRange::new(
                LspPosition::new(2, 4),
                LspPosition::new(2, 11),
            )],
        };
        peek.open_call_incoming(5, root, vec![caller]);
        assert!(peek.is_open);

        let bounds = Rect::from_xywh(20.0, 100.0, 720.0, 260.0);
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();

        // Navigate down to `main` -> preview switches to src/main.rs
        peek.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::ArrowDown, Modifiers::none())),
            bounds,
        );
        assert_eq!(peek.preview_uri.as_deref(), Some("file:///src/main.rs"));

        let mut scene = Scene::new();
        peek.render(bounds, &theme, &font, &mut scene);
        assert!(scene.contains_text("compute();"));
        assert!(scene.contains_text("main"));

        // Enter emits NavigateAndClose
        peek.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Enter, Modifiers::none())),
            bounds,
        );
        assert!(matches!(
            peek.take_last_action(),
            Some(PeekHierarchyAction::NavigateAndClose { ref uri, .. }) if uri == "file:///src/main.rs"
        ));

        // Escape closes peek widget
        peek.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Escape, Modifiers::none())),
            bounds,
        );
        assert!(!peek.is_open);
        assert_eq!(peek.take_last_action(), Some(PeekHierarchyAction::Close));
    }

    #[test]
    fn test_hierarchy_chevron_click_expands_node() {
        let mut view = HierarchyView::new();
        let root = make_call_item("root", "src/lib.rs", 1);
        let child = make_call_item("caller", "src/app.rs", 10);
        view.set_call_incoming(
            root,
            vec![CallHierarchyIncomingCall {
                from: child,
                from_ranges: vec![],
            }],
        );
        let bounds = Rect::from_xywh(0.0, 0.0, 300.0, 240.0);
        // Row 1 (depth 1) chevron is around x = 8 + 14 = 22, y = 28 + 22 + 10 = 60
        let click = InputEvent::MouseDown(MouseEvent::new(Point::new(24.0, 60.0), MouseButton::Left));
        assert_eq!(view.handle_event(&click, bounds), EventResult::Consumed);
        assert_eq!(view.take_pending_load_requests().len(), 1);
    }
}
