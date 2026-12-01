//! Pure, always-compiled bridge between RustCode's `AccessibilityTree` and `accesskit`.

use super::{
    AccessibilityTree, AccessibleLive, AccessibleNode, AccessibleRole, AccessibleTextSelection,
};
use crate::render::geometry::Rect;
use crate::render::wgpu_surface::sanitize_scale_factor;
use accesskit::{
    Action, ActionData, ActionRequest, Live, Node, NodeId, Rect as AkRect, Role, TextPosition,
    TextSelection, TreeId, TreeInfo, TreeUpdate,
};
use std::collections::HashMap;
use unicode_segmentation::UnicodeSegmentation;

/// Application-level action decoded from an incoming `accesskit::ActionRequest`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AccessibilityAction {
    Focus { target_id: String },
    Click { target_id: String },
    Expand { target_id: String },
    Collapse { target_id: String },
    ScrollIntoView { target_id: String },
    SetValue { target_id: String, value: String },
    SetTextSelection { target_id: String, anchor: usize, focus: usize },
}

/// Maps `AccessibleRole` to its canonical `accesskit::Role`.
pub fn map_role_to_accesskit(role: AccessibleRole) -> Role {
    match role {
        AccessibleRole::Window => Role::Window,
        AccessibleRole::Toolbar => Role::Toolbar,
        AccessibleRole::Sidebar => Role::Complementary,
        AccessibleRole::Tree => Role::Tree,
        AccessibleRole::TreeItem => Role::TreeItem,
        AccessibleRole::TabList => Role::TabList,
        AccessibleRole::Tab => Role::Tab,
        AccessibleRole::Breadcrumb => Role::Navigation,
        AccessibleRole::BreadcrumbItem => Role::Button,
        AccessibleRole::TextEditor => Role::MultilineTextInput,
        AccessibleRole::ScrollBar => Role::ScrollBar,
        AccessibleRole::Panel => Role::Pane,
        AccessibleRole::StatusBar => Role::Status,
        AccessibleRole::Button => Role::Button,
        AccessibleRole::Dialog => Role::Dialog,
        AccessibleRole::TextInput => Role::TextInput,
        AccessibleRole::List => Role::List,
        AccessibleRole::ListItem => Role::ListItem,
        AccessibleRole::StaticText => Role::Label,
    }
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    if hash == 0 {
        1
    } else {
        hash
    }
}

/// Bi-directional stable `String -> accesskit::NodeId` registry with linear collision probing.
#[derive(Debug, Clone)]
pub struct NodeIdRegistry {
    id_to_node: HashMap<String, NodeId>,
    node_to_id: HashMap<NodeId, String>,
    hasher: fn(&[u8]) -> u64,
}

impl Default for NodeIdRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl NodeIdRegistry {
    pub fn new() -> Self {
        Self {
            id_to_node: HashMap::new(),
            node_to_id: HashMap::new(),
            hasher: fnv1a_64,
        }
    }

    /// Construct a registry with a custom hash function (useful for deterministic collision tests).
    pub fn with_hasher(hasher: fn(&[u8]) -> u64) -> Self {
        Self {
            id_to_node: HashMap::new(),
            node_to_id: HashMap::new(),
            hasher,
        }
    }

    pub fn get_or_insert(&mut self, id: &str) -> NodeId {
        if let Some(&existing) = self.id_to_node.get(id) {
            return existing;
        }
        let mut candidate = (self.hasher)(id.as_bytes());
        if candidate == 0 {
            candidate = 1;
        }
        while let Some(other) = self.node_to_id.get(&NodeId(candidate)) {
            if other == id {
                return NodeId(candidate);
            }
            candidate = candidate.wrapping_add(1);
            if candidate == 0 {
                candidate = 1;
            }
        }
        let node_id = NodeId(candidate);
        self.id_to_node.insert(id.to_string(), node_id);
        self.node_to_id.insert(node_id, id.to_string());
        node_id
    }

    pub fn lookup_node_id(&self, id: &str) -> Option<NodeId> {
        self.id_to_node.get(id).copied()
    }

    pub fn lookup_string_id(&self, node_id: NodeId) -> Option<&str> {
        self.node_to_id.get(&node_id).map(String::as_str)
    }
}

