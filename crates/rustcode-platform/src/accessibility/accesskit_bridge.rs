//! Pure, always-compiled bridge between RustCode's `AccessibilityTree` and `accesskit`.
//!
//! Maps the complete WAI-ARIA role set, states (`checked`/`toggled`, `expanded`, `selected`,
//! `disabled`, `read_only`, `required`, `busy`, `invalid`, `multiselectable`, `hidden`, `modal`,
//! `live_atomic`), positional/numeric/grid properties (`level`, `pos_in_set`, `set_size`,
//! `numeric_value`, `row_count`, `column_count`, `row_index`, `column_index`, `orientation`,
//! `has_popup`, `aria_current`, `placeholder`, `keyboard_shortcut`, `tooltip`), per-line AND
//! per-character `Role::TextRun` bounds (`character_lengths`, `character_positions`,
//! `character_widths`, `word_starts`) for both `TextEditor` and `TextInput` roles, plus core
//! [`AccessibilityAction`] and full [`ExtendedAccessibilityAction`] decoding.

use super::{
    AccessibilityTree, AccessibleCheckedState, AccessibleCurrent, AccessibleHasPopup,
    AccessibleInvalidState, AccessibleLive, AccessibleNode, AccessibleOrientation, AccessibleRole,
    AccessibleTextMetrics, AccessibleTextSelection,
};
use crate::render::geometry::Rect;
use crate::render::wgpu_surface::sanitize_scale_factor;
use accesskit::{
    Action, ActionData, ActionRequest, AriaCurrent, HasPopup, Invalid, Live, Node, NodeId,
    Orientation, Rect as AkRect, Role, TextPosition, TextSelection, Toggled, TreeId, TreeInfo,
    TreeUpdate,
};
use std::collections::HashMap;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// Core application-level action decoded from an incoming `accesskit::ActionRequest`
/// (kept backwards-compatible with existing exhaustive match arms in `rustcode-workbench`).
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

/// Complete WAI-ARIA / AccessKit action enum covering both [`AccessibilityAction`] and
/// additional actions (`Blur`, `Increment`, `Decrement`, `ShowTooltip`, `HideTooltip`,
/// `ReplaceSelectedText`, directional scroll, `ScrollToPoint`, `SetScrollOffset`,
/// `ShowContextMenu`, `CustomAction`).
#[derive(Debug, Clone, PartialEq)]
pub enum ExtendedAccessibilityAction {
    Core(AccessibilityAction),
    Blur { target_id: String },
    Increment { target_id: String },
    Decrement { target_id: String },
    ShowTooltip { target_id: String },
    HideTooltip { target_id: String },
    ReplaceSelectedText { target_id: String, text: String },
    ScrollUp { target_id: String },
    ScrollDown { target_id: String },
    ScrollLeft { target_id: String },
    ScrollRight { target_id: String },
    ScrollToPoint { target_id: String, x: f64, y: f64 },
    SetScrollOffset { target_id: String, x: f64, y: f64 },
    ShowContextMenu { target_id: String },
    CustomAction { target_id: String, action_id: i32 },
}

