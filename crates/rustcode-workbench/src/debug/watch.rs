//! Watch expressions section state for the Debug Sidebar.
//!
//! Supports adding/editing/removing watch expressions via `TextInputState`,
//! automatic evaluation on stop/step, expandable structured child variables via
//! `variablesReference`, and copying evaluated values.

use crate::text_input::TextInputState;
use rustcode_platform::os_ux::ClipboardBackend;
use rustcode_protocols::dap::{DapClient, DapError, EvaluateResponseBody, Variable};
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchExpression {
    pub id: u64,
    pub expression: String,
    pub value: Option<String>,
    pub type_name: Option<String>,
    pub variables_reference: u32,
    pub error: Option<String>,
    pub expanded: bool,
}

impl WatchExpression {
    pub fn display_value(&self) -> String {
        if let Some(err) = &self.error {
            format!("<error: {err}>")
        } else if let Some(val) = &self.value {
            match &self.type_name {
                Some(ty) if !ty.is_empty() => format!("{val} ({ty})"),
                _ => val.clone(),
            }
        } else {
            "<not available>".to_string()
        }
    }
}

#[derive(Debug, Default)]
pub struct WatchSectionState {
    pub expressions: Vec<WatchExpression>,
    pub collapsed: bool,
    pub add_input_active: bool,
    pub add_input_text: String,
    pub add_input_state: TextInputState,
    pub editing_id: Option<u64>,
    pub edit_input_text: String,
    pub edit_input_state: TextInputState,
    pub children_cache: HashMap<u32, Vec<Variable>>,
    pub expanded_refs: HashSet<u32>,
    next_id: u64,
}

impl WatchSectionState {
    /// Whether there is a watch expression, or one is being added.
    pub fn has_content(&self) -> bool {
        !self.expressions.is_empty() || self.add_input_active
    }

    pub fn new() -> Self {
        Self {
            next_id: 1,
            ..Self::default()
        }
    }

    pub fn add_expression(&mut self, expression: impl Into<String>) -> Option<u64> {
        let trimmed = expression.into().trim().to_string();
        if trimmed.is_empty() {
            return None;
        }
        let id = if self.next_id == 0 { 1 } else { self.next_id };
        self.next_id = id + 1;
        self.expressions.push(WatchExpression {
            id,
            expression: trimmed,
            value: None,
            type_name: None,
            variables_reference: 0,
            error: None,
            expanded: false,
        });
        Some(id)
    }

    pub fn remove_expression(&mut self, id: u64) -> bool {
        let prev = self.expressions.len();
        self.expressions.retain(|w| w.id != id);
        if self.editing_id == Some(id) {
            self.editing_id = None;
            self.edit_input_text.clear();
        }
        self.expressions.len() != prev
    }

    pub fn clear_all(&mut self) {
        self.expressions.clear();
        self.children_cache.clear();
        self.expanded_refs.clear();
        self.editing_id = None;
        self.edit_input_text.clear();
    }

    pub fn start_add(&mut self) {
        self.collapsed = false;
        self.add_input_active = true;
        self.add_input_text.clear();
        self.add_input_state.reset_to_end("");
        self.editing_id = None;
    }

    pub fn commit_add(&mut self) -> Option<u64> {
        self.add_input_active = false;
        let text = std::mem::take(&mut self.add_input_text);
        self.add_input_state.reset_to_end("");
        self.add_expression(text)
    }

    pub fn cancel_add(&mut self) {
        self.add_input_active = false;
        self.add_input_text.clear();
        self.add_input_state.reset_to_end("");
    }

    pub fn start_edit(&mut self, id: u64) -> bool {
        let Some(expr) = self
            .expressions
            .iter()
            .find(|w| w.id == id)
            .map(|w| w.expression.clone())
        else {
            return false;
        };
        self.editing_id = Some(id);
        self.edit_input_text = expr;
        self.edit_input_state.select_all(&self.edit_input_text);
        self.add_input_active = false;
        true
    }