#[derive(Debug, Clone)]
struct TextRunMeta {
    editor_id: String,
    start_byte_in_editor: usize,
    char_byte_offsets: Vec<usize>,
}

/// Stateful converter producing full and incremental `accesskit::TreeUpdate`s
/// from RustCode `AccessibilityTree` snapshots.
#[derive(Debug, Clone)]
pub struct AccessKitBridge {
    ids: NodeIdRegistry,
    scale_factor: f32,
    prev_nodes: HashMap<NodeId, Node>,
    prev_parents: HashMap<NodeId, Option<NodeId>>,
    prev_root: Option<NodeId>,
    prev_focus: Option<NodeId>,
    text_run_meta: HashMap<NodeId, TextRunMeta>,
}

impl Default for AccessKitBridge {
    fn default() -> Self {
        Self::new()
    }
}

impl AccessKitBridge {
    pub fn new() -> Self {
        Self {
            ids: NodeIdRegistry::new(),
            scale_factor: 1.0,
            prev_nodes: HashMap::new(),
            prev_parents: HashMap::new(),
            prev_root: None,
            prev_focus: None,
            text_run_meta: HashMap::new(),
        }
    }

    pub fn with_scale_factor(mut self, scale_factor: f32) -> Self {
        self.scale_factor = sanitize_scale_factor(scale_factor);
        self
    }

    pub fn set_scale_factor(&mut self, scale_factor: f32) {
        self.scale_factor = sanitize_scale_factor(scale_factor);
    }

    pub fn with_id_registry(mut self, ids: NodeIdRegistry) -> Self {
        self.ids = ids;
        self
    }

    pub fn id_registry(&self) -> &NodeIdRegistry {
        &self.ids
    }

    pub fn node_id_for(&self, id: &str) -> Option<NodeId> {
        self.ids.lookup_node_id(id)
    }

    /// Clear previous tree state (e.g., on `AccessibilityDeactivated`) while preserving
    /// stable string-to-`NodeId` assignments.
    pub fn reset_diff_state(&mut self) {
        self.prev_nodes.clear();
        self.prev_parents.clear();
        self.prev_root = None;
        self.prev_focus = None;
    }

    /// Convert an entire `AccessibilityTree` into a full `accesskit::TreeUpdate`
    /// (required for `InitialTreeRequested`), updating internal diff state.
    pub fn build_full_update(&mut self, tree: &AccessibilityTree) -> TreeUpdate {
        self.reset_diff_state();
        self.build_update(tree)
            .expect("full update always produces a TreeUpdate after reset")
    }

    /// Diff `tree` against the previously emitted tree and return `Some(TreeUpdate)`
    /// containing only changed/added nodes (or a focus-only update if only focus moved),
    /// or `None` if nothing changed.
    pub fn build_update(&mut self, tree: &AccessibilityTree) -> Option<TreeUpdate> {
        let mut next_nodes_ordered: Vec<(NodeId, Node)> = Vec::new();
        let mut next_parents: HashMap<NodeId, Option<NodeId>> = HashMap::new();
        let mut next_run_meta: HashMap<NodeId, TextRunMeta> = HashMap::new();

        let root_id = self.convert_subtree(
            &tree.root,
            None,
            &mut next_nodes_ordered,
            &mut next_parents,
            &mut next_run_meta,
        );
        self.text_run_meta = next_run_meta;

        let focus_id = tree
            .focused_node()
            .and_then(|n| self.ids.lookup_node_id(&n.id))
            .unwrap_or(root_id);

        let is_initial = self.prev_root != Some(root_id) || self.prev_nodes.is_empty();
        let focus_changed = self.prev_focus != Some(focus_id);

        let mut next_map: HashMap<NodeId, Node> = HashMap::with_capacity(next_nodes_ordered.len());
        let mut delta_nodes: Vec<(NodeId, Node)> = Vec::new();

        for (id, node) in next_nodes_ordered {
            let parent_changed = self.prev_parents.get(&id) != next_parents.get(&id);
            let node_changed = self.prev_nodes.get(&id) != Some(&node);
            if is_initial || parent_changed || node_changed {
                delta_nodes.push((id, node.clone()));
            }
            next_map.insert(id, node);
        }

        if !is_initial && delta_nodes.is_empty() && !focus_changed {
            return None;
        }

        self.prev_nodes = next_map;
        self.prev_parents = next_parents;
        self.prev_root = Some(root_id);
        self.prev_focus = Some(focus_id);

        Some(TreeUpdate {
            nodes: delta_nodes,
            tree: is_initial.then(|| TreeInfo::new(root_id)),
            tree_id: TreeId::ROOT,
            focus: focus_id,
        })
    }

