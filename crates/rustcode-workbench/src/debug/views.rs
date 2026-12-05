//! Specialized Debug UI widgets & views for M6.2:
//! - [`DebugHoverModel`]: hover evaluation popup with expandable object tree
//! - [`InlineDebugValue`]: inline editor variable value decorations
//! - [`DisassemblyView`]: DAP `disassemble` instruction viewer with PC highlight & address breakpoints
//! - [`MemoryHexView`]: DAP `readMemory` / `writeMemory` editable Hex + ASCII grid

use crate::text_input::{TextInputRenderStyle, TextInputState};
use parking_lot::Mutex;
use rustcode_platform::render::{
    Edges, EventResult, FontMetrics, GlyphRun, InputEvent, KeyCode, MouseButton, Point, Quad, Rect,
    Rgba, Scene, Shadow, View, WorkbenchThemeStyles,
};
use rustcode_protocols::dap::{
    DapClient, DapError, DisassembleArguments, DisassembledInstruction, EvaluateResponseBody,
    ReadMemoryResponseBody, Scope, Variable,
};
use std::collections::{BTreeMap, HashMap, HashSet};

// ============================================================================
// 1. Hover Evaluation Widget Model
// ============================================================================

#[derive(Debug, Clone)]
pub struct DebugHoverModel {
    pub is_visible: bool,
    pub expression: String,
    pub result: String,
    pub type_name: Option<String>,
    pub variables_reference: u32,
    pub root_expanded: bool,
    pub expanded_refs: HashSet<u32>,
    pub children_cache: HashMap<u32, Vec<Variable>>,
    pub anchor: Point,
    pub pending_expand_ref: Option<u32>,
}

impl Default for DebugHoverModel {
    fn default() -> Self {
        Self::new()
    }
}

impl DebugHoverModel {
    pub fn new() -> Self {
        Self {
            is_visible: false,
            expression: String::new(),
            result: String::new(),
            type_name: None,
            variables_reference: 0,
            root_expanded: false,
            expanded_refs: HashSet::new(),
            children_cache: HashMap::new(),
            anchor: Point::zero(),
            pending_expand_ref: None,
        }
    }

    pub fn show(
        &mut self,
        expression: impl Into<String>,
        body: EvaluateResponseBody,
        anchor: Point,
    ) {
        self.is_visible = true;
        self.expression = expression.into();
        self.result = body.result;
        self.type_name = body.type_name;
        self.variables_reference = body.variables_reference;
        self.root_expanded = false;
        self.expanded_refs.clear();
        self.children_cache.clear();
        self.anchor = anchor;
        self.pending_expand_ref = None;
    }

    pub fn hide(&mut self) {
        self.is_visible = false;
        self.root_expanded = false;
        self.pending_expand_ref = None;
    }

    pub fn apply_children(&mut self, variables_reference: u32, children: Vec<Variable>) {
        self.children_cache.insert(variables_reference, children);
    }

    pub fn toggle_root_expand(&mut self) -> Option<u32> {
        if self.variables_reference == 0 {
            return None;
        }
        self.root_expanded = !self.root_expanded;
        if self.root_expanded && !self.children_cache.contains_key(&self.variables_reference) {
            self.pending_expand_ref = Some(self.variables_reference);
            Some(self.variables_reference)
        } else {
            None
        }
    }

    pub fn toggle_child_expand(&mut self, variables_reference: u32) -> Option<u32> {
        if variables_reference == 0 {
            return None;
        }
        if self.expanded_refs.contains(&variables_reference) {
            self.expanded_refs.remove(&variables_reference);
            None
        } else {
            self.expanded_refs.insert(variables_reference);
            if !self.children_cache.contains_key(&variables_reference) {
                self.pending_expand_ref = Some(variables_reference);
                Some(variables_reference)
            } else {
                None
            }
        }
    }

    pub async fn evaluate_from_client(
        &mut self,
        client: &DapClient,
        expression: &str,
        frame_id: Option<u32>,
        anchor: Point,
    ) -> Result<(), DapError> {
        let body = client.evaluate(expression, frame_id).await?;
        self.show(expression, body, anchor);
        Ok(())
    }

    pub async fn expand_from_client(
        &mut self,
        client: &DapClient,
        variables_reference: u32,
    ) -> Result<usize, DapError> {
        let vars = client.variables(variables_reference).await?;
        let count = vars.len();
        self.apply_children(variables_reference, vars);
        if variables_reference == self.variables_reference {
            self.root_expanded = true;
        } else {
            self.expanded_refs.insert(variables_reference);
        }
        Ok(count)
    }

    fn flattened_children(&self) -> Vec<(usize, Variable, bool)> {
        let mut out = Vec::new();
        if !self.root_expanded || self.variables_reference == 0 {
            return out;
        }
        let mut visited = HashSet::new();
        visited.insert(self.variables_reference);
        self.collect_children(self.variables_reference, 1, &mut visited, &mut out);
        out
    }

