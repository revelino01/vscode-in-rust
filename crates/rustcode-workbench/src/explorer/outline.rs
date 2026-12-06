//! Explorer Outline pane model displaying a hierarchical tree of LSP `DocumentSymbol`s
//! with sorting (Position / Name / Kind), Follow Cursor, and live filtering.

use rustcode_protocols::lsp::types::{DocumentSymbol, LspPosition, LspRange, SymbolInformation, SymbolKind};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

/// Sorting mode for the Explorer Outline pane (`outline.sortBy`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum OutlineSortOrder {
    #[default]
    ByPosition,
    ByName,
    ByKind,
}

impl OutlineSortOrder {
    pub fn from_config_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "name" | "byname" => Self::ByName,
            "kind" | "category" | "bykind" => Self::ByKind,
            _ => Self::ByPosition,
        }
    }
}

/// Tree node representing a symbol in the Explorer Outline pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutlineSymbolNode {
    pub id: String,
    pub name: String,
    pub detail: Option<String>,
    pub kind: SymbolKind,
    pub range: LspRange,
    pub selection_range: LspRange,
    pub children: Vec<OutlineSymbolNode>,
}

/// Flattened visible row emitted by [`OutlineSectionState::flattened_rows`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutlineRow {
    pub id: String,
    pub name: String,
    pub detail: Option<String>,
    pub kind: SymbolKind,
    pub depth: usize,
    pub has_children: bool,
    pub is_expanded: bool,
    pub is_selected: bool,
    pub range: LspRange,
    pub selection_range: LspRange,
}

fn symbol_kind_rank(kind: SymbolKind) -> u8 {
    match kind {
        SymbolKind::File => 0,
        SymbolKind::Module | SymbolKind::Namespace | SymbolKind::Package => 1,
        SymbolKind::Class | SymbolKind::Struct | SymbolKind::Interface | SymbolKind::Enum => 2,
        SymbolKind::Constructor => 3,
        SymbolKind::Method | SymbolKind::Function => 4,
        SymbolKind::Property | SymbolKind::Field | SymbolKind::EnumMember => 5,
        SymbolKind::Constant | SymbolKind::Variable => 6,
        _ => 7,
    }
}

pub fn symbol_kind_codicon(kind: SymbolKind) -> &'static str {
    match kind {
        SymbolKind::File => "symbol-file",
        SymbolKind::Module | SymbolKind::Namespace | SymbolKind::Package => "symbol-namespace",
        SymbolKind::Class => "symbol-class",
        SymbolKind::Method => "symbol-method",
        SymbolKind::Property => "symbol-property",
        SymbolKind::Field => "symbol-field",
        SymbolKind::Constructor => "symbol-constructor",
        SymbolKind::Enum => "symbol-enum",
        SymbolKind::Interface => "symbol-interface",
        SymbolKind::Function => "symbol-function",
        SymbolKind::Variable => "symbol-variable",
        SymbolKind::Constant => "symbol-constant",
        SymbolKind::String => "symbol-string",
        SymbolKind::Number => "symbol-number",
        SymbolKind::Boolean => "symbol-boolean",
        SymbolKind::Array => "symbol-array",
        SymbolKind::Object => "symbol-object",
        SymbolKind::Key => "symbol-key",
        SymbolKind::Null => "symbol-null",
        SymbolKind::EnumMember => "symbol-enum-member",
        SymbolKind::Struct => "symbol-struct",
        SymbolKind::Event => "symbol-event",
        SymbolKind::Operator => "symbol-operator",
        SymbolKind::TypeParameter => "symbol-type-parameter",
    }
}

fn position_in_range(pos: LspPosition, range: LspRange) -> bool {
    let after_start = pos.line > range.start.line
        || (pos.line == range.start.line && pos.character >= range.start.character);
    let before_end = pos.line < range.end.line
        || (pos.line == range.end.line && pos.character <= range.end.character);
    after_start && before_end
}

/// Complete state of the Explorer Outline pane.
#[derive(Debug, Clone)]
pub struct OutlineSectionState {
    pub collapsed: bool,
    pub symbols: Vec<OutlineSymbolNode>,
    pub expanded_ids: HashSet<String>,
    pub selected_id: Option<String>,
    pub sort_order: OutlineSortOrder,
    pub follow_cursor: bool,
    pub filter_query: String,
}

impl Default for OutlineSectionState {
    fn default() -> Self {
        Self::new()
    }
}

impl OutlineSectionState {
    pub fn new() -> Self {
        Self {
            collapsed: false,
            symbols: Vec::new(),
            expanded_ids: HashSet::new(),
            selected_id: None,
            sort_order: OutlineSortOrder::ByPosition,
            follow_cursor: true,
            filter_query: String::new(),
        }
    }