    /// Map an incoming `accesskit::ActionRequest` back to an application-level
    /// `AccessibilityAction`.
    pub fn map_action_request(&self, req: &ActionRequest) -> Option<AccessibilityAction> {
        if let Some(meta) = self.text_run_meta.get(&req.target_node) {
            if let Action::SetTextSelection = req.action {
                if let Some(ActionData::SetTextSelection(sel)) = &req.data {
                    let anchor = self.resolve_text_pos_byte(sel.anchor)?;
                    let focus = self.resolve_text_pos_byte(sel.focus)?;
                    return Some(AccessibilityAction::SetTextSelection {
                        target_id: meta.editor_id.clone(),
                        anchor,
                        focus,
                    });
                }
            }
            return self.map_basic_action(req.action, &meta.editor_id, req.data.as_ref());
        }

        let target_id = self.ids.lookup_string_id(req.target_node)?.to_string();
        if req.action == Action::SetTextSelection {
            if let Some(ActionData::SetTextSelection(sel)) = &req.data {
                let anchor = self
                    .resolve_text_pos_byte(sel.anchor)
                    .unwrap_or(sel.anchor.character_index);
                let focus = self
                    .resolve_text_pos_byte(sel.focus)
                    .unwrap_or(sel.focus.character_index);
                return Some(AccessibilityAction::SetTextSelection {
                    target_id,
                    anchor,
                    focus,
                });
            }
        }
        self.map_basic_action(req.action, &target_id, req.data.as_ref())
    }

    fn resolve_text_pos_byte(&self, pos: TextPosition) -> Option<usize> {
        let meta = self.text_run_meta.get(&pos.node)?;
        let rel_byte = meta
            .char_byte_offsets
            .get(pos.character_index)
            .copied()
            .unwrap_or_else(|| meta.char_byte_offsets.last().copied().unwrap_or(0));
        Some(meta.start_byte_in_editor + rel_byte)
    }

    fn map_basic_action(
        &self,
        action: Action,
        target_id: &str,
        data: Option<&ActionData>,
    ) -> Option<AccessibilityAction> {
        match action {
            Action::Focus => Some(AccessibilityAction::Focus {
                target_id: target_id.to_string(),
            }),
            Action::Click => Some(AccessibilityAction::Click {
                target_id: target_id.to_string(),
            }),
            Action::Expand => Some(AccessibilityAction::Expand {
                target_id: target_id.to_string(),
            }),
            Action::Collapse => Some(AccessibilityAction::Collapse {
                target_id: target_id.to_string(),
            }),
            Action::ScrollIntoView => Some(AccessibilityAction::ScrollIntoView {
                target_id: target_id.to_string(),
            }),
            Action::SetValue => match data {
                Some(ActionData::Value(val)) => Some(AccessibilityAction::SetValue {
                    target_id: target_id.to_string(),
                    value: val.to_string(),
                }),
                Some(ActionData::NumericValue(num)) => Some(AccessibilityAction::SetValue {
                    target_id: target_id.to_string(),
                    value: num.to_string(),
                }),
                _ => None,
            },
            _ => None,
        }
    }

