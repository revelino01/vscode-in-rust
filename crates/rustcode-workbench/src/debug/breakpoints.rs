//! Complete Breakpoints management model for the Debug Sidebar.
//!
//! Covers line breakpoints, inline column breakpoints, conditional expressions,
//! hit-count conditions, logpoints (`logMessage`), function breakpoints,
//! exception breakpoint filters (e.g. `all` / `uncaught`), and data breakpoints
//! (`read` / `write` / `readWrite`), with per-item enable/disable checkboxes,
//! inline condition editing via `TextInputState`, and global mute / remove-all controls.

use crate::text_input::TextInputState;
use rustcode_protocols::dap::{
    Capabilities, DapClient, DapError, DataBreakpoint, DataBreakpointAccessType,
    ExceptionBreakpointsFilter, ExceptionFilterOptions, FunctionBreakpoint, SourceBreakpoint,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BreakpointEditField {
    Condition,
    HitCondition,
    LogMessage,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BreakpointEditTarget {
    Source(u64),
    Function(u64),
    Exception(String),
    Data(u64),
}

#[derive(Debug, Clone)]
pub struct BreakpointConditionEditor {
    pub target: BreakpointEditTarget,
    pub field: BreakpointEditField,
    pub text: String,
    pub input_state: TextInputState,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedSourceBreakpoint {
    pub id: u64,
    pub path: String,
    pub line: u32,
    /// Optional 1-based inline column breakpoint offset.
    pub column: Option<u32>,
    pub enabled: bool,
    pub condition: Option<String>,
    pub hit_condition: Option<String>,
    pub log_message: Option<String>,
    pub verified: bool,
    pub message: Option<String>,
}

impl ManagedSourceBreakpoint {
    pub fn is_logpoint(&self) -> bool {
        self.log_message
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
    }

    pub fn is_conditional(&self) -> bool {
        self.condition
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
            || self
                .hit_condition
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
    }

    pub fn to_dap(&self) -> SourceBreakpoint {
        SourceBreakpoint {
            line: self.line,
            column: self.column,
            condition: self.condition.clone(),
            hit_condition: self.hit_condition.clone(),
            log_message: self.log_message.clone(),
        }
    }

    pub fn badge_suffix(&self) -> String {
        let mut parts = Vec::new();
        if let Some(col) = self.column {
            parts.push(format!("col:{col}"));
        }
        if let Some(log) = self.log_message.as_deref().filter(|s| !s.is_empty()) {
            parts.push(format!("log:\"{log}\""));
        }
        if let Some(cond) = self.condition.as_deref().filter(|s| !s.is_empty()) {
            parts.push(format!("if {cond}"));
        }
        if let Some(hit) = self.hit_condition.as_deref().filter(|s| !s.is_empty()) {
            parts.push(format!("hit:{hit}"));
        }
        if parts.is_empty() {
            String::new()
        } else {
            format!(" [{}]", parts.join(", "))
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedFunctionBreakpoint {
    pub id: u64,
    pub name: String,
    pub enabled: bool,
    pub condition: Option<String>,
    pub hit_condition: Option<String>,
    pub verified: bool,
}

impl ManagedFunctionBreakpoint {
    pub fn to_dap(&self) -> FunctionBreakpoint {
        FunctionBreakpoint {
            name: self.name.clone(),
            condition: self.condition.clone(),
            hit_condition: self.hit_condition.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedExceptionFilter {
    pub filter: String,
    pub label: String,
    pub description: Option<String>,
    pub enabled: bool,
    pub supports_condition: bool,
    pub condition: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedDataBreakpoint {
    pub id: u64,
    pub data_id: String,
    pub label: String,
    pub access_type: DataBreakpointAccessType,
    pub enabled: bool,
    pub condition: Option<String>,
    pub hit_condition: Option<String>,
    pub verified: bool,
}

impl ManagedDataBreakpoint {
    pub fn to_dap(&self) -> DataBreakpoint {
        DataBreakpoint {
            data_id: self.data_id.clone(),
            access_type: Some(self.access_type),
            condition: self.condition.clone(),
            hit_condition: self.hit_condition.clone(),
        }
    }

    pub fn access_label(&self) -> &'static str {
        match self.access_type {
            DataBreakpointAccessType::Read => "read",
            DataBreakpointAccessType::Write => "write",
            DataBreakpointAccessType::ReadWrite => "readWrite",
        }
    }
}

#[derive(Debug)]
pub struct BreakpointsSectionState {
    pub source_breakpoints: Vec<ManagedSourceBreakpoint>,
    pub function_breakpoints: Vec<ManagedFunctionBreakpoint>,
    pub exception_filters: Vec<ManagedExceptionFilter>,
    pub data_breakpoints: Vec<ManagedDataBreakpoint>,
    pub global_enabled: bool,
    pub condition_editor: Option<BreakpointConditionEditor>,
    pub adding_function_bp: bool,
    pub function_bp_input: String,
    pub function_bp_input_state: TextInputState,
    next_id: u64,
    dirty_source_paths: HashSet<String>,
    synced_source_paths: HashSet<String>,
    function_bps_dirty_or_synced: bool,
    data_bps_dirty_or_synced: bool,
}

impl Default for BreakpointsSectionState {
    fn default() -> Self {
        Self::new()
    }
}

impl BreakpointsSectionState {
    /// Whether there is a breakpoint, or one is being edited.
    pub fn has_content(&self) -> bool {
        !self.source_breakpoints.is_empty()
            || !self.function_breakpoints.is_empty()
            || !self.data_breakpoints.is_empty()
            || self.condition_editor.is_some()
            || self.adding_function_bp
    }

    pub fn new() -> Self {
        Self {
            source_breakpoints: Vec::new(),
            function_breakpoints: Vec::new(),
            exception_filters: vec![
                ManagedExceptionFilter {
                    filter: "all".to_string(),
                    label: "Caught Exceptions".to_string(),
                    description: Some("Break on all thrown exceptions".to_string()),
                    enabled: false,
                    supports_condition: true,
                    condition: None,
                },
                ManagedExceptionFilter {
                    filter: "uncaught".to_string(),
                    label: "Uncaught Exceptions".to_string(),
                    description: Some("Break on uncaught exceptions".to_string()),
                    enabled: false,
                    supports_condition: true,
                    condition: None,
                },
            ],
            data_breakpoints: Vec::new(),
            global_enabled: true,
            condition_editor: None,
            adding_function_bp: false,
            function_bp_input: String::new(),
            function_bp_input_state: TextInputState::new(),
            next_id: 1,
            dirty_source_paths: HashSet::new(),
            synced_source_paths: HashSet::new(),
            function_bps_dirty_or_synced: false,
            data_bps_dirty_or_synced: false,
        }
    }

    fn alloc_id(&mut self) -> u64 {
        let id = self.next_id.max(1);
        self.next_id = id + 1;
        id
    }

    pub fn add_source_breakpoint(
        &mut self,
        path: impl Into<String>,
        line: u32,
        column: Option<u32>,
    ) -> u64 {
        let path = path.into();
        if let Some(existing) = self
            .source_breakpoints
            .iter()
            .find(|bp| bp.path == path && bp.line == line && bp.column == column)
        {
            return existing.id;
        }
        let id = self.alloc_id();
        self.dirty_source_paths.insert(path.clone());
        self.source_breakpoints.push(ManagedSourceBreakpoint {
            id,
            path,
            line,
            column,
            enabled: true,
            condition: None,
            hit_condition: None,
            log_message: None,
            verified: false,
            message: None,
        });
        id
    }

    pub fn add_logpoint(
        &mut self,
        path: impl Into<String>,
        line: u32,
        log_message: impl Into<String>,
    ) -> u64 {
        let id = self.add_source_breakpoint(path, line, None);
        if let Some(bp) = self.source_breakpoints.iter_mut().find(|b| b.id == id) {
            bp.log_message = Some(log_message.into());
        }
        id
    }

    pub fn add_conditional_breakpoint(
        &mut self,
        path: impl Into<String>,
        line: u32,
        condition: Option<String>,
        hit_condition: Option<String>,
    ) -> u64 {
        let id = self.add_source_breakpoint(path, line, None);
        if let Some(bp) = self.source_breakpoints.iter_mut().find(|b| b.id == id) {
            bp.condition = condition;
            bp.hit_condition = hit_condition;
        }
        id
    }

    pub fn toggle_source_enabled(&mut self, id: u64) -> Option<bool> {
        let bp = self.source_breakpoints.iter_mut().find(|b| b.id == id)?;
        bp.enabled = !bp.enabled;
        let enabled = bp.enabled;
        let path = bp.path.clone();
        self.dirty_source_paths.insert(path);
        Some(enabled)
    }

    pub fn remove_source_breakpoint_entry(&mut self, id: u64) -> Option<ManagedSourceBreakpoint> {
        let pos = self.source_breakpoints.iter().position(|b| b.id == id)?;
        let removed = self.source_breakpoints.remove(pos);
        self.dirty_source_paths.insert(removed.path.clone());
        Some(removed)
    }

    pub fn remove_source_breakpoint(&mut self, id: u64) -> Option<String> {
        self.remove_source_breakpoint_entry(id).map(|b| b.path)
    }

    pub fn add_function_breakpoint(&mut self, name: impl Into<String>) -> Option<u64> {
        let name = name.into().trim().to_string();
        if name.is_empty() {
            return None;
        }
        if let Some(existing) = self.function_breakpoints.iter().find(|b| b.name == name) {
            return Some(existing.id);
        }
        let id = self.alloc_id();
        self.function_bps_dirty_or_synced = true;
        self.function_breakpoints.push(ManagedFunctionBreakpoint {
            id,
            name,
            enabled: true,
            condition: None,
            hit_condition: None,
            verified: false,
        });
        Some(id)
    }

    pub fn toggle_function_enabled(&mut self, id: u64) -> Option<bool> {
        let bp = self.function_breakpoints.iter_mut().find(|b| b.id == id)?;
        bp.enabled = !bp.enabled;
        self.function_bps_dirty_or_synced = true;
        Some(bp.enabled)
    }

    pub fn remove_function_breakpoint(&mut self, id: u64) -> bool {
        let prev = self.function_breakpoints.len();
        self.function_breakpoints.retain(|b| b.id != id);
        let removed = self.function_breakpoints.len() != prev;
        if removed {
            self.function_bps_dirty_or_synced = true;
        }
        removed
    }

    pub fn update_exception_filters_from_capabilities(&mut self, caps: &Capabilities) {
        let Some(filters) = caps.exception_breakpoint_filters.as_ref() else {
            return;
        };
        self.set_exception_filters(filters);
    }

    pub fn set_exception_filters(&mut self, filters: &[ExceptionBreakpointsFilter]) {
        let existing_states: HashMap<String, (bool, Option<String>)> = self
            .exception_filters
            .iter()
            .map(|f| (f.filter.clone(), (f.enabled, f.condition.clone())))
            .collect();

        self.exception_filters = filters
            .iter()
            .map(|f| {
                let (enabled, condition) = existing_states
                    .get(&f.filter)
                    .cloned()
                    .unwrap_or_else(|| (f.default.unwrap_or(false), None));
                ManagedExceptionFilter {
                    filter: f.filter.clone(),
                    label: f.label.clone(),
                    description: f.description.clone(),
                    enabled,
                    supports_condition: f.supports_condition.unwrap_or(false),
                    condition,
                }
            })
            .collect();
    }

    pub fn toggle_exception_filter(&mut self, filter_id: &str) -> Option<bool> {
        let f = self
            .exception_filters
            .iter_mut()
            .find(|f| f.filter == filter_id)?;
        f.enabled = !f.enabled;
        Some(f.enabled)
    }

    pub fn set_exception_filter_condition(
        &mut self,
        filter_id: &str,
        condition: Option<String>,
    ) -> bool {
        let Some(f) = self
            .exception_filters
            .iter_mut()
            .find(|f| f.filter == filter_id)
        else {
            return false;
        };
        f.condition = condition.filter(|s| !s.trim().is_empty());
        true
    }

    pub fn add_data_breakpoint(
        &mut self,
        data_id: impl Into<String>,
        label: impl Into<String>,
        access_type: DataBreakpointAccessType,
    ) -> u64 {
        let data_id = data_id.into();
        if let Some(existing) = self
            .data_breakpoints
            .iter_mut()
            .find(|b| b.data_id == data_id)
        {
            existing.access_type = access_type;
            existing.enabled = true;
            return existing.id;
        }
        let id = self.alloc_id();
        self.data_bps_dirty_or_synced = true;
        self.data_breakpoints.push(ManagedDataBreakpoint {
            id,
            data_id,
            label: label.into(),
            access_type,
            enabled: true,
            condition: None,
            hit_condition: None,
            verified: false,
        });
        id
    }

    pub fn toggle_data_enabled(&mut self, id: u64) -> Option<bool> {
        let bp = self.data_breakpoints.iter_mut().find(|b| b.id == id)?;
        bp.enabled = !bp.enabled;
        self.data_bps_dirty_or_synced = true;
        Some(bp.enabled)
    }

    pub fn remove_data_breakpoint(&mut self, id: u64) -> bool {
        let prev = self.data_breakpoints.len();
        self.data_breakpoints.retain(|b| b.id != id);
        let removed = self.data_breakpoints.len() != prev;
        if removed {
            self.data_bps_dirty_or_synced = true;
        }
        removed
    }

    /// Global toggle: disables/enables all breakpoints without deleting them.
    pub fn toggle_global_enabled(&mut self) -> bool {
        self.global_enabled = !self.global_enabled;
        for bp in &self.source_breakpoints {
            self.dirty_source_paths.insert(bp.path.clone());
        }
        if !self.function_breakpoints.is_empty() {
            self.function_bps_dirty_or_synced = true;
        }
        if !self.data_breakpoints.is_empty() {
            self.data_bps_dirty_or_synced = true;
        }
        self.global_enabled
    }

    /// Remove all source, function, and data breakpoints (and uncheck all exception filters).
    pub fn remove_all(&mut self) {
        for bp in &self.source_breakpoints {
            self.dirty_source_paths.insert(bp.path.clone());
        }
        if !self.function_breakpoints.is_empty() {
            self.function_bps_dirty_or_synced = true;
        }
        if !self.data_breakpoints.is_empty() {
            self.data_bps_dirty_or_synced = true;
        }
        self.source_breakpoints.clear();
        self.function_breakpoints.clear();
        self.data_breakpoints.clear();
        for ef in &mut self.exception_filters {
            ef.enabled = false;
            ef.condition = None;
        }
        self.condition_editor = None;
    }

    /// Open inline condition / hit-count / logpoint editor for the specified breakpoint.
    pub fn start_condition_edit(&mut self, target: BreakpointEditTarget, field: BreakpointEditField) {
        let current = match &target {
            BreakpointEditTarget::Source(id) => self
                .source_breakpoints
                .iter()
                .find(|b| b.id == *id)
                .and_then(|b| match field {
                    BreakpointEditField::Condition => b.condition.clone(),
                    BreakpointEditField::HitCondition => b.hit_condition.clone(),
                    BreakpointEditField::LogMessage => b.log_message.clone(),
                }),
            BreakpointEditTarget::Function(id) => self
                .function_breakpoints
                .iter()
                .find(|b| b.id == *id)
                .and_then(|b| match field {
                    BreakpointEditField::Condition => b.condition.clone(),
                    BreakpointEditField::HitCondition => b.hit_condition.clone(),
                    BreakpointEditField::LogMessage => None,
                }),
            BreakpointEditTarget::Exception(fid) => self
                .exception_filters
                .iter()
                .find(|f| f.filter == *fid)
                .and_then(|f| f.condition.clone()),
            BreakpointEditTarget::Data(id) => self
                .data_breakpoints
                .iter()
                .find(|b| b.id == *id)
                .and_then(|b| match field {
                    BreakpointEditField::Condition => b.condition.clone(),
                    BreakpointEditField::HitCondition => b.hit_condition.clone(),
                    BreakpointEditField::LogMessage => None,
                }),
        }
        .unwrap_or_default();

        let mut input_state = TextInputState::new();
        input_state.select_all(&current);
        self.condition_editor = Some(BreakpointConditionEditor {
            target,
            field,
            text: current,
            input_state,
        });
    }

    pub fn commit_condition_edit(&mut self) -> Option<BreakpointEditTarget> {
        let editor = self.condition_editor.take()?;
        let val = {
            let t = editor.text.trim();
            if t.is_empty() {
                None
            } else {
                Some(t.to_string())
            }
        };
        match &editor.target {
            BreakpointEditTarget::Source(id) => {
                if let Some(bp) = self.source_breakpoints.iter_mut().find(|b| b.id == *id) {
                    match editor.field {
                        BreakpointEditField::Condition => bp.condition = val,
                        BreakpointEditField::HitCondition => bp.hit_condition = val,
                        BreakpointEditField::LogMessage => bp.log_message = val,
                    }
                    let path = bp.path.clone();
                    self.dirty_source_paths.insert(path);
                }
            }
            BreakpointEditTarget::Function(id) => {
                if let Some(bp) = self.function_breakpoints.iter_mut().find(|b| b.id == *id) {
                    match editor.field {
                        BreakpointEditField::Condition => bp.condition = val,
                        BreakpointEditField::HitCondition => bp.hit_condition = val,
                        BreakpointEditField::LogMessage => {}
                    }
                    self.function_bps_dirty_or_synced = true;
                }
            }
            BreakpointEditTarget::Exception(fid) => {
                self.set_exception_filter_condition(fid, val);
            }
            BreakpointEditTarget::Data(id) => {
                if let Some(bp) = self.data_breakpoints.iter_mut().find(|b| b.id == *id) {
                    match editor.field {
                        BreakpointEditField::Condition => bp.condition = val,
                        BreakpointEditField::HitCondition => bp.hit_condition = val,
                        BreakpointEditField::LogMessage => {}
                    }
                    self.data_bps_dirty_or_synced = true;
                }
            }
        }
        Some(editor.target)
    }

    pub fn cancel_condition_edit(&mut self) {
        self.condition_editor = None;
    }

    /// What VS Code keeps per workspace (`debug.breakpoint`, `debug.functionbreakpoint`,
    /// `debug.exceptionbreakpoint`, `debug.breakpointactivated`), as one JSON value.
    ///
    /// `legacy` (`DebugSessionState::breakpoints`) says which line breakpoints exist (the
    /// editor gutter only updates that map); this state adds their enabled flag, condition,
    /// hit count and log message.
    pub fn persisted_snapshot(&self, legacy: &HashMap<String, Vec<SourceBreakpoint>>) -> Value {
        let mut paths: Vec<&String> = legacy.keys().collect();
        paths.sort();
        let mut source = Vec::new();
        for path in paths {
            if path.starts_with("untitled:") {
                continue;
            }
            for sbp in &legacy[path] {
                let managed = self.source_breakpoints.iter().find(|b| {
                    b.path == *path && b.line == sbp.line && b.column == sbp.column
                });
                let pick = |from_state: Option<&Option<String>>, from_map: &Option<String>| {
                    from_state
                        .and_then(|v| v.clone())
                        .or_else(|| from_map.clone())
                };
                source.push(json!({
                    "path": path,
                    "line": sbp.line,
                    "column": sbp.column,
                    "enabled": managed.is_none_or(|m| m.enabled),
                    "condition": pick(managed.map(|m| &m.condition), &sbp.condition),
                    "hitCondition": pick(managed.map(|m| &m.hit_condition), &sbp.hit_condition),
                    "logMessage": pick(managed.map(|m| &m.log_message), &sbp.log_message),
                }));
            }
        }
        let function: Vec<Value> = self
            .function_breakpoints
            .iter()
            .map(|b| {
                json!({
                    "name": b.name,
                    "enabled": b.enabled,
                    "condition": b.condition,
                    "hitCondition": b.hit_condition,
                })
            })
            .collect();
        let exceptions: Vec<Value> = self
            .exception_filters
            .iter()
            .filter(|f| f.enabled)
            .map(|f| json!({ "filter": f.filter, "condition": f.condition }))
            .collect();
        json!({
            "source": source,
            "function": function,
            "exceptions": exceptions,
            "activated": self.global_enabled,
        })
    }

    /// Replace all line and function breakpoints with a [`Self::persisted_snapshot`], and
    /// return the matching `DebugSessionState::breakpoints` map.
    pub fn restore_persisted(&mut self, snapshot: &Value) -> HashMap<String, Vec<SourceBreakpoint>> {
        let text = |v: &Value, k: &str| {
            v.get(k)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        };
        for bp in std::mem::take(&mut self.source_breakpoints) {
            self.dirty_source_paths.insert(bp.path);
        }
        self.function_breakpoints.clear();
        self.function_bps_dirty_or_synced = true;
        let mut legacy: HashMap<String, Vec<SourceBreakpoint>> = HashMap::new();
        for item in snapshot
            .get("source")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let (Some(path), Some(line)) = (
                item.get("path").and_then(Value::as_str),
                item.get("line").and_then(Value::as_u64),
            ) else {
                continue;
            };
            let line = line as u32;
            let column = item.get("column").and_then(Value::as_u64).map(|c| c as u32);
            let sbp = SourceBreakpoint {
                line,
                column,
                condition: text(item, "condition"),
                hit_condition: text(item, "hitCondition"),
                log_message: text(item, "logMessage"),
            };
            let id = self.add_source_breakpoint(path, line, column);
            if let Some(m) = self.source_breakpoints.iter_mut().find(|b| b.id == id) {
                m.enabled = item.get("enabled").and_then(Value::as_bool).unwrap_or(true);
                m.condition = sbp.condition.clone();
                m.hit_condition = sbp.hit_condition.clone();
                m.log_message = sbp.log_message.clone();
            }
            let list = legacy.entry(path.to_string()).or_default();
            if !list.iter().any(|b| b.line == line && b.column == column) {
                list.push(sbp);
            }
        }
        for item in snapshot
            .get("function")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let Some(name) = item.get("name").and_then(Value::as_str) else {
                continue;
            };
            if let Some(id) = self.add_function_breakpoint(name) {
                if let Some(b) = self.function_breakpoints.iter_mut().find(|b| b.id == id) {
                    b.enabled = item.get("enabled").and_then(Value::as_bool).unwrap_or(true);
                    b.condition = text(item, "condition");
                    b.hit_condition = text(item, "hitCondition");
                }
            }
        }
        if let Some(enabled) = snapshot.get("exceptions").and_then(Value::as_array) {
            for f in &mut self.exception_filters {
                let saved = enabled
                    .iter()
                    .find(|e| e.get("filter").and_then(Value::as_str) == Some(f.filter.as_str()));
                f.enabled = saved.is_some();
                if let Some(saved) = saved {
                    f.condition = text(saved, "condition");
                }
            }
        }
        self.global_enabled = snapshot
            .get("activated")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        legacy
    }

    /// Synchronize legacy `DebugSessionState::breakpoints` map into `source_breakpoints`
    /// without losing enabled/condition state for existing entries.
    pub fn sync_from_legacy_map(&mut self, legacy: &HashMap<String, Vec<SourceBreakpoint>>) {
        for (path, bps) in legacy {
            for sbp in bps {
                if let Some(existing) = self.source_breakpoints.iter_mut().find(|b| {
                    b.path == *path && b.line == sbp.line && b.column == sbp.column
                }) {
                    if sbp.condition.is_some() {
                        existing.condition = sbp.condition.clone();
                    }
                    if sbp.hit_condition.is_some() {
                        existing.hit_condition = sbp.hit_condition.clone();
                    }
                    if sbp.log_message.is_some() {
                        existing.log_message = sbp.log_message.clone();
                    }
                } else {
                    let id = self.alloc_id();
                    self.source_breakpoints.push(ManagedSourceBreakpoint {
                        id,
                        path: path.clone(),
                        line: sbp.line,
                        column: sbp.column,
                        enabled: true,
                        condition: sbp.condition.clone(),
                        hit_condition: sbp.hit_condition.clone(),
                        log_message: sbp.log_message.clone(),
                        verified: false,
                        message: None,
                    });
                }
            }
        }
    }

    /// Build active DAP `SourceBreakpoint`s for `path` (empty when globally muted).
    pub fn active_source_breakpoints_for(&self, path: &str) -> Vec<SourceBreakpoint> {
        if !self.global_enabled {
            return Vec::new();
        }
        self.source_breakpoints
            .iter()
            .filter(|b| b.path == path && b.enabled)
            .map(ManagedSourceBreakpoint::to_dap)
            .collect()
    }

    /// Build active DAP `FunctionBreakpoint`s.
    pub fn active_function_breakpoints(&self) -> Vec<FunctionBreakpoint> {
        if !self.global_enabled {
            return Vec::new();
        }
        self.function_breakpoints
            .iter()
            .filter(|b| b.enabled)
            .map(ManagedFunctionBreakpoint::to_dap)
            .collect()
    }

    /// Build active DAP exception filter IDs + optional `ExceptionFilterOptions`.
    pub fn active_exception_filter_args(&self) -> (Vec<String>, Option<Vec<ExceptionFilterOptions>>) {
        if !self.global_enabled {
            return (Vec::new(), None);
        }
        let mut ids = Vec::new();
        let mut opts = Vec::new();
        for f in &self.exception_filters {
            if f.enabled {
                ids.push(f.filter.clone());
                if f.condition.is_some() {
                    opts.push(ExceptionFilterOptions {
                        filter_id: f.filter.clone(),
                        condition: f.condition.clone(),
                        mode: None,
                    });
                }
            }
        }
        let filter_options = (!opts.is_empty()).then_some(opts);
        (ids, filter_options)
    }

    /// Build active DAP `DataBreakpoint`s.
    pub fn active_data_breakpoints(&self) -> Vec<DataBreakpoint> {
        if !self.global_enabled {
            return Vec::new();
        }
        self.data_breakpoints
            .iter()
            .filter(|b| b.enabled)
            .map(ManagedDataBreakpoint::to_dap)
            .collect()
    }

    /// Reconcile a single file path's entries in `source_breakpoints` against the legacy map
    /// (adding newly toggled-on lines and removing lines removed via editor gutter clicks while
    /// preserving per-breakpoint enabled/condition/hit-count/logpoint metadata on remaining lines).
    pub fn sync_path_from_legacy_map(
        &mut self,
        path: &str,
        legacy: &HashMap<String, Vec<SourceBreakpoint>>,
    ) {
        let desired = legacy.get(path).map(Vec::as_slice).unwrap_or(&[]);
        let before_len = self.source_breakpoints.len();
        self.source_breakpoints.retain(|b| {
            b.path != path
                || desired
                    .iter()
                    .any(|s| s.line == b.line && s.column == b.column)
        });
        if self.source_breakpoints.len() != before_len {
            self.dirty_source_paths.insert(path.to_string());
        }
        for sbp in desired {
            if let Some(existing) = self
                .source_breakpoints
                .iter_mut()
                .find(|b| b.path == path && b.line == sbp.line && b.column == sbp.column)
            {
                if sbp.condition.is_some() {
                    existing.condition = sbp.condition.clone();
                }
                if sbp.hit_condition.is_some() {
                    existing.hit_condition = sbp.hit_condition.clone();
                }
                if sbp.log_message.is_some() {
                    existing.log_message = sbp.log_message.clone();
                }
            } else {
                let id = self.alloc_id();
                self.dirty_source_paths.insert(path.to_string());
                self.source_breakpoints.push(ManagedSourceBreakpoint {
                    id,
                    path: path.to_string(),
                    line: sbp.line,
                    column: sbp.column,
                    enabled: true,
                    condition: sbp.condition.clone(),
                    hit_condition: sbp.hit_condition.clone(),
                    log_message: sbp.log_message.clone(),
                    verified: false,
                    message: None,
                });
            }
        }
    }

    pub fn mark_source_path_synced(&mut self, path: &str, sent_empty: bool) {
        self.dirty_source_paths.remove(path);
        let has_remaining = self.source_breakpoints.iter().any(|b| b.path == path);
        if sent_empty && !has_remaining {
            self.synced_source_paths.remove(path);
        } else {
            self.synced_source_paths.insert(path.to_string());
        }
    }

    pub fn mark_function_breakpoints_synced(&mut self, sent_empty: bool) {
        self.function_bps_dirty_or_synced = !sent_empty || !self.function_breakpoints.is_empty();
    }

    pub fn mark_data_breakpoints_synced(&mut self, sent_empty: bool) {
        self.data_bps_dirty_or_synced = !sent_empty || !self.data_breakpoints.is_empty();
    }

    /// Push all breakpoint categories (source, function, exception, data) to a live `DapClient`.
    /// Sends empty `&[]` lists for any source path, function, or data breakpoint category that
    /// was previously synced or had breakpoints removed/cleared so stale breakpoints never linger.
    pub async fn sync_all_to_client(&mut self, client: &DapClient) -> Result<(), DapError> {
        let mut by_path: BTreeMap<String, Vec<SourceBreakpoint>> = BTreeMap::new();
        for p in self
            .dirty_source_paths
            .iter()
            .chain(self.synced_source_paths.iter())
        {
            by_path.entry(p.clone()).or_default();
        }
        for bp in &self.source_breakpoints {
            let entry = by_path.entry(bp.path.clone()).or_default();
            if self.global_enabled && bp.enabled {
                entry.push(bp.to_dap());
            }
        }
        for (path, bps) in by_path {
            let sent_empty = bps.is_empty();
            if let Ok(verified_list) = client.set_breakpoints(&path, &bps).await {
                for v in verified_list {
                    if let Some(line) = v.line {
                        if let Some(m) = self
                            .source_breakpoints
                            .iter_mut()
                            .find(|b| b.path == path && b.line == line)
                        {
                            m.verified = v.verified;
                            m.message = v.message;
                        }
                    }
                }
                self.mark_source_path_synced(&path, sent_empty);
            }
        }

        let func_bps = self.active_function_breakpoints();
        if !self.function_breakpoints.is_empty() || self.function_bps_dirty_or_synced {
            let sent_empty = func_bps.is_empty();
            if client.set_function_breakpoints(&func_bps).await.is_ok() {
                self.mark_function_breakpoints_synced(sent_empty);
            }
        }

        let (exc_ids, exc_opts) = self.active_exception_filter_args();
        let _ = client
            .set_exception_breakpoints(&exc_ids, exc_opts, None)
            .await;

        let data_bps = self.active_data_breakpoints();
        if !self.data_breakpoints.is_empty() || self.data_bps_dirty_or_synced {
            let sent_empty = data_bps.is_empty();
            if client.set_data_breakpoints(&data_bps).await.is_ok() {
                self.mark_data_breakpoints_synced(sent_empty);
            }
        }
        Ok(())
    }
}