    fn collect_children(
        &self,
        var_ref: u32,
        depth: usize,
        visited: &mut HashSet<u32>,
        out: &mut Vec<(usize, Variable, bool)>,
    ) {
        if depth > 12 {
            return;
        }
        let Some(children) = self.children_cache.get(&var_ref) else {
            return;
        };
        for child in children {
            let expanded = child.variables_reference > 0
                && self.expanded_refs.contains(&child.variables_reference);
            out.push((depth, child.clone(), expanded));
            if expanded && visited.insert(child.variables_reference) {
                self.collect_children(child.variables_reference, depth + 1, visited, out);
                visited.remove(&child.variables_reference);
            }
        }
    }
}

impl View for DebugHoverModel {
    fn render(
        &self,
        bounds: Rect,
        theme: &WorkbenchThemeStyles,
        font: &FontMetrics,
        scene: &mut Scene,
    ) {
        if !self.is_visible || !bounds.is_finite_positive() || !font.is_finite() {
            return;
        }
        let children = self.flattened_children();
        let row_h = 20.0;
        let rows = 1 + children.len();
        let popup_h = (rows as f32 * row_h + 10.0).min(bounds.height());
        let popup_w = 340.0_f32.min(bounds.width());
        let popup_rect = Rect::from_xywh(
            self.anchor.x.clamp(bounds.min_x(), (bounds.max_x() - popup_w).max(bounds.min_x())),
            self.anchor.y.clamp(bounds.min_y(), (bounds.max_y() - popup_h).max(bounds.min_y())),
            popup_w,
            popup_h,
        );
        if !popup_rect.is_finite_positive() {
            return;
        }
        scene.push_finite_shadow(Shadow {
            bounds: popup_rect,
            offset: Point::new(0.0, 4.0),
            blur: 10.0,
            spread: 0.0,
            color: Rgba::new(0.0, 0.0, 0.0, 0.45),
        });
        scene.push_finite_quad(
            Quad::new(popup_rect)
                .with_background(theme.command_palette_bg)
                .with_border_edges(theme.panel_border, Edges::all(1.0))
                .with_corner_radius(4.0),
        );
        scene.push_clip(popup_rect);
        let arrow = if self.variables_reference > 0 {
            if self.root_expanded { "▾ " } else { "▸ " }
        } else {
            ""
        };
        let header = match &self.type_name {
            Some(ty) if !ty.is_empty() => {
                format!("{}{}: {} ({})", arrow, self.expression, self.result, ty)
            }
            _ => format!("{}{}: {}", arrow, self.expression, self.result),
        };
        let mut y = popup_rect.min_y() + 5.0;
        scene.push_finite_text(
            GlyphRun::new(
                header,
                Point::new(popup_rect.min_x() + 8.0, y),
                popup_rect,
                theme.editor_foreground,
                font.font_size * 0.85,
            )
            .with_font_metrics(font),
        );
        y += row_h;
        for (depth, var, expanded) in children {
            if y > popup_rect.max_y() {
                break;
            }
            let indent = popup_rect.min_x() + 8.0 + depth as f32 * 14.0;
            let pfx = if var.variables_reference > 0 {
                if expanded { "▾ " } else { "▸ " }
            } else {
                "  "
            };
            let line = format!("{}{}: {}", pfx, var.name, var.value);
            scene.push_finite_text(
                GlyphRun::new(
                    line,
                    Point::new(indent, y),
                    popup_rect,
                    theme.editor_foreground,
                    font.font_size * 0.82,
                )
                .with_font_metrics(font),
            );
            y += row_h;
        }
        scene.pop_clip();
    }

    fn handle_event(&mut self, event: &InputEvent, bounds: Rect) -> EventResult {
        if !self.is_visible {
            return EventResult::Ignored;
        }
        match event {
            InputEvent::KeyDown(key) if key.key == KeyCode::Escape => {
                self.hide();
                EventResult::Consumed
            }
            InputEvent::MouseDown(mouse) if mouse.button == MouseButton::Left => {
                let children = self.flattened_children();
                let row_h = 20.0;
                let popup_h = ((1 + children.len()) as f32 * row_h + 10.0).min(bounds.height());
                let popup_w = 340.0_f32.min(bounds.width());
                let popup_rect = Rect::from_xywh(
                    self.anchor.x.clamp(bounds.min_x(), (bounds.max_x() - popup_w).max(bounds.min_x())),
                    self.anchor.y.clamp(bounds.min_y(), (bounds.max_y() - popup_h).max(bounds.min_y())),
                    popup_w,
                    popup_h,
                );
                if !popup_rect.contains(mouse.position) {
                    self.hide();
                    return EventResult::Ignored;
                }
                let row_idx = ((mouse.position.y - popup_rect.min_y() - 5.0) / row_h)
                    .floor()
                    .max(0.0) as usize;
                if row_idx == 0 {
                    self.toggle_root_expand();
                } else if let Some((_, var, _)) = children.get(row_idx - 1) {
                    self.toggle_child_expand(var.variables_reference);
                }
                EventResult::Consumed
            }
            _ => EventResult::Ignored,
        }
    }
}