    fn convert_subtree(
        &mut self,
        node: &AccessibleNode,
        parent: Option<NodeId>,
        out_nodes: &mut Vec<(NodeId, Node)>,
        out_parents: &mut HashMap<NodeId, Option<NodeId>>,
        out_run_meta: &mut HashMap<NodeId, TextRunMeta>,
    ) -> NodeId {
        let node_id = self.ids.get_or_insert(&node.id);
        out_parents.insert(node_id, parent);

        let role = map_role_to_accesskit(node.role);
        let mut ak = Node::new(role);

        if !node.name.is_empty() {
            ak.set_label(node.name.clone());
        }
        if let Some(val) = &node.value {
            ak.set_value(val.clone());
        } else if node.role == AccessibleRole::StaticText && !node.name.is_empty() {
            ak.set_value(node.name.clone());
        }
        if let Some(desc) = &node.description {
            if !desc.is_empty() {
                ak.set_description(desc.clone());
            }
        }
        if let Some(ak_rect) = to_accesskit_rect(node.bounds, self.scale_factor) {
            ak.set_bounds(ak_rect);
        }

        if node.state.selected
            || matches!(
                node.role,
                AccessibleRole::Tab | AccessibleRole::TreeItem | AccessibleRole::ListItem
            )
        {
            ak.set_selected(node.state.selected);
        }
        if let Some(expanded) = node.state.expanded {
            ak.set_expanded(expanded);
        }
        if node.state.disabled {
            ak.set_disabled();
        }
        if node.state.read_only {
            ak.set_read_only();
        }
        if let Some(live) = node.live {
            ak.set_live(match live {
                AccessibleLive::Off => Live::Off,
                AccessibleLive::Polite => Live::Polite,
                AccessibleLive::Assertive => Live::Assertive,
            });
        }
        if node.role == AccessibleRole::Dialog {
            ak.set_modal();
        }

        apply_supported_actions(node, &mut ak);

        let mut child_ids = Vec::with_capacity(node.children.len());

        // For TextEditor nodes exposing a text window, emit Role::TextRun children and
        // bind AccessKit TextSelection so screen readers can inspect lines & caret offsets.
        if node.role == AccessibleRole::TextEditor {
            if let Some(text) = &node.value {
                let (run_nodes, selection) = self.build_editor_text_runs(
                    &node.id,
                    text,
                    node.text_selection,
                    node.bounds,
                );
                for (run_id, run_node, meta) in run_nodes {
                    child_ids.push(run_id);
                    out_parents.insert(run_id, Some(node_id));
                    out_run_meta.insert(run_id, meta);
                    out_nodes.push((run_id, run_node));
                }
                if let Some(sel) = selection {
                    ak.set_text_selection(sel);
                }
            }
        }

        for child in &node.children {
            let cid = self.convert_subtree(
                child,
                Some(node_id),
                out_nodes,
                out_parents,
                out_run_meta,
            );
            child_ids.push(cid);
        }

        if !child_ids.is_empty() {
            ak.set_children(child_ids);
        }

        out_nodes.push((node_id, ak));
        node_id
    }

    fn build_editor_text_runs(
        &mut self,
        editor_id: &str,
        text: &str,
        selection: Option<AccessibleTextSelection>,
        editor_bounds: Rect,
    ) -> (Vec<(NodeId, Node, TextRunMeta)>, Option<TextSelection>) {
        let mut slices: Vec<(usize, &str)> = Vec::new();
        if text.is_empty() {
            slices.push((0, ""));
        } else {
            let mut offset = 0usize;
            for part in text.split_inclusive('\n') {
                slices.push((offset, part));
                offset += part.len();
            }
            if text.ends_with('\n') {
                slices.push((text.len(), ""));
            }
        }

        let mut runs = Vec::with_capacity(slices.len());
        let mut run_ranges: Vec<(NodeId, usize, usize, Vec<usize>, bool)> =
            Vec::with_capacity(slices.len());

        for (idx, (start_byte, part)) in slices.iter().enumerate() {
            let run_str_id = format!("{editor_id}#textrun.{idx}");
            let run_id = self.ids.get_or_insert(&run_str_id);

            let (char_lengths, char_byte_offsets, has_newline) = compute_run_char_lengths(part);
            let mut run_node = Node::new(Role::TextRun);
            run_node.set_value(part.to_string());
            run_node.set_character_lengths(char_lengths);
            if let Some(r) = to_accesskit_rect(editor_bounds, self.scale_factor) {
                run_node.set_bounds(r);
            }

            let meta = TextRunMeta {
                editor_id: editor_id.to_string(),
                start_byte_in_editor: *start_byte,
                char_byte_offsets: char_byte_offsets.clone(),
            };
            runs.push((run_id, run_node, meta));
            run_ranges.push((
                run_id,
                *start_byte,
                *start_byte + part.len(),
                char_byte_offsets,
                has_newline,
            ));
        }

        let ak_sel = selection.map(|sel| {
            let anchor = byte_to_text_position(&run_ranges, sel.anchor);
            let focus = byte_to_text_position(&run_ranges, sel.focus);
            TextSelection { anchor, focus }
        });

        (runs, ak_sel)
    }
}