    /// Replace the outline tree from LSP hierarchical [`DocumentSymbol`]s, expanding top-level
    /// container symbols automatically.
    pub fn set_document_symbols(&mut self, docs: Vec<DocumentSymbol>) {
        fn convert(prefix: &str, items: Vec<DocumentSymbol>) -> Vec<OutlineSymbolNode> {
            items
                .into_iter()
                .enumerate()
                .map(|(idx, sym)| {
                    let id = format!(
                        "{prefix}/{idx}:{}:{}:{}",
                        sym.name, sym.selection_range.start.line, sym.selection_range.start.character
                    );
                    let children = sym
                        .children
                        .map(|c| convert(&id, c))
                        .unwrap_or_default();
                    OutlineSymbolNode {
                        id,
                        name: sym.name,
                        detail: sym.detail,
                        kind: sym.kind,
                        range: sym.range,
                        selection_range: sym.selection_range,
                        children,
                    }
                })
                .collect()
        }

        self.symbols = convert("root", docs);
        self.expanded_ids.clear();
        for node in &self.symbols {
            if !node.children.is_empty() {
                self.expanded_ids.insert(node.id.clone());
            }
        }
        if let Some(sel) = &self.selected_id {
            if self.find_symbol(sel).is_none() {
                self.selected_id = None;
            }
        }
    }

    /// Populate the outline tree from flat LSP [`SymbolInformation`] items (grouping by `container_name`
    /// when a matching container symbol exists).
    pub fn set_symbol_informations(&mut self, infos: Vec<SymbolInformation>) {
        let mut nodes: Vec<OutlineSymbolNode> = infos
            .into_iter()
            .enumerate()
            .map(|(idx, info)| {
                let id = format!(
                    "sym/{idx}:{}:{}:{}",
                    info.name,
                    info.location.range.start.line,
                    info.location.range.start.character
                );
                OutlineSymbolNode {
                    id,
                    name: info.name,
                    detail: info.container_name,
                    kind: info.kind,
                    range: info.location.range,
                    selection_range: info.location.range,
                    children: Vec::new(),
                }
            })
            .collect();
        // Nest children under matching container by name when unambiguous (O(N)).
        let mut roots: Vec<OutlineSymbolNode> = Vec::with_capacity(nodes.len());
        let mut pending: Vec<OutlineSymbolNode> = Vec::new();
        for node in nodes.drain(..) {
            if node.detail.is_some() {
                pending.push(node);
            } else {
                roots.push(node);
            }
        }
        if !pending.is_empty() {
            let mut root_index_by_name: HashMap<String, usize> =
                HashMap::with_capacity(roots.len());
            for (idx, root) in roots.iter().enumerate() {
                root_index_by_name.entry(root.name.clone()).or_insert(idx);
            }
            for child in pending {
                if let Some(container) = &child.detail {
                    if let Some(&parent_idx) = root_index_by_name.get(container) {
                        roots[parent_idx].children.push(child);
                        continue;
                    }
                }
                let idx = roots.len();
                root_index_by_name.entry(child.name.clone()).or_insert(idx);
                roots.push(child);
            }
        }
        self.symbols = roots;
        self.expanded_ids.clear();
        for node in &self.symbols {
            if !node.children.is_empty() {
                self.expanded_ids.insert(node.id.clone());
            }
        }
    }

    pub fn clear(&mut self) {
        self.symbols.clear();
        self.expanded_ids.clear();
        self.selected_id = None;
    }

    pub fn set_sort_order(&mut self, order: OutlineSortOrder) {
        self.sort_order = order;
    }

    pub fn set_filter(&mut self, query: impl Into<String>) {
        self.filter_query = query.into();
    }

    pub fn toggle_expanded(&mut self, id: &str) {
        if !self.expanded_ids.remove(id) {
            self.expanded_ids.insert(id.to_string());
        }
    }