// ============================================================================
// 2. Inline Debug Values Decoration Model
// ============================================================================

/// Inline variable value decoration rendered at the end of a source line while paused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineDebugValue {
    /// 0-based line index in the editor buffer.
    pub line: usize,
    pub variable_name: String,
    pub value: String,
    pub display_text: String,
}

/// Computes inline debug value decorations by matching local scope variable identifiers
/// referenced in the visible window around `active_line_1based`.
pub fn compute_inline_debug_values(
    source_lines: &[&str],
    active_line_1based: u32,
    scopes: &[Scope],
    variables: &HashMap<u32, Vec<Variable>>,
) -> Vec<InlineDebugValue> {
    let mut name_to_val: BTreeMap<String, String> = BTreeMap::new();
    for scope in scopes {
        if scope.expensive {
            continue;
        }
        if let Some(vars) = variables.get(&scope.variables_reference) {
            for v in vars {
                if !v.name.is_empty() {
                    name_to_val
                        .entry(v.name.clone())
                        .or_insert_with(|| v.value.clone());
                }
            }
        }
    }
    if name_to_val.is_empty() || source_lines.is_empty() {
        return Vec::new();
    }

    let active_0 = (active_line_1based as usize).saturating_sub(1);
    let start_line = active_0.saturating_sub(25);
    let end_line = active_0.min(source_lines.len().saturating_sub(1));

    let mut out = Vec::new();
    for (line_idx, &line_str) in source_lines
        .iter()
        .enumerate()
        .take(end_line + 1)
        .skip(start_line)
    {
        let mut seen_on_line = HashSet::new();
        for token in split_identifiers(line_str) {
            if let Some(val) = name_to_val.get(token) {
                if seen_on_line.insert(token.to_string()) {
                    out.push(InlineDebugValue {
                        line: line_idx,
                        variable_name: token.to_string(),
                        value: val.clone(),
                        display_text: format!("{token} = {val}"),
                    });
                }
            }
        }
    }
    out
}

fn split_identifiers(line: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start: Option<usize> = None;
    for (idx, ch) in line.char_indices() {
        let is_ident = ch.is_alphanumeric() || ch == '_';
        if is_ident {
            if start.is_none() && (ch.is_alphabetic() || ch == '_') {
                start = Some(idx);
            }
        } else if let Some(s) = start.take() {
            out.push(&line[s..idx]);
        }
    }
    if let Some(s) = start {
        out.push(&line[s..]);
    }
    out
}

// ============================================================================
// 3. Disassembly View (DAP `disassemble`)
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DisassemblyAction {
    ToggleAddressBreakpoint { address: String, enabled: bool },
    SelectInstruction { address: String },
    Refresh { memory_reference: String },
}

pub struct DisassemblyView {
    pub memory_reference: String,
    pub instructions: Vec<DisassembledInstruction>,
    pub current_pc: Option<String>,
    pub address_breakpoints: HashSet<String>,
    pub selected_index: usize,
    pub scroll_row: usize,
    pub last_action: Option<DisassemblyAction>,
    last_bounds: Mutex<Option<Rect>>,
}

impl Default for DisassemblyView {
    fn default() -> Self {
        Self::new()
    }
}

impl DisassemblyView {
    pub const HEADER_HEIGHT: f32 = 28.0;
    pub const ROW_HEIGHT: f32 = 20.0;

    pub fn new() -> Self {
        Self {
            memory_reference: String::new(),
            instructions: Vec::new(),
            current_pc: None,
            address_breakpoints: HashSet::new(),
            selected_index: 0,
            scroll_row: 0,
            last_action: None,
            last_bounds: Mutex::new(None),
        }
    }

    pub fn set_instructions(
        &mut self,
        memory_reference: impl Into<String>,
        instructions: Vec<DisassembledInstruction>,
        current_pc: Option<String>,
    ) {
        self.memory_reference = memory_reference.into();
        self.instructions = instructions;
        self.current_pc = current_pc;
        self.selected_index = self
            .current_pc
            .as_deref()
            .and_then(|pc| {
                self.instructions
                    .iter()
                    .position(|inst| inst.address.eq_ignore_ascii_case(pc))
            })
            .unwrap_or(0);
        self.scroll_row = self.selected_index.saturating_sub(3);
    }