    pub fn commit_edit(&mut self) -> Option<u64> {
        let id = self.editing_id.take()?;
        let new_expr = std::mem::take(&mut self.edit_input_text).trim().to_string();
        self.edit_input_state.reset_to_end("");
        if new_expr.is_empty() {
            self.remove_expression(id);
            return None;
        }
        if let Some(w) = self.expressions.iter_mut().find(|w| w.id == id) {
            w.expression = new_expr;
            w.value = None;
            w.type_name = None;
            w.variables_reference = 0;
            w.error = None;
            w.expanded = false;
            return Some(id);
        }
        None
    }

    pub fn cancel_edit(&mut self) {
        self.editing_id = None;
        self.edit_input_text.clear();
        self.edit_input_state.reset_to_end("");
    }

    pub fn apply_evaluation(&mut self, id: u64, body: EvaluateResponseBody) {
        if let Some(w) = self.expressions.iter_mut().find(|w| w.id == id) {
            w.value = Some(body.result);
            w.type_name = body.type_name;
            w.variables_reference = body.variables_reference;
            w.error = None;
        }
    }

    pub fn apply_error(&mut self, id: u64, error: impl Into<String>) {
        if let Some(w) = self.expressions.iter_mut().find(|w| w.id == id) {
            w.value = None;
            w.type_name = None;
            w.variables_reference = 0;
            w.error = Some(error.into());
            w.expanded = false;
        }
    }

    pub fn apply_children(&mut self, variables_reference: u32, children: Vec<Variable>) {
        self.children_cache.insert(variables_reference, children);
    }

    /// Toggle expansion of a watch expression; returns `Some(variables_reference)` if children
    /// need to be fetched lazily from the DAP adapter.
    pub fn toggle_watch_expand(&mut self, id: u64) -> Option<u32> {
        let w = self.expressions.iter_mut().find(|w| w.id == id)?;
        if w.variables_reference == 0 {
            return None;
        }
        w.expanded = !w.expanded;
        if w.expanded && !self.children_cache.contains_key(&w.variables_reference) {
            Some(w.variables_reference)
        } else {
            None
        }
    }

    /// Toggle expansion of a nested child variable reference under a watch expression.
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
                Some(variables_reference)
            } else {
                None
            }
        }
    }

    pub fn copy_value(
        &self,
        id: u64,
        clipboard: Option<&dyn ClipboardBackend>,
    ) -> Option<String> {
        let w = self.expressions.iter().find(|w| w.id == id)?;
        let val = w.value.clone().or_else(|| w.error.clone())?;
        if let Some(cb) = clipboard {
            let _ = cb.write_text(&val);
        }
        Some(val)
    }

    /// Invalidate cached evaluations when resuming or terminating a session.
    pub fn clear_cached_values(&mut self) {
        for w in &mut self.expressions {
            w.value = None;
            w.type_name = None;
            w.variables_reference = 0;
            w.error = None;
            w.expanded = false;
        }
        self.children_cache.clear();
        self.expanded_refs.clear();
    }

    /// Evaluate every watch expression against `client` in `frame_id` (typically called on stop/step).
    pub async fn evaluate_all(
        &mut self,
        client: &DapClient,
        frame_id: Option<u32>,
    ) -> Result<(), DapError> {
        self.children_cache.clear();
        let pairs: Vec<(u64, String)> = self
            .expressions
            .iter()
            .map(|w| (w.id, w.expression.clone()))
            .collect();
        for (id, expr) in pairs {
            match client.evaluate(&expr, frame_id).await {
                Ok(body) => {
                    let var_ref = body.variables_reference;
                    self.apply_evaluation(id, body);
                    let is_expanded = self
                        .expressions
                        .iter()
                        .find(|w| w.id == id)
                        .is_some_and(|w| w.expanded);
                    if is_expanded && var_ref > 0 {
                        if let Ok(children) = client.variables(var_ref).await {
                            self.apply_children(var_ref, children);
                        }
                    }
                }
                Err(err) => {
                    self.apply_error(id, err.to_string());
                }
            }
        }
        Ok(())
    }
}