fn to_accesskit_rect(bounds: Rect, scale_factor: f32) -> Option<AkRect> {
    if !bounds.is_finite() {
        return None;
    }
    let scale = sanitize_scale_factor(scale_factor) as f64;
    let x0 = (bounds.min_x() as f64) * scale;
    let y0 = (bounds.min_y() as f64) * scale;
    let x1 = (bounds.max_x() as f64) * scale;
    let y1 = (bounds.max_y() as f64) * scale;
    if x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite() {
        Some(AkRect::new(x0, y0, x1.max(x0), y1.max(y0)))
    } else {
        None
    }
}

fn apply_supported_actions(node: &AccessibleNode, ak: &mut Node) {
    let mut add = |action: Action| {
        if !ak.supports_action(action) {
            ak.add_action(action);
        }
    };

    for act in &node.actions {
        match act.trim().to_ascii_lowercase().as_str() {
            "focus" => add(Action::Focus),
            "click" | "activate" | "press" => add(Action::Click),
            "expand" => add(Action::Expand),
            "collapse" => add(Action::Collapse),
            "toggle" => {
                add(Action::Click);
                if node.state.expanded.is_some() {
                    add(Action::Expand);
                    add(Action::Collapse);
                }
            }
            "scroll" | "scrollintoview" | "scroll_into_view" => add(Action::ScrollIntoView),
            "edit" | "input" | "setvalue" | "set_value" => {
                add(Action::Focus);
                if !node.state.read_only {
                    add(Action::SetValue);
                }
            }
            "select" => {
                add(Action::Focus);
                add(Action::Click);
            }
            _ => {}
        }
    }

    if node.state.expanded.is_some() {
        add(Action::Expand);
        add(Action::Collapse);
    }

    match node.role {
        AccessibleRole::TextEditor => {
            add(Action::Focus);
            add(Action::SetTextSelection);
            add(Action::ScrollIntoView);
            if !node.state.read_only {
                add(Action::SetValue);
            }
        }
        AccessibleRole::TextInput => {
            add(Action::Focus);
            if !node.state.read_only {
                add(Action::SetValue);
            }
        }
        AccessibleRole::Button
        | AccessibleRole::Tab
        | AccessibleRole::TreeItem
        | AccessibleRole::ListItem
        | AccessibleRole::BreadcrumbItem => {
            add(Action::Focus);
        }
        AccessibleRole::ScrollBar => {
            add(Action::ScrollIntoView);
        }
        _ => {}
    }

    if node.state.disabled {
        ak.clear_actions();
    }
}

/// Computes AccessKit `character_lengths` and starting byte offsets for a single line run.
/// Line endings (`\r\n` or `\n`) are emitted as a single trailing entry per AccessKit's spec.
fn compute_run_char_lengths(part: &str) -> (Vec<u8>, Vec<usize>, bool) {
    let (body, eol_len) = if let Some(stripped) = part.strip_suffix("\r\n") {
        (stripped, 2usize)
    } else if let Some(stripped) = part.strip_suffix('\n') {
        (stripped, 1usize)
    } else {
        (part, 0usize)
    };

    let mut lengths = Vec::new();
    let mut byte_offsets = Vec::new();

    for (b_idx, g) in body.grapheme_indices(true) {
        if g.len() <= 255 {
            byte_offsets.push(b_idx);
            lengths.push(g.len() as u8);
        } else {
            for (c_off, ch) in g.char_indices() {
                byte_offsets.push(b_idx + c_off);
                lengths.push(ch.len_utf8() as u8);
            }
        }
    }

    if eol_len > 0 {
        byte_offsets.push(body.len());
        lengths.push(eol_len as u8);
    }
    byte_offsets.push(part.len());

    (lengths, byte_offsets, eol_len > 0)
}