    pub fn toggle_address_breakpoint(&mut self, address: &str) -> bool {
        let enabled = if self.address_breakpoints.contains(address) {
            self.address_breakpoints.remove(address);
            false
        } else {
            self.address_breakpoints.insert(address.to_string());
            true
        };
        self.last_action = Some(DisassemblyAction::ToggleAddressBreakpoint {
            address: address.to_string(),
            enabled,
        });
        enabled
    }

    pub async fn load_from_client(
        &mut self,
        client: &DapClient,
        memory_reference: &str,
        instruction_offset: i64,
        instruction_count: u32,
        current_pc: Option<String>,
    ) -> Result<usize, DapError> {
        let instructions = client
            .disassemble(DisassembleArguments {
                memory_reference: memory_reference.to_string(),
                offset: None,
                instruction_offset: Some(instruction_offset),
                instruction_count,
                resolve_symbols: Some(true),
            })
            .await?;
        let count = instructions.len();
        self.set_instructions(memory_reference, instructions, current_pc);
        Ok(count)
    }

    fn visible_capacity(&self, bounds: Rect) -> usize {
        (((bounds.height() - Self::HEADER_HEIGHT).max(0.0) / Self::ROW_HEIGHT).floor() as usize)
            .max(1)
    }

    fn ensure_selected_visible(&mut self, bounds: Rect) {
        let cap = self.visible_capacity(bounds);
        if self.selected_index < self.scroll_row {
            self.scroll_row = self.selected_index;
        } else if self.selected_index >= self.scroll_row + cap {
            self.scroll_row = self.selected_index + 1 - cap;
        }
    }
}

impl View for DisassemblyView {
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

        scene.push_finite_quad(Quad::new(bounds).with_background(theme.editor_background));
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
        let title = if self.memory_reference.is_empty() {
            "DISASSEMBLY".to_string()
        } else {
            format!(
                "DISASSEMBLY @ {} ({} instructions)",
                self.memory_reference,
                self.instructions.len()
            )
        };
        scene.push_finite_text(
            GlyphRun::new(
                title,
                Point::new(header.min_x() + 10.0, header.min_y() + 6.0),
                header,
                theme.editor_foreground,
                font.font_size * 0.88,
            )
            .with_font_metrics(font),
        );

        let body_y = bounds.min_y() + Self::HEADER_HEIGHT;
        let body_h = (bounds.height() - Self::HEADER_HEIGHT).max(0.0);
        let body_rect = Rect::from_xywh(bounds.min_x(), body_y, bounds.width(), body_h);
        if !body_rect.is_finite_positive() {
            return;
        }

        scene.push_clip(body_rect);
        let cap = self.visible_capacity(bounds);
        let start = self.scroll_row.min(self.instructions.len());
        let end = (start + cap + 1).min(self.instructions.len());