/// Maps every [`AccessibleRole`] to its canonical `accesskit::Role`.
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
        AccessibleRole::Alert => Role::Alert,
        AccessibleRole::AlertDialog => Role::AlertDialog,
        AccessibleRole::Application => Role::Application,
        AccessibleRole::CheckBox => Role::CheckBox,
        AccessibleRole::Code => Role::Code,
        AccessibleRole::ColumnHeader => Role::ColumnHeader,
        AccessibleRole::ComboBox => Role::ComboBox,
        AccessibleRole::Comment => Role::Comment,
        AccessibleRole::Document => Role::Document,
        AccessibleRole::EditableComboBox => Role::EditableComboBox,
        AccessibleRole::Grid => Role::Grid,
        AccessibleRole::GridCell => Role::GridCell,
        AccessibleRole::Group => Role::Group,
        AccessibleRole::Heading => Role::Heading,
        AccessibleRole::Image => Role::Image,
        AccessibleRole::Link => Role::Link,
        AccessibleRole::ListBox => Role::ListBox,
        AccessibleRole::ListBoxOption => Role::ListBoxOption,
        AccessibleRole::Log => Role::Log,
        AccessibleRole::Main => Role::Main,
        AccessibleRole::Menu => Role::Menu,
        AccessibleRole::MenuBar => Role::MenuBar,
        AccessibleRole::MenuItem => Role::MenuItem,
        AccessibleRole::MenuItemCheckBox => Role::MenuItemCheckBox,
        AccessibleRole::MenuItemRadio => Role::MenuItemRadio,
        AccessibleRole::Navigation => Role::Navigation,
        AccessibleRole::Note => Role::Note,
        AccessibleRole::PasswordInput => Role::PasswordInput,
        AccessibleRole::ProgressBar => Role::ProgressIndicator,
        AccessibleRole::RadioButton => Role::RadioButton,
        AccessibleRole::RadioGroup => Role::RadioGroup,
        AccessibleRole::Region => Role::Region,
        AccessibleRole::Row => Role::Row,
        AccessibleRole::RowHeader => Role::RowHeader,
        AccessibleRole::Search => Role::Search,
        AccessibleRole::SearchInput => Role::SearchInput,
        AccessibleRole::Slider => Role::Slider,
        AccessibleRole::SpinButton => Role::SpinButton,
        AccessibleRole::Splitter => Role::Splitter,
        AccessibleRole::Suggestion => Role::Suggestion,
        AccessibleRole::Switch => Role::Switch,
        AccessibleRole::Table => Role::Table,
        AccessibleRole::TabPanel => Role::TabPanel,
        AccessibleRole::Terminal => Role::Terminal,
        AccessibleRole::Tooltip => Role::Tooltip,
        AccessibleRole::TreeGrid => Role::TreeGrid,
        AccessibleRole::WebView => Role::WebView,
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
    /// Node ids already emitted while converting the current tree, used to keep a duplicate
    /// string id from becoming a duplicate child (which makes AccessKit panic).
    emitted: std::collections::HashSet<NodeId>,
    /// String ids already reported as duplicates, so each is logged once.
    warned_duplicates: std::collections::HashSet<String>,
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
            emitted: std::collections::HashSet::new(),
            warned_duplicates: std::collections::HashSet::new(),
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
        self.emitted.clear();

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

    /// Map an incoming `accesskit::ActionRequest` back to a core [`AccessibilityAction`].
    pub fn map_action_request(&self, req: &ActionRequest) -> Option<AccessibilityAction> {
        match self.map_extended_action_request(req)? {
            ExtendedAccessibilityAction::Core(core) => Some(core),
            _ => None,
        }
    }

    /// Map any incoming `accesskit::ActionRequest` to [`ExtendedAccessibilityAction`].
    pub fn map_extended_action_request(
        &self,
        req: &ActionRequest,
    ) -> Option<ExtendedAccessibilityAction> {
        if let Some(meta) = self.text_run_meta.get(&req.target_node) {
            if let Action::SetTextSelection = req.action {
                if let Some(ActionData::SetTextSelection(sel)) = &req.data {
                    let anchor = self.resolve_text_pos_byte(sel.anchor)?;
                    let focus = self.resolve_text_pos_byte(sel.focus)?;
                    return Some(ExtendedAccessibilityAction::Core(
                        AccessibilityAction::SetTextSelection {
                            target_id: meta.editor_id.clone(),
                            anchor,
                            focus,
                        },
                    ));
                }
            }
            return self.map_all_actions(req.action, &meta.editor_id, req.data.as_ref());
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
                return Some(ExtendedAccessibilityAction::Core(
                    AccessibilityAction::SetTextSelection {
                        target_id,
                        anchor,
                        focus,
                    },
                ));
            }
        }
        self.map_all_actions(req.action, &target_id, req.data.as_ref())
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

    fn map_all_actions(
        &self,
        action: Action,
        target_id: &str,
        data: Option<&ActionData>,
    ) -> Option<ExtendedAccessibilityAction> {
        let id = target_id.to_string();
        match action {
            Action::Focus => Some(ExtendedAccessibilityAction::Core(
                AccessibilityAction::Focus { target_id: id },
            )),
            Action::Blur => Some(ExtendedAccessibilityAction::Blur { target_id: id }),
            Action::Click => Some(ExtendedAccessibilityAction::Core(
                AccessibilityAction::Click { target_id: id },
            )),
            Action::Expand => Some(ExtendedAccessibilityAction::Core(
                AccessibilityAction::Expand { target_id: id },
            )),
            Action::Collapse => Some(ExtendedAccessibilityAction::Core(
                AccessibilityAction::Collapse { target_id: id },
            )),
            Action::Increment => Some(ExtendedAccessibilityAction::Increment { target_id: id }),
            Action::Decrement => Some(ExtendedAccessibilityAction::Decrement { target_id: id }),
            Action::ShowTooltip => Some(ExtendedAccessibilityAction::ShowTooltip { target_id: id }),
            Action::HideTooltip => Some(ExtendedAccessibilityAction::HideTooltip { target_id: id }),
            Action::ShowContextMenu => {
                Some(ExtendedAccessibilityAction::ShowContextMenu { target_id: id })
            }
            Action::ScrollUp => Some(ExtendedAccessibilityAction::ScrollUp { target_id: id }),
            Action::ScrollDown => Some(ExtendedAccessibilityAction::ScrollDown { target_id: id }),
            Action::ScrollLeft => Some(ExtendedAccessibilityAction::ScrollLeft { target_id: id }),
            Action::ScrollRight => Some(ExtendedAccessibilityAction::ScrollRight { target_id: id }),
            Action::ScrollIntoView => Some(ExtendedAccessibilityAction::Core(
                AccessibilityAction::ScrollIntoView { target_id: id },
            )),
            Action::ScrollToPoint => match data {
                Some(ActionData::ScrollToPoint(pt)) => {
                    Some(ExtendedAccessibilityAction::ScrollToPoint {
                        target_id: id,
                        x: pt.x,
                        y: pt.y,
                    })
                }
                _ => None,
            },
            Action::SetScrollOffset => match data {
                Some(ActionData::SetScrollOffset(pt)) => {
                    Some(ExtendedAccessibilityAction::SetScrollOffset {
                        target_id: id,
                        x: pt.x,
                        y: pt.y,
                    })
                }
                _ => None,
            },
            Action::ReplaceSelectedText => match data {
                Some(ActionData::Value(val)) => {
                    Some(ExtendedAccessibilityAction::ReplaceSelectedText {
                        target_id: id,
                        text: val.to_string(),
                    })
                }
                _ => None,
            },
            Action::CustomAction => match data {
                Some(ActionData::CustomAction(action_id)) => {
                    Some(ExtendedAccessibilityAction::CustomAction {
                        target_id: id,
                        action_id: *action_id,
                    })
                }
                _ => None,
            },
            Action::SetValue => match data {
                Some(ActionData::Value(val)) => Some(ExtendedAccessibilityAction::Core(
                    AccessibilityAction::SetValue {
                        target_id: id,
                        value: val.to_string(),
                    },
                )),
                Some(ActionData::NumericValue(num)) => Some(ExtendedAccessibilityAction::Core(
                    AccessibilityAction::SetValue {
                        target_id: id,
                        value: num.to_string(),
                    },
                )),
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
        let mut node_id = self.ids.get_or_insert(&node.id);
        let mut owner_str_id = std::borrow::Cow::Borrowed(node.id.as_str());
        if !self.emitted.insert(node_id) {
            // Two nodes share one string id (for example the same file shown in two editor
            // groups). Give the repeat a stable, distinct id instead of sending AccessKit a
            // duplicate child, which panics and closes the app.
            if self.warned_duplicates.insert(node.id.clone()) {
                eprintln!(
                    "[accessibility] duplicate node id '{}'; giving the repeat a unique id",
                    node.id
                );
            }
            let mut n = 2usize;
            loop {
                let candidate = format!("{}#dup.{n}", node.id);
                let candidate_id = self.ids.get_or_insert(&candidate);
                if self.emitted.insert(candidate_id) {
                    node_id = candidate_id;
                    owner_str_id = std::borrow::Cow::Owned(candidate);
                    break;
                }
                n += 1;
            }
        }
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

        // States
        if node.state.selected
            || matches!(
                node.role,
                AccessibleRole::Tab
                    | AccessibleRole::TreeItem
                    | AccessibleRole::ListItem
                    | AccessibleRole::ListBoxOption
            )
        {
            ak.set_selected(node.state.selected);
        }
        if let Some(expanded) = node.state.expanded {
            ak.set_expanded(expanded);
        }
        if let Some(checked) = node.state.checked {
            ak.set_toggled(match checked {
                AccessibleCheckedState::Unchecked => Toggled::False,
                AccessibleCheckedState::Checked => Toggled::True,
                AccessibleCheckedState::Mixed => Toggled::Mixed,
            });
        }
        if node.state.disabled {
            ak.set_disabled();
        }
        if node.state.read_only {
            ak.set_read_only();
        }
        if node.state.required {
            ak.set_required();
        }
        if node.state.busy {
            ak.set_busy();
        }
        if let Some(invalid) = node.state.invalid {
            ak.set_invalid(match invalid {
                AccessibleInvalidState::True => Invalid::True,
                AccessibleInvalidState::Grammar => Invalid::Grammar,
                AccessibleInvalidState::Spelling => Invalid::Spelling,
            });
        }
        if node.state.multiselectable {
            ak.set_multiselectable();
        }
        if node.state.hidden {
            ak.set_hidden();
        }
        if let Some(live) = node.live {
            ak.set_live(match live {
                AccessibleLive::Off => Live::Off,
                AccessibleLive::Polite => Live::Polite,
                AccessibleLive::Assertive => Live::Assertive,
            });
        } else if matches!(node.role, AccessibleRole::Alert) {
            ak.set_live(Live::Assertive);
        } else if matches!(node.role, AccessibleRole::StatusBar | AccessibleRole::Log) {
            ak.set_live(Live::Polite);
        }
        if node.state.live_atomic {
            ak.set_live_atomic();
        }
        let is_modal = node.state.modal.unwrap_or(matches!(
            node.role,
            AccessibleRole::Dialog | AccessibleRole::AlertDialog
        ));
        if is_modal {
            ak.set_modal();
        }

        // Positional, orientation, popup, current, shortcut, numeric, and grid properties
        if let Some(level) = node.level {
            ak.set_level(level);
        }
        if let Some(pos) = node.pos_in_set {
            ak.set_position_in_set(pos);
        }
        if let Some(size) = node.set_size {
            ak.set_size_of_set(size);
        }
        if let Some(orientation) = node.orientation {
            ak.set_orientation(match orientation {
                AccessibleOrientation::Horizontal => Orientation::Horizontal,
                AccessibleOrientation::Vertical => Orientation::Vertical,
            });
        }
        if let Some(popup) = node.has_popup {
            ak.set_has_popup(match popup {
                AccessibleHasPopup::Menu => HasPopup::Menu,
                AccessibleHasPopup::Listbox => HasPopup::Listbox,
                AccessibleHasPopup::Tree => HasPopup::Tree,
                AccessibleHasPopup::Grid => HasPopup::Grid,
                AccessibleHasPopup::Dialog => HasPopup::Dialog,
            });
        }
        if let Some(current) = node.aria_current {
            ak.set_aria_current(match current {
                AccessibleCurrent::False => AriaCurrent::False,
                AccessibleCurrent::True => AriaCurrent::True,
                AccessibleCurrent::Page => AriaCurrent::Page,
                AccessibleCurrent::Step => AriaCurrent::Step,
                AccessibleCurrent::Location => AriaCurrent::Location,
                AccessibleCurrent::Date => AriaCurrent::Date,
                AccessibleCurrent::Time => AriaCurrent::Time,
            });
        }
        if let Some(placeholder) = &node.placeholder {
            if !placeholder.is_empty() {
                ak.set_placeholder(placeholder.clone());
            }
        }
        if let Some(shortcut) = &node.keyboard_shortcut {
            if !shortcut.is_empty() {
                ak.set_keyboard_shortcut(shortcut.clone());
            }
        }
        if let Some(tooltip) = &node.tooltip {
            if !tooltip.is_empty() {
                ak.set_tooltip(tooltip.clone());
            }
        }
        if let Some(v) = node.numeric_value.filter(|v| v.is_finite()) {
            ak.set_numeric_value(v);
        }
        if let Some(v) = node.min_value.filter(|v| v.is_finite()) {
            ak.set_min_numeric_value(v);
        }
        if let Some(v) = node.max_value.filter(|v| v.is_finite()) {
            ak.set_max_numeric_value(v);
        }
        if let Some(r) = node.row_count {
            ak.set_row_count(r);
        }
        if let Some(c) = node.column_count {
            ak.set_column_count(c);
        }
        if let Some(r) = node.row_index {
            ak.set_row_index(r);
        }
        if let Some(c) = node.column_index {
            ak.set_column_index(c);
        }

        apply_supported_actions(node, &mut ak);

        let mut child_ids = Vec::with_capacity(node.children.len());

        // Emit per-line & per-character Role::TextRun children for TextEditor, TextInput,
        // SearchInput, PasswordInput, EditableComboBox, and Terminal nodes with a text value.
        if node.role.supports_text_runs() {
            if let Some(text) = &node.value {
                let (run_nodes, selection) = self.build_text_runs(
                    &owner_str_id,
                    text,
                    node.text_selection,
                    node.bounds,
                    node.text_metrics.as_ref(),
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

    fn build_text_runs(
        &mut self,
        owner_id: &str,
        text: &str,
        selection: Option<AccessibleTextSelection>,
        container_bounds: Rect,
        metrics: Option<&AccessibleTextMetrics>,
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

        let line_count = slices.len().max(1);
        let default_line_h = metrics
            .map(|m| m.line_height.max(1.0))
            .unwrap_or_else(|| {
                let h = container_bounds.height();
                if h.is_finite() && h > 0.0 {
                    (h / line_count as f32).clamp(1.0, 24.0)
                } else {
                    18.0
                }
            });
        let default_char_w = metrics.map(|m| m.char_width.max(1.0)).unwrap_or(8.0);
        let pad_left = metrics.map(|m| m.padding_left).unwrap_or(0.0);
        let pad_top = metrics.map(|m| m.padding_top).unwrap_or(0.0);
        let scroll_x = metrics.map(|m| m.scroll_offset_x).unwrap_or(0.0);
        let scroll_y = metrics.map(|m| m.scroll_offset_y).unwrap_or(0.0);
        let scale = sanitize_scale_factor(self.scale_factor);

        let mut runs = Vec::with_capacity(slices.len());
        let mut run_ranges: Vec<(NodeId, usize, usize, Vec<usize>, bool)> =
            Vec::with_capacity(slices.len());

        for (idx, (start_byte, part)) in slices.iter().enumerate() {
            let run_str_id = format!("{owner_id}#textrun.{idx}");
            let run_id = self.ids.get_or_insert(&run_str_id);

            let (char_lengths, char_byte_offsets, display_widths, has_newline) =
                compute_run_char_layout(part);

            let explicit_line = metrics.and_then(|m| m.lines.get(idx));
            let (positions, widths, run_width_logical) = if let Some(line_layout) = explicit_line {
                if line_layout.char_positions.len() == char_lengths.len()
                    && line_layout.char_widths.len() == char_lengths.len()
                {
                    let pos_scaled: Vec<f32> =
                        line_layout.char_positions.iter().map(|p| p * scale).collect();
                    let w_scaled: Vec<f32> =
                        line_layout.char_widths.iter().map(|w| w * scale).collect();
                    (pos_scaled, w_scaled, line_layout.bounds.width())
                } else {
                    compute_monospace_char_geometry(&display_widths, default_char_w, scale)
                }
            } else {
                compute_monospace_char_geometry(&display_widths, default_char_w, scale)
            };

            let line_rect = if let Some(line_layout) = explicit_line {
                line_layout.bounds
            } else {
                let x = container_bounds.min_x() + pad_left - scroll_x;
                let y = container_bounds.min_y() + pad_top + (idx as f32) * default_line_h - scroll_y;
                let w = run_width_logical.max(container_bounds.width().min(default_char_w));
                Rect::from_xywh(x, y, w.max(0.0), default_line_h)
            };

            let mut run_node = Node::new(Role::TextRun);
            run_node.set_value(part.to_string());
            run_node.set_character_lengths(char_lengths);
            run_node.set_character_positions(positions);
            run_node.set_character_widths(widths);
            let word_starts = compute_word_starts(part, &char_byte_offsets);
            if !word_starts.is_empty() {
                run_node.set_word_starts(word_starts);
            }
            if let Some(r) = to_accesskit_rect(line_rect, self.scale_factor) {
                run_node.set_bounds(r);
            }

            let meta = TextRunMeta {
                editor_id: owner_id.to_string(),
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

fn compute_monospace_char_geometry(
    display_widths: &[u8],
    char_width_logical: f32,
    scale: f32,
) -> (Vec<f32>, Vec<f32>, f32) {
    let mut positions = Vec::with_capacity(display_widths.len());
    let mut widths = Vec::with_capacity(display_widths.len());
    let mut cursor_logical = 0.0f32;
    for &cols in display_widths {
        let w = f32::from(cols) * char_width_logical;
        positions.push(cursor_logical * scale);
        widths.push(w * scale);
        cursor_logical += w;
    }
    (positions, widths, cursor_logical)
}

fn compute_word_starts(part: &str, char_byte_offsets: &[usize]) -> Vec<u8> {
    if char_byte_offsets.len() > 256 || part.is_empty() {
        return Vec::new();
    }
    let mut starts = Vec::new();
    for (byte_idx, _word) in part.unicode_word_indices() {
        if let Ok(char_idx) = char_byte_offsets.binary_search(&byte_idx) {
            if let Ok(idx_u8) = u8::try_from(char_idx) {
                starts.push(idx_u8);
            }
        }
    }
    starts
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
            "blur" => add(Action::Blur),
            "click" | "activate" | "press" => add(Action::Click),
            "expand" => add(Action::Expand),
            "collapse" => add(Action::Collapse),
            "increment" => add(Action::Increment),
            "decrement" => add(Action::Decrement),
            "showtooltip" | "show_tooltip" => add(Action::ShowTooltip),
            "hidetooltip" | "hide_tooltip" => add(Action::HideTooltip),
            "contextmenu" | "showcontextmenu" | "show_context_menu" => {
                add(Action::ShowContextMenu)
            }
            "toggle" => {
                add(Action::Click);
                if node.state.expanded.is_some() {
                    add(Action::Expand);
                    add(Action::Collapse);
                }
            }
            "scroll" | "scrollintoview" | "scroll_into_view" => add(Action::ScrollIntoView),
            "scrollup" | "scroll_up" => add(Action::ScrollUp),
            "scrolldown" | "scroll_down" => add(Action::ScrollDown),
            "scrollleft" | "scroll_left" => add(Action::ScrollLeft),
            "scrollright" | "scroll_right" => add(Action::ScrollRight),
            "setscrolloffset" | "set_scroll_offset" => add(Action::SetScrollOffset),
            "settextselection" | "set_text_selection" => add(Action::SetTextSelection),
            "replaceselectedtext" | "replace_selected_text" => {
                if !node.state.read_only {
                    add(Action::ReplaceSelectedText);
                }
            }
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
                add(Action::ReplaceSelectedText);
            }
        }
        AccessibleRole::TextInput
        | AccessibleRole::SearchInput
        | AccessibleRole::PasswordInput
        | AccessibleRole::EditableComboBox => {
            add(Action::Focus);
            add(Action::SetTextSelection);
            if !node.state.read_only {
                add(Action::SetValue);
                add(Action::ReplaceSelectedText);
            }
        }
        AccessibleRole::Terminal => {
            add(Action::Focus);
            add(Action::SetTextSelection);
            add(Action::ScrollIntoView);
        }
        AccessibleRole::CheckBox
        | AccessibleRole::RadioButton
        | AccessibleRole::Switch
        | AccessibleRole::MenuItemCheckBox
        | AccessibleRole::MenuItemRadio => {
            add(Action::Focus);
            add(Action::Click);
        }
        AccessibleRole::Slider | AccessibleRole::SpinButton => {
            add(Action::Focus);
            if !node.state.read_only {
                add(Action::Increment);
                add(Action::Decrement);
                add(Action::SetValue);
            }
        }
        AccessibleRole::Button
        | AccessibleRole::Link
        | AccessibleRole::Tab
        | AccessibleRole::TreeItem
        | AccessibleRole::ListItem
        | AccessibleRole::ListBoxOption
        | AccessibleRole::MenuItem
        | AccessibleRole::BreadcrumbItem
        | AccessibleRole::ComboBox => {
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

/// Computes AccessKit `character_lengths`, starting byte offsets, and terminal-column widths
/// for a single line run. Line endings (`\r\n` or `\n`) are emitted as a single trailing entry.
fn compute_run_char_layout(part: &str) -> (Vec<u8>, Vec<usize>, Vec<u8>, bool) {
    let (body, eol_len) = if let Some(stripped) = part.strip_suffix("\r\n") {
        (stripped, 2usize)
    } else if let Some(stripped) = part.strip_suffix('\n') {
        (stripped, 1usize)
    } else {
        (part, 0usize)
    };

    let mut lengths = Vec::new();
    let mut byte_offsets = Vec::new();
    let mut display_widths = Vec::new();

    for (b_idx, g) in body.grapheme_indices(true) {
        if g.len() <= 255 {
            byte_offsets.push(b_idx);
            lengths.push(g.len() as u8);
            let cols = if g == "\t" {
                4u8
            } else {
                g.width().min(255) as u8
            };
            display_widths.push(cols.max(1));
        } else {
            for (c_off, ch) in g.char_indices() {
                byte_offsets.push(b_idx + c_off);
                lengths.push(ch.len_utf8() as u8);
                display_widths.push(1);
            }
        }
    }

    if eol_len > 0 {
        byte_offsets.push(body.len());
        lengths.push(eol_len as u8);
        display_widths.push(0);
    }
    byte_offsets.push(part.len());

    (lengths, byte_offsets, display_widths, eol_len > 0)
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
    use crate::accessibility::{build_text_input_node, AccessibleState};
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
        .with_text_metrics(AccessibleTextMetrics::monospace(20.0, 8.0))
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
        .with_level(1)
        .with_pos_in_set(1)
        .with_set_size(3)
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

    /// Hand-test bug C2: splitting an editor showed the same file in two groups with one id,
    /// and AccessKit panicked on the duplicate child. Every emitted node must be unique and
    /// have exactly one parent.
    #[test]
    fn test_duplicate_string_ids_never_become_duplicate_children() {
        let editor = |focused: bool| {
            AccessibleNode::new(
                "workbench.editor.text.file:///main.rs",
                AccessibleRole::TextEditor,
                "main.rs",
                Rect::from_xywh(0.0, 0.0, 300.0, 200.0),
            )
            .with_value("fn main() {}\nlet x = 1;")
            .with_focused(focused)
        };
        let root = AccessibleNode::new(
            "workbench.window",
            AccessibleRole::Window,
            "RustCode",
            Rect::from_xywh(0.0, 0.0, 800.0, 600.0),
        )
        .with_child(
            AccessibleNode::new("g0", AccessibleRole::Panel, "Group 1", Rect::from_xywh(0.0, 0.0, 400.0, 600.0))
                .with_child(editor(false)),
        )
        .with_child(
            AccessibleNode::new("g1", AccessibleRole::Panel, "Group 2", Rect::from_xywh(400.0, 0.0, 400.0, 600.0))
                .with_child(editor(true)),
        );
        let tree = AccessibilityTree::new(root);
        let mut bridge = AccessKitBridge::new();
        for update in [bridge.build_full_update(&tree), bridge.build_full_update(&tree)] {
            let mut ids = HashSet::new();
            let mut child_refs: HashMap<NodeId, usize> = HashMap::new();
            for (id, node) in &update.nodes {
                assert!(ids.insert(*id), "node {id:?} emitted twice");
                for child in node.children() {
                    *child_refs.entry(*child).or_default() += 1;
                }
            }
            for (child, count) in child_refs {
                assert_eq!(count, 1, "child {child:?} has {count} parents");
                assert!(ids.contains(&child), "child {child:?} missing from update");
            }
        }
        assert!(bridge
            .node_id_for("workbench.editor.text.file:///main.rs#dup.2")
            .is_some());
    }

    #[test]
    fn test_role_mapping_for_every_accessible_role() {
        for &role in AccessibleRole::ALL {
            let mapped = map_role_to_accesskit(role);
            assert_ne!(mapped, Role::Unknown, "role {role:?} should map cleanly");
        }
        assert_eq!(
            map_role_to_accesskit(AccessibleRole::TextEditor),
            Role::MultilineTextInput
        );
        assert_eq!(map_role_to_accesskit(AccessibleRole::Dialog), Role::Dialog);
        assert_eq!(
            map_role_to_accesskit(AccessibleRole::Terminal),
            Role::Terminal
        );
        assert_eq!(
            map_role_to_accesskit(AccessibleRole::CheckBox),
            Role::CheckBox
        );
    }

    #[test]
    fn test_full_aria_states_and_per_line_per_char_text_run_bounds() {
        let input = build_text_input_node(
            "find.input",
            AccessibleRole::TextInput,
            "Find",
            Rect::from_xywh(50.0, 20.0, 240.0, 24.0),
            "ab界",
            2,
            "ab界".len(),
            AccessibleTextMetrics::monospace(20.0, 10.0),
        )
        .with_required(true)
        .with_busy(true)
        .with_invalid(AccessibleInvalidState::Spelling)
        .with_placeholder("Type to search");

        let checkbox = AccessibleNode::new(
            "find.regex",
            AccessibleRole::CheckBox,
            "Use Regular Expression",
            Rect::from_xywh(300.0, 20.0, 20.0, 20.0),
        )
        .with_checked(AccessibleCheckedState::Mixed)
        .with_keyboard_shortcut("Alt+R");

        let editor = AccessibleNode::new(
            "ed",
            AccessibleRole::TextEditor,
            "doc.rs",
            Rect::from_xywh(0.0, 50.0, 400.0, 200.0),
        )
        .with_value("first line\nsecond line")
        .with_text_metrics(AccessibleTextMetrics::monospace(20.0, 8.0));

        let root = AccessibleNode::new(
            "win",
            AccessibleRole::Window,
            "Win",
            Rect::from_xywh(0.0, 0.0, 500.0, 300.0),
        )
        .with_child(input)
        .with_child(checkbox)
        .with_child(editor);

        let mut bridge = AccessKitBridge::new().with_scale_factor(2.0);
        let upd = bridge.build_full_update(&AccessibilityTree::new(root));
        let map: HashMap<NodeId, &Node> = upd.nodes.iter().map(|(i, n)| (*i, n)).collect();

        let input_ak = map[&bridge.node_id_for("find.input").unwrap()];
        assert!(input_ak.is_required());
        assert!(input_ak.is_busy());
        assert_eq!(input_ak.invalid(), Some(Invalid::Spelling));
        assert_eq!(input_ak.placeholder(), Some("Type to search"));
        assert_eq!(input_ak.children().len(), 1);
        let run = map[&input_ak.children()[0]];
        assert_eq!(run.role(), Role::TextRun);
        assert_eq!(run.character_lengths(), &[1u8, 1, 3][..]);
        // Scaled by 2.0: 'a' width=20, 'b' width=20, CJK '界' (2 cols) width=40.
        assert_eq!(run.character_positions(), Some(&[0.0f32, 20.0, 40.0][..]));
        assert_eq!(run.character_widths(), Some(&[20.0f32, 20.0, 40.0][..]));

        let cb_ak = map[&bridge.node_id_for("find.regex").unwrap()];
        assert_eq!(cb_ak.toggled(), Some(Toggled::Mixed));
        assert_eq!(cb_ak.keyboard_shortcut(), Some("Alt+R"));

        // Editor lines have distinct vertical y bounds (line 0: y=100..140, line 1: y=140..180 at 2x).
        let ed_ak = map[&bridge.node_id_for("ed").unwrap()];
        assert_eq!(ed_ak.children().len(), 2);
        let b0 = map[&ed_ak.children()[0]].bounds().unwrap();
        let b1 = map[&ed_ak.children()[1]].bounds().unwrap();
        assert_eq!(b0.y0, 100.0);
        assert_eq!(b0.y1, 140.0);
        assert_eq!(b1.y0, 140.0);
        assert_eq!(b1.y1, 180.0);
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

        let item_id = bridge.node_id_for("explorer.item.src").unwrap();
        assert_eq!(node_map[&item_id].level(), Some(1));
        assert_eq!(node_map[&item_id].position_in_set(), Some(1));
        assert_eq!(node_map[&item_id].size_of_set(), Some(3));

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

        let live_id = bridge.node_id_for("workbench.live").unwrap();
        assert_eq!(node_map[&live_id].live(), Some(Live::Polite));

        let mut bridge2 = AccessKitBridge::new();
        let update2 = bridge2.build_full_update(&tree1);
        assert_eq!(update2.focus, editor_id);
        assert_eq!(bridge2.node_id_for("workbench.window"), Some(root_id));
        assert_eq!(
            bridge2.node_id_for("explorer.item.src"),
            bridge.node_id_for("explorer.item.src")
        );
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

        assert!(bridge.build_update(&tree1).is_none());

        let tree_focus = sample_tree("explorer.item.src", "hello");
        let upd_focus = bridge.build_update(&tree_focus).expect("focus update");
        assert!(upd_focus.nodes.is_empty());
        assert!(upd_focus.tree.is_none());
        assert_eq!(
            upd_focus.focus,
            bridge.node_id_for("explorer.item.src").unwrap()
        );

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
    fn test_action_request_mapping_and_extended_actions() {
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

        // Extended actions map via map_extended_action_request.
        let replace_req = ActionRequest {
            action: Action::ReplaceSelectedText,
            target_tree: TreeId::ROOT,
            target_node: editor_id,
            data: Some(ActionData::Value("replacement".into())),
        };
        assert_eq!(
            bridge.map_extended_action_request(&replace_req),
            Some(ExtendedAccessibilityAction::ReplaceSelectedText {
                target_id: "editor.main".to_string(),
                text: "replacement".to_string(),
            })
        );
        assert_eq!(
            bridge.map_extended_action_request(&ActionRequest {
                action: Action::ShowContextMenu,
                target_tree: TreeId::ROOT,
                target_node: item_id,
                data: None,
            }),
            Some(ExtendedAccessibilityAction::ShowContextMenu {
                target_id: "explorer.item.src".to_string(),
            })
        );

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