fn byte_to_text_position(
    runs: &[(NodeId, usize, usize, Vec<usize>, bool)],
    target_byte: usize,
) -> TextPosition {
    if runs.is_empty() {
        return TextPosition {
            node: NodeId(1),
            character_index: 0,
        };
    }

    for (idx, (run_id, start_b, end_b, offsets, has_newline)) in runs.iter().enumerate() {
        let is_last = idx + 1 == runs.len();
        let in_run = if *has_newline {
            target_byte >= *start_b && target_byte < *end_b
        } else {
            target_byte >= *start_b && (target_byte <= *end_b || is_last)
        };
        if in_run || is_last {
            let rel = target_byte.saturating_sub(*start_b).min(end_b - start_b);
            let max_char_idx = if *has_newline {
                offsets.len().saturating_sub(2)
            } else {
                offsets.len().saturating_sub(1)
            };
            let mut char_idx = 0usize;
            for (i, &off) in offsets.iter().enumerate() {
                if off <= rel {
                    char_idx = i;
                } else {
                    break;
                }
            }
            return TextPosition {
                node: *run_id,
                character_index: char_idx.min(max_char_idx),
            };
        }
    }

    let (last_id, _, _, offsets, _) = runs.last().expect("non-empty");
    TextPosition {
        node: *last_id,
        character_index: offsets.len().saturating_sub(1),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::accessibility::{AccessibleState};
    use std::collections::HashSet;

    fn sample_tree(focused_id: &str, value: &str) -> AccessibilityTree {
        let editor = AccessibleNode::new(
            "editor.main",
            AccessibleRole::TextEditor,
            "main.rs",
            Rect::from_xywh(100.0, 40.0, 600.0, 400.0),
        )
        .with_focused(focused_id == "editor.main")
        .with_value(value)
        .with_text_selection(3, 7)
        .with_description("Ln 1, Col 4")
        .with_actions(["focus", "edit", "scroll"]);

        let tree_item = AccessibleNode::new(
            "explorer.item.src",
            AccessibleRole::TreeItem,
            "src",
            Rect::from_xywh(0.0, 40.0, 200.0, 22.0),
        )
        .with_focused(focused_id == "explorer.item.src")
        .with_expanded(true)
        .with_selected(true)
        .with_actions(["click", "expand", "collapse"]);

        let sidebar = AccessibleNode::new(
            "workbench.sidebar",
            AccessibleRole::Sidebar,
            "Explorer",
            Rect::from_xywh(0.0, 0.0, 200.0, 500.0),
        )
        .with_child(
            AccessibleNode::new(
                "workbench.explorer.tree",
                AccessibleRole::Tree,
                "Files",
                Rect::from_xywh(0.0, 40.0, 200.0, 460.0),
            )
            .with_child(tree_item),
        );

        let live_region = AccessibleNode::new(
            "workbench.live",
            AccessibleRole::StaticText,
            "Line 1",
            Rect::from_xywh(0.0, 500.0, 200.0, 20.0),
        )
        .with_live(AccessibleLive::Polite);

        let root = AccessibleNode::new(
            "workbench.window",
            AccessibleRole::Window,
            "RustCode Workbench",
            Rect::from_xywh(0.0, 0.0, 800.0, 600.0),
        )
        .with_child(sidebar)
        .with_child(editor)
        .with_child(live_region);

        AccessibilityTree::new(root)
    }

    #[test]
    fn test_role_mapping_for_every_accessible_role() {
        let all_roles = [
            AccessibleRole::Window,
            AccessibleRole::Toolbar,
            AccessibleRole::Sidebar,
            AccessibleRole::Tree,
            AccessibleRole::TreeItem,
            AccessibleRole::TabList,
            AccessibleRole::Tab,
            AccessibleRole::Breadcrumb,
            AccessibleRole::BreadcrumbItem,
            AccessibleRole::TextEditor,
            AccessibleRole::ScrollBar,
            AccessibleRole::Panel,
            AccessibleRole::StatusBar,
            AccessibleRole::Button,
            AccessibleRole::Dialog,
            AccessibleRole::TextInput,
            AccessibleRole::List,
            AccessibleRole::ListItem,
            AccessibleRole::StaticText,
        ];
        for role in all_roles {
            let mapped = map_role_to_accesskit(role);
            assert_ne!(mapped, Role::Unknown, "role {role:?} should map cleanly");
        }
        assert_eq!(
            map_role_to_accesskit(AccessibleRole::TextEditor),
            Role::MultilineTextInput
        );
        assert_eq!(map_role_to_accesskit(AccessibleRole::Dialog), Role::Dialog);
    }

    #[test]
    fn test_tree_conversion_stable_ids_integrity_and_focus() {
        let mut bridge = AccessKitBridge::new();
        let tree1 = sample_tree("editor.main", "fn main() {}\nlet x = 1;");
        let update1 = bridge.build_full_update(&tree1);

        let root_id = bridge.node_id_for("workbench.window").unwrap();
        let editor_id = bridge.node_id_for("editor.main").unwrap();
        assert_eq!(update1.tree.as_ref().unwrap().root, root_id);
        assert_eq!(update1.focus, editor_id);

        // Verify parent -> child integrity across the entire TreeUpdate
        let node_map: HashMap<NodeId, &Node> =
            update1.nodes.iter().map(|(id, n)| (*id, n)).collect();
        let mut referenced = HashSet::new();
        for (id, node) in &update1.nodes {
            for &child_id in node.children() {
                assert!(
                    node_map.contains_key(&child_id),
                    "missing child {child_id:?} of {id:?}"
                );
                referenced.insert(child_id);
            }
        }
        for id in node_map.keys() {
            if *id != root_id {
                assert!(referenced.contains(id), "orphan node {id:?}");
            }
        }

        // Editor node exposes MultilineTextInput, value, selection, bounds, and TextRun children
        let editor_ak = node_map[&editor_id];
        assert_eq!(editor_ak.role(), Role::MultilineTextInput);
        assert_eq!(editor_ak.value(), Some("fn main() {}\nlet x = 1;"));
        assert_eq!(editor_ak.description(), Some("Ln 1, Col 4"));
        assert!(editor_ak.supports_action(Action::Focus));
        assert!(editor_ak.supports_action(Action::SetValue));
        assert!(editor_ak.supports_action(Action::ScrollIntoView));
        let sel = editor_ak.text_selection().expect("text selection present");
        assert_eq!(node_map[&sel.anchor.node].role(), Role::TextRun);
        assert_eq!(sel.anchor.character_index, 3);
        assert_eq!(sel.focus.character_index, 7);

        // Live region attribute
        let live_id = bridge.node_id_for("workbench.live").unwrap();
        assert_eq!(node_map[&live_id].live(), Some(Live::Polite));

        // Rebuild preserves identical NodeIds
        let mut bridge2 = AccessKitBridge::new();
        let update2 = bridge2.build_full_update(&tree1);
        assert_eq!(update2.focus, editor_id);
        assert_eq!(bridge2.node_id_for("workbench.window"), Some(root_id));
        assert_eq!(bridge2.node_id_for("explorer.item.src"), bridge.node_id_for("explorer.item.src"));
    }

    #[test]
    fn test_node_id_collision_map_keeps_distinct_ids() {
        fn constant_hash(_: &[u8]) -> u64 {
            42
        }
        let mut reg = NodeIdRegistry::with_hasher(constant_hash);
        let id_a = reg.get_or_insert("alpha");
        let id_b = reg.get_or_insert("beta");
        let id_c = reg.get_or_insert("gamma");
        assert_ne!(id_a, id_b);
        assert_ne!(id_b, id_c);
        assert_ne!(id_a, id_c);
        assert_eq!(reg.get_or_insert("alpha"), id_a);
        assert_eq!(reg.get_or_insert("beta"), id_b);
        assert_eq!(reg.lookup_string_id(id_a), Some("alpha"));
        assert_eq!(reg.lookup_string_id(id_b), Some("beta"));
    }

    #[test]
    fn test_incremental_diff_emits_only_changed_nodes() {
        let mut bridge = AccessKitBridge::new();
        let tree1 = sample_tree("editor.main", "hello");
        let _full = bridge.build_full_update(&tree1);

        // Unchanged tree produces None
        assert!(bridge.build_update(&tree1).is_none());

        // Changing only focus emits a focus-only update (0 nodes)
        let tree_focus = sample_tree("explorer.item.src", "hello");
        let upd_focus = bridge.build_update(&tree_focus).expect("focus update");
        assert!(upd_focus.nodes.is_empty());
        assert!(upd_focus.tree.is_none());
        assert_eq!(
            upd_focus.focus,
            bridge.node_id_for("explorer.item.src").unwrap()
        );

        // Changing editor value only updates the editor and its TextRun (not sidebar/root)
        let tree_edit = sample_tree("explorer.item.src", "hello world");
        let upd_edit = bridge.build_update(&tree_edit).expect("edit update");
        assert!(upd_edit.tree.is_none());
        let updated_ids: HashSet<NodeId> = upd_edit.nodes.iter().map(|(id, _)| *id).collect();
        let editor_id = bridge.node_id_for("editor.main").unwrap();
        let root_id = bridge.node_id_for("workbench.window").unwrap();
        let sidebar_id = bridge.node_id_for("workbench.sidebar").unwrap();
        assert!(updated_ids.contains(&editor_id));
        assert!(!updated_ids.contains(&root_id));
        assert!(!updated_ids.contains(&sidebar_id));
    }

    #[test]
    fn test_action_request_mapping() {
        let mut bridge = AccessKitBridge::new();
        let tree = sample_tree("editor.main", "let a = 1;");
        let _ = bridge.build_full_update(&tree);

        let item_id = bridge.node_id_for("explorer.item.src").unwrap();
        let editor_id = bridge.node_id_for("editor.main").unwrap();

        let cases = [
            (
                ActionRequest {
                    action: Action::Focus,
                    target_tree: TreeId::ROOT,
                    target_node: editor_id,
                    data: None,
                },
                AccessibilityAction::Focus {
                    target_id: "editor.main".to_string(),
                },
            ),
            (
                ActionRequest {
                    action: Action::Click,
                    target_tree: TreeId::ROOT,
                    target_node: item_id,
                    data: None,
                },
                AccessibilityAction::Click {
                    target_id: "explorer.item.src".to_string(),
                },
            ),
            (
                ActionRequest {
                    action: Action::Expand,
                    target_tree: TreeId::ROOT,
                    target_node: item_id,
                    data: None,
                },
                AccessibilityAction::Expand {
                    target_id: "explorer.item.src".to_string(),
                },
            ),
            (
                ActionRequest {
                    action: Action::Collapse,
                    target_tree: TreeId::ROOT,
                    target_node: item_id,
                    data: None,
                },
                AccessibilityAction::Collapse {
                    target_id: "explorer.item.src".to_string(),
                },
            ),
            (
                ActionRequest {
                    action: Action::ScrollIntoView,
                    target_tree: TreeId::ROOT,
                    target_node: editor_id,
                    data: None,
                },
                AccessibilityAction::ScrollIntoView {
                    target_id: "editor.main".to_string(),
                },
            ),
            (
                ActionRequest {
                    action: Action::SetValue,
                    target_tree: TreeId::ROOT,
                    target_node: editor_id,
                    data: Some(ActionData::Value("new text".into())),
                },
                AccessibilityAction::SetValue {
                    target_id: "editor.main".to_string(),
                    value: "new text".to_string(),
                },
            ),
        ];

        for (req, expected) in cases {
            assert_eq!(bridge.map_action_request(&req), Some(expected));
        }

        // Disabled/read-only flags propagate accurately
        let ro_node = AccessibleNode::new(
            "ro",
            AccessibleRole::TextInput,
            "Readonly",
            Rect::from_xywh(0.0, 0.0, 50.0, 20.0),
        )
        .with_state(AccessibleState::new().with_read_only(true).with_disabled(true));
        let mut ro_bridge = AccessKitBridge::new();
        let ro_upd = ro_bridge.build_full_update(&AccessibilityTree::new(ro_node));
        let ro_ak = &ro_upd.nodes[0].1;
        assert!(ro_ak.is_read_only());
        assert!(ro_ak.is_disabled());
        assert!(!ro_ak.supports_action(Action::SetValue));
    }
}