        for (vis_idx, inst) in self.instructions[start..end].iter().enumerate() {
            let idx = start + vis_idx;
            let ry = body_y + vis_idx as f32 * Self::ROW_HEIGHT;
            let row_rect = Rect::from_xywh(bounds.min_x(), ry, bounds.width(), Self::ROW_HEIGHT);

            let is_pc = self
                .current_pc
                .as_deref()
                .is_some_and(|pc| pc.eq_ignore_ascii_case(&inst.address));
            if is_pc {
                scene.push_finite_quad(
                    Quad::new(row_rect).with_background(Rgba::new(0.55, 0.48, 0.12, 0.35)),
                );
            } else if idx == self.selected_index {
                scene.push_finite_quad(Quad::new(row_rect).with_background(theme.editor_selection));
            }

            // Gutter: breakpoint dot + PC marker
            if self.address_breakpoints.contains(&inst.address) {
                scene.push_finite_quad(
                    Quad::new(Rect::from_xywh(bounds.min_x() + 8.0, ry + 6.0, 8.0, 8.0))
                        .with_background(Rgba::new(0.92, 0.18, 0.18, 1.0))
                        .with_corner_radius(4.0),
                );
            }
            if is_pc {
                scene.push_finite_text(
                    GlyphRun::new(
                        "▶".to_string(),
                        Point::new(bounds.min_x() + 20.0, ry + 2.0),
                        row_rect,
                        theme.editor_warning_foreground,
                        font.font_size * 0.8,
                    )
                    .with_font_metrics(font),
                );
            }

            let bytes_col = inst.instruction_bytes.as_deref().unwrap_or("");
            let sym_col = inst
                .symbol
                .as_deref()
                .map(|s| format!("  ; <{s}>"))
                .unwrap_or_default();
            let row_text = format!(
                "{:<18}  {:<18}  {}{}",
                inst.address, bytes_col, inst.instruction, sym_col
            );
            scene.push_finite_text(
                GlyphRun::new(
                    row_text,
                    Point::new(bounds.min_x() + 36.0, ry + 2.0),
                    row_rect,
                    theme.editor_foreground,
                    font.font_size * 0.85,
                )
                .with_font_metrics(font),
            );
        }
        scene.pop_clip();
        theme.push_scrollbar(
            scene,
            body_rect,
            self.instructions.len() as f32 * Self::ROW_HEIGHT,
            self.scroll_row as f32 * Self::ROW_HEIGHT,
        );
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
                let cap = self.visible_capacity(bounds);
                let max_off = self.instructions.len().saturating_sub(cap);
                let step = (-scroll.delta_y / Self::ROW_HEIGHT).round() as isize;
                self.scroll_row =
                    (self.scroll_row as isize + step).clamp(0, max_off as isize) as usize;
                EventResult::Consumed
            }
            InputEvent::MouseDown(mouse) if mouse.button == MouseButton::Left => {
                if !bounds.contains(mouse.position)
                    || mouse.position.y < bounds.min_y() + Self::HEADER_HEIGHT
                {
                    return EventResult::Ignored;
                }
                let rel_row = ((mouse.position.y - bounds.min_y() - Self::HEADER_HEIGHT)
                    / Self::ROW_HEIGHT)
                    .floor()
                    .max(0.0) as usize;
                let idx = self.scroll_row + rel_row;
                if let Some(inst) = self.instructions.get(idx).cloned() {
                    self.selected_index = idx;
                    if mouse.position.x < bounds.min_x() + 28.0 {
                        self.toggle_address_breakpoint(&inst.address);
                    } else {
                        self.last_action = Some(DisassemblyAction::SelectInstruction {
                            address: inst.address,
                        });
                    }
                }
                EventResult::Consumed
            }
            InputEvent::KeyDown(key) => match key.key {
                KeyCode::ArrowDown => {
                    if !self.instructions.is_empty() {
                        self.selected_index =
                            (self.selected_index + 1).min(self.instructions.len() - 1);
                        self.ensure_selected_visible(bounds);
                    }
                    EventResult::Consumed
                }
                KeyCode::ArrowUp => {
                    self.selected_index = self.selected_index.saturating_sub(1);
                    self.ensure_selected_visible(bounds);
                    EventResult::Consumed
                }
                KeyCode::F9 => {
                    if let Some(addr) = self
                        .instructions
                        .get(self.selected_index)
                        .map(|i| i.address.clone())
                    {
                        self.toggle_address_breakpoint(&addr);
                    }
                    EventResult::Consumed
                }
                _ => EventResult::Ignored,
            },
            _ => EventResult::Ignored,
        }
    }
}

// ============================================================================
// 4. Hex Memory View (DAP `readMemory` / `writeMemory`)
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MemoryViewAction {
    WriteMemory {
        memory_reference: String,
        offset: i64,
        bytes: Vec<u8>,
        base64_data: String,
    },
    ReadMemory {
        memory_reference: String,
        offset: i64,
        count: u32,
    },
}