    pub fn find_symbol(&self, id: &str) -> Option<&OutlineSymbolNode> {
        fn visit<'a>(nodes: &'a [OutlineSymbolNode], id: &str) -> Option<&'a OutlineSymbolNode> {
            for node in nodes {
                if node.id == id {
                    return Some(node);
                }
                if let Some(found) = visit(&node.children, id) {
                    return Some(found);
                }
            }
            None
        }
        visit(&self.symbols, id)
    }

    /// Follow editor cursor position (`0`-based line & character): selects the deepest enclosing
    /// symbol and expands all of its ancestor nodes when `follow_cursor` is enabled.
    pub fn update_cursor_position(&mut self, line: u32, character: u32) -> Option<String> {
        if !self.follow_cursor {
            return self.selected_id.clone();
        }
        let pos = LspPosition::new(line, character);

        fn find_path(
            nodes: &[OutlineSymbolNode],
            pos: LspPosition,
            ancestors: &mut Vec<String>,
        ) -> Option<String> {
            for node in nodes {
                if position_in_range(pos, node.range) {
                    ancestors.push(node.id.clone());
                    if let Some(deeper) = find_path(&node.children, pos, ancestors) {
                        return Some(deeper);
                    }
                    return Some(node.id.clone());
                }
            }
            None
        }

        let mut ancestors = Vec::new();
        let found = find_path(&self.symbols, pos, &mut ancestors);
        if let Some(ref target_id) = found {
            for anc in &ancestors {
                if anc != target_id {
                    self.expanded_ids.insert(anc.clone());
                }
            }
            self.selected_id = Some(target_id.clone());
        }
        found
    }

    /// Return visible outline rows sorted according to `self.sort_order` and filtered by
    /// `self.filter_query` (retaining ancestor nodes of matching descendants).
    pub fn flattened_rows(&self) -> Vec<OutlineRow> {
        self.flattened_rows_limited(usize::MAX)
    }

    /// Return at most `limit` visible outline rows sorted according to `self.sort_order` and
    /// filtered by `self.filter_query`, avoiding O(N) row allocations when only the viewport slice
    /// can be displayed.
    pub fn flattened_rows_limited(&self, limit: usize) -> Vec<OutlineRow> {
        if limit == 0 || self.symbols.is_empty() {
            return Vec::new();
        }
        let query = self.filter_query.trim().to_ascii_lowercase();
        let mut out = Vec::with_capacity(self.symbols.len().min(limit));
        self.flatten_nodes(&self.symbols, 0, &query, limit, &mut out);
        out
    }

    fn node_or_descendant_matches(node: &OutlineSymbolNode, query_lower: &str) -> bool {
        if query_lower.is_empty() {
            return true;
        }
        if node.name.to_ascii_lowercase().contains(query_lower) {
            return true;
        }
        node.children
            .iter()
            .any(|c| Self::node_or_descendant_matches(c, query_lower))
    }

    fn flatten_nodes(
        &self,
        nodes: &[OutlineSymbolNode],
        depth: usize,
        query_lower: &str,
        limit: usize,
        out: &mut Vec<OutlineRow>,
    ) {
        if out.len() >= limit || nodes.is_empty() {
            return;
        }
        // Fast path: when unfiltered, sorted by position, and already ordered by position
        // (the common case for extracted symbols), stream only up to `limit` rows without
        // cloning or sorting all N nodes.
        let already_pos_sorted = query_lower.is_empty()
            && self.sort_order == OutlineSortOrder::ByPosition
            && nodes.windows(2).all(|w| {
                (w[0].selection_range.start.line, w[0].selection_range.start.character)
                    <= (w[1].selection_range.start.line, w[1].selection_range.start.character)
            });
        if already_pos_sorted {
            for node in nodes {
                if out.len() >= limit {
                    return;
                }
                let has_children = !node.children.is_empty();
                let is_expanded = has_children && self.expanded_ids.contains(&node.id);
                out.push(OutlineRow {
                    id: node.id.clone(),
                    name: node.name.clone(),
                    detail: node.detail.clone(),
                    kind: node.kind,
                    depth,
                    has_children,
                    is_expanded,
                    is_selected: self.selected_id.as_deref() == Some(node.id.as_str()),
                    range: node.range,
                    selection_range: node.selection_range,
                });
                if is_expanded {
                    self.flatten_nodes(&node.children, depth + 1, query_lower, limit, out);
                }
            }
            return;
        }

        let mut ordered: Vec<&OutlineSymbolNode> = nodes
            .iter()
            .filter(|n| Self::node_or_descendant_matches(n, query_lower))
            .collect();

        match self.sort_order {
            OutlineSortOrder::ByPosition => {
                ordered.sort_by(|a, b| {
                    a.selection_range
                        .start
                        .line
                        .cmp(&b.selection_range.start.line)
                        .then_with(|| {
                            a.selection_range
                                .start
                                .character
                                .cmp(&b.selection_range.start.character)
                        })
                });
            }
            OutlineSortOrder::ByName => {
                ordered.sort_by(|a, b| {
                    a.name
                        .to_ascii_lowercase()
                        .cmp(&b.name.to_ascii_lowercase())
                        .then_with(|| {
                            a.selection_range
                                .start
                                .line
                                .cmp(&b.selection_range.start.line)
                        })
                });
            }
            OutlineSortOrder::ByKind => {
                ordered.sort_by(|a, b| {
                    symbol_kind_rank(a.kind)
                        .cmp(&symbol_kind_rank(b.kind))
                        .then_with(|| {
                            a.name
                                .to_ascii_lowercase()
                                .cmp(&b.name.to_ascii_lowercase())
                        })
                });
            }
        }

        for node in ordered {
            if out.len() >= limit {
                return;
            }
            let has_children = !node.children.is_empty();
            let is_expanded =
                has_children && (!query_lower.is_empty() || self.expanded_ids.contains(&node.id));
            out.push(OutlineRow {
                id: node.id.clone(),
                name: node.name.clone(),
                detail: node.detail.clone(),
                kind: node.kind,
                depth,
                has_children,
                is_expanded,
                is_selected: self.selected_id.as_deref() == Some(node.id.as_str()),
                range: node.range,
                selection_range: node.selection_range,
            });
            if is_expanded {
                self.flatten_nodes(&node.children, depth + 1, query_lower, limit, out);
            }
        }
    }
}