/// Pure RFC 4648 base64 encoder for DAP `writeMemory` payloads.
pub fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((n >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(n & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

/// Pure RFC 4648 base64 decoder for DAP `readMemory` payloads.
pub fn base64_decode(input: &str) -> Result<Vec<u8>, String> {
    let clean: Vec<u8> = input
        .bytes()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    if !clean.len().is_multiple_of(4) {
        return Err("invalid base64 length".to_string());
    }
    let val_of = |b: u8| -> Result<u8, String> {
        match b {
            b'A'..=b'Z' => Ok(b - b'A'),
            b'a'..=b'z' => Ok(b - b'a' + 26),
            b'0'..=b'9' => Ok(b - b'0' + 52),
            b'+' => Ok(62),
            b'/' => Ok(63),
            _ => Err(format!("invalid base64 byte: {}", b as char)),
        }
    };
    let mut out = Vec::with_capacity((clean.len() / 4) * 3);
    for chunk in clean.as_chunks::<4>().0 {
        let a = val_of(chunk[0])?;
        let b = val_of(chunk[1])?;
        out.push((a << 2) | (b >> 4));
        if chunk[2] != b'=' {
            let c = val_of(chunk[2])?;
            out.push((b << 4) | (c >> 2));
            if chunk[3] != b'=' {
                let d = val_of(chunk[3])?;
                out.push((c << 6) | d);
            }
        }
    }
    Ok(out)
}

fn parse_hex_address(addr: &str) -> u64 {
    let trimmed = addr.trim();
    let stripped = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
        .unwrap_or(trimmed);
    u64::from_str_radix(stripped, 16).unwrap_or(0)
}

pub struct MemoryHexView {
    pub memory_reference: String,
    pub base_address: u64,
    /// Byte offset passed to `readMemory` relative to `memory_reference`, added back on `writeMemory`.
    pub read_offset: i64,
    pub bytes: Vec<u8>,
    /// Uncommitted byte modifications keyed by offset from `base_address`.
    pub dirty_bytes: BTreeMap<usize, u8>,
    pub selected_offset: Option<usize>,
    pub pending_high_nibble: Option<u8>,
    pub bytes_per_row: usize,
    pub scroll_row: usize,
    pub address_input: String,
    pub address_input_state: TextInputState,
    pub address_input_focused: bool,
    pub last_action: Option<MemoryViewAction>,
}

impl Default for MemoryHexView {
    fn default() -> Self {
        Self::new()
    }
}

impl MemoryHexView {
    pub const HEADER_HEIGHT: f32 = 30.0;
    pub const ROW_HEIGHT: f32 = 20.0;

    pub fn new() -> Self {
        Self {
            memory_reference: String::new(),
            base_address: 0,
            read_offset: 0,
            bytes: Vec::new(),
            dirty_bytes: BTreeMap::new(),
            selected_offset: None,
            pending_high_nibble: None,
            bytes_per_row: 16,
            scroll_row: 0,
            address_input: String::new(),
            address_input_state: TextInputState::new(),
            address_input_focused: false,
            last_action: None,
        }
    }

    pub fn load_bytes(&mut self, memory_reference: impl Into<String>, address: &str, bytes: Vec<u8>) {
        self.memory_reference = memory_reference.into();
        self.base_address = parse_hex_address(address);
        self.read_offset = 0;
        self.bytes = bytes;
        self.dirty_bytes.clear();
        self.selected_offset = if self.bytes.is_empty() { None } else { Some(0) };
        self.pending_high_nibble = None;
        self.scroll_row = 0;
        self.address_input = format!("0x{:016x}", self.base_address);
        self.address_input_state.reset_to_end(&self.address_input);
    }

    pub fn load_from_response(
        &mut self,
        memory_reference: &str,
        resp: &ReadMemoryResponseBody,
    ) -> Result<usize, String> {
        let decoded = match resp.data.as_deref() {
            Some(b64) if !b64.is_empty() => base64_decode(b64)?,
            _ => Vec::new(),
        };
        let count = decoded.len();
        self.load_bytes(memory_reference, &resp.address, decoded);
        Ok(count)
    }

    pub async fn read_from_client(
        &mut self,
        client: &DapClient,
        memory_reference: &str,
        offset: Option<i64>,
        count: u32,
    ) -> Result<usize, DapError> {
        let resp = client.read_memory(memory_reference, offset, count).await?;
        let decoded = resp
            .data
            .as_deref()
            .and_then(|b64| base64_decode(b64).ok())
            .unwrap_or_default();
        let len = decoded.len();
        self.load_bytes(memory_reference, &resp.address, decoded);
        self.read_offset = offset.unwrap_or(0);
        Ok(len)
    }

    pub fn effective_byte(&self, offset: usize) -> Option<u8> {
        if let Some(&dirty) = self.dirty_bytes.get(&offset) {
            Some(dirty)
        } else {
            self.bytes.get(offset).copied()
        }
    }

    pub fn edit_byte(&mut self, offset: usize, value: u8) -> bool {
        if offset >= self.bytes.len() {
            return false;
        }
        self.dirty_bytes.insert(offset, value);
        self.selected_offset = Some(offset);
        true
    }

    /// Commits contiguous dirty byte edits into a [`MemoryViewAction::WriteMemory`] payload.
    pub fn commit_dirty_edits(&mut self) -> Option<MemoryViewAction> {
        let (&first_off, _) = self.dirty_bytes.iter().next()?;
        let (&last_off, _) = self.dirty_bytes.iter().next_back()?;
        let mut slice = Vec::with_capacity(last_off - first_off + 1);
        for off in first_off..=last_off {
            let b = self.effective_byte(off).unwrap_or(0);
            slice.push(b);
            if let Some(slot) = self.bytes.get_mut(off) {
                *slot = b;
            }
        }
        self.dirty_bytes.clear();
        self.pending_high_nibble = None;
        let action = MemoryViewAction::WriteMemory {
            memory_reference: self.memory_reference.clone(),
            offset: self.read_offset.saturating_add(first_off as i64),
            base64_data: base64_encode(&slice),
            bytes: slice,
        };
        self.last_action = Some(action.clone());
        Some(action)
    }

    /// Dispatches committed dirty byte edits directly to a live `DapClient::write_memory`.
    pub async fn commit_to_client(&mut self, client: &DapClient) -> Result<u32, DapError> {
        let Some(MemoryViewAction::WriteMemory {
            memory_reference,
            offset,
            base64_data,
            bytes,
        }) = self.commit_dirty_edits()
        else {
            return Ok(0);
        };
        let resp = client
            .write_memory(&memory_reference, Some(offset), &base64_data, Some(false))
            .await?;
        Ok(resp.bytes_written.unwrap_or(bytes.len() as u32))
    }

    pub fn row_count(&self) -> usize {
        let per = self.bytes_per_row.max(1);
        self.bytes.len().div_ceil(per)
    }

    fn visible_rows(&self, bounds: Rect) -> usize {
        (((bounds.height() - Self::HEADER_HEIGHT).max(0.0) / Self::ROW_HEIGHT).floor() as usize)
            .max(1)
    }
}

impl View for MemoryHexView {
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
        scene.push_finite_quad(Quad::new(bounds).with_background(theme.editor_background));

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
                "MEMORY".to_string(),
                Point::new(header.min_x() + 10.0, header.min_y() + 6.0),
                header,
                theme.sidebar_header_fg,
                font.font_size * 0.85,
            )
            .with_font_metrics(font),
        );

        let addr_rect = Rect::from_xywh(header.min_x() + 76.0, header.min_y() + 4.0, 180.0, 22.0);
        if addr_rect.is_finite_positive() {
            scene.push_finite_quad(
                Quad::new(addr_rect)
                    .with_background(theme.widgets.input_bg)
                    .with_border_edges(
                        if self.address_input_focused {
                            theme.focus_border
                        } else {
                            theme.widgets.input_border
                        },
                        Edges::all(1.0),
                    )
                    .with_corner_radius(2.0),
            );
            let style = TextInputRenderStyle {
                placeholder: "0x00000000",
                font_size: font.font_size * 0.82,
                text_color: theme.widgets.input_fg,
                placeholder_color: theme.chrome.placeholder_fg,
                selection_bg: theme.editor_selection,
                selection_fg: theme.widgets.input_fg,
                caret_color: theme.editor_cursor,
                focused: self.address_input_focused,
                caret_visible: true,
            };
            self.address_input_state.render(
                &self.address_input,
                Rect::from_xywh(
                    addr_rect.min_x() + 4.0,
                    addr_rect.min_y() + 1.0,
                    addr_rect.width() - 8.0,
                    addr_rect.height() - 2.0,
                ),
                font,
                &style,
                scene,
            );
        }

        if !self.dirty_bytes.is_empty() {
            let save_rect = Rect::from_xywh(header.max_x() - 108.0, header.min_y() + 4.0, 98.0, 22.0);
            if save_rect.is_finite_positive() {
                scene.push_finite_quad(
                    Quad::new(save_rect)
                        .with_background(theme.activity_bar_active_border)
                        .with_corner_radius(3.0),
                );
                scene.push_finite_text(
                    GlyphRun::new(
                        format!("Write ({})", self.dirty_bytes.len()),
                        Point::new(save_rect.min_x() + 12.0, save_rect.min_y() + 3.0),
                        save_rect,
                        theme.editor_foreground,
                        font.font_size * 0.8,
                    )
                    .with_font_metrics(font),
                );
            }
        }

        let body_y = bounds.min_y() + Self::HEADER_HEIGHT;
        let body_h = (bounds.height() - Self::HEADER_HEIGHT).max(0.0);
        let body_rect = Rect::from_xywh(bounds.min_x(), body_y, bounds.width(), body_h);
        if !body_rect.is_finite_positive() {
            return;
        }

        scene.push_clip(body_rect);
        let per_row = self.bytes_per_row.max(1);
        let total_rows = self.row_count();
        let vis = self.visible_rows(bounds);
        let start = self.scroll_row.min(total_rows);
        let end = (start + vis + 1).min(total_rows);

        for (vis_idx, row_idx) in (start..end).enumerate() {
            let ry = body_y + vis_idx as f32 * Self::ROW_HEIGHT;
            let row_rect = Rect::from_xywh(bounds.min_x(), ry, bounds.width(), Self::ROW_HEIGHT);
            let row_addr = self.base_address.wrapping_add((row_idx * per_row) as u64);

            let mut hex_part = String::with_capacity(per_row * 3);
            let mut ascii_part = String::with_capacity(per_row);
            for col in 0..per_row {
                let off = row_idx * per_row + col;
                if let Some(b) = self.effective_byte(off) {
                    if self.selected_offset == Some(off) {
                        hex_part.push_str(&format!("[{:02X}]", b));
                    } else if self.dirty_bytes.contains_key(&off) {
                        hex_part.push_str(&format!("*{:02X}", b));
                    } else {
                        hex_part.push_str(&format!("{:02X} ", b));
                    }
                    let ch = if (0x20..=0x7E).contains(&b) {
                        b as char
                    } else {
                        '.'
                    };
                    ascii_part.push(ch);
                } else {
                    hex_part.push_str("   ");
                    ascii_part.push(' ');
                }
            }

            let line = format!("0x{:016X}  {}  |{}|", row_addr, hex_part, ascii_part);
            scene.push_finite_text(
                GlyphRun::new(
                    line,
                    Point::new(bounds.min_x() + 10.0, ry + 2.0),
                    row_rect,
                    theme.editor_foreground,
                    font.font_size * 0.84,
                )
                .with_font_metrics(font),
            );
        }
        scene.pop_clip();
        theme.push_scrollbar(
            scene,
            body_rect,
            total_rows as f32 * Self::ROW_HEIGHT,
            self.scroll_row as f32 * Self::ROW_HEIGHT,
        );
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
                let max_off = self.row_count().saturating_sub(self.visible_rows(bounds));
                let step = (-scroll.delta_y / Self::ROW_HEIGHT).round() as isize;
                self.scroll_row =
                    (self.scroll_row as isize + step).clamp(0, max_off as isize) as usize;
                EventResult::Consumed
            }
            InputEvent::MouseDown(mouse) if mouse.button == MouseButton::Left => {
                if !bounds.contains(mouse.position) {
                    return EventResult::Ignored;
                }
                let addr_rect = Rect::from_xywh(
                    bounds.min_x() + 76.0,
                    bounds.min_y() + 4.0,
                    180.0,
                    22.0,
                );
                if addr_rect.contains(mouse.position) {
                    self.address_input_focused = true;
                    return EventResult::Consumed;
                }
                self.address_input_focused = false;

                let save_rect = Rect::from_xywh(
                    bounds.max_x() - 108.0,
                    bounds.min_y() + 4.0,
                    98.0,
                    22.0,
                );
                if !self.dirty_bytes.is_empty() && save_rect.contains(mouse.position) {
                    self.commit_dirty_edits();
                    return EventResult::Consumed;
                }
                if mouse.position.y >= bounds.min_y() + Self::HEADER_HEIGHT && !self.bytes.is_empty() {
                    let row = self.scroll_row
                        + ((mouse.position.y - bounds.min_y() - Self::HEADER_HEIGHT)
                            / Self::ROW_HEIGHT)
                            .floor()
                            .max(0.0) as usize;
                    let off = (row * self.bytes_per_row.max(1)).min(self.bytes.len() - 1);
                    self.selected_offset = Some(off);
                    self.pending_high_nibble = None;
                }
                EventResult::Consumed
            }
            InputEvent::KeyDown(key) => {
                if self.address_input_focused {
                    if key.key == KeyCode::Enter {
                        self.address_input_focused = false;
                        let target_ref = self.address_input.trim().to_string();
                        if !target_ref.is_empty() {
                            self.last_action = Some(MemoryViewAction::ReadMemory {
                                memory_reference: target_ref,
                                offset: 0,
                                count: self.bytes.len().max(256) as u32,
                            });
                        }
                        return EventResult::Consumed;
                    }
                    let outcome = self.address_input_state.handle_key_down(
                        &mut self.address_input,
                        key,
                        None,
                    );
                    return if outcome.consumed {
                        EventResult::Consumed
                    } else {
                        EventResult::Ignored
                    };
                }

                let Some(sel) = self.selected_offset else {
                    return EventResult::Ignored;
                };
                if self.bytes.is_empty() {
                    self.selected_offset = None;
                    self.pending_high_nibble = None;
                    return EventResult::Ignored;
                }
                let last_idx = self.bytes.len() - 1;
                let sel = sel.min(last_idx);
                let per_row = self.bytes_per_row.max(1);
                match key.key {
                    KeyCode::ArrowRight => {
                        self.selected_offset = Some(sel.saturating_add(1).min(last_idx));
                        self.pending_high_nibble = None;
                        EventResult::Consumed
                    }
                    KeyCode::ArrowLeft => {
                        self.selected_offset = Some(sel.saturating_sub(1));
                        self.pending_high_nibble = None;
                        EventResult::Consumed
                    }
                    KeyCode::ArrowDown => {
                        self.selected_offset = Some(sel.saturating_add(per_row).min(last_idx));
                        self.pending_high_nibble = None;
                        EventResult::Consumed
                    }
                    KeyCode::ArrowUp => {
                        self.selected_offset = Some(sel.saturating_sub(per_row));
                        self.pending_high_nibble = None;
                        EventResult::Consumed
                    }
                    KeyCode::Enter => {
                        self.commit_dirty_edits();
                        EventResult::Consumed
                    }
                    KeyCode::Char(c) if c.is_ascii_hexdigit() && !key.modifiers.ctrl && !key.modifiers.alt => {
                        let nibble = c.to_digit(16).unwrap() as u8;
                        if let Some(hi) = self.pending_high_nibble.take() {
                            let next_val = (hi << 4) | nibble;
                            self.edit_byte(sel, next_val);
                            if sel + 1 < self.bytes.len() {
                                self.selected_offset = Some(sel + 1);
                            }
                        } else {
                            let cur = self.effective_byte(sel).unwrap_or(0);
                            self.edit_byte(sel, (nibble << 4) | (cur & 0x0F));
                            self.pending_high_nibble = Some(nibble);
                        }
                        EventResult::Consumed
                    }
                    _ => EventResult::Ignored,
                }
            }
            _ => EventResult::Ignored,
        }
    }
}
