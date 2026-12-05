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
use std::collections::{BTreeMap, HashMap};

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
}

impl Default for BreakpointsSectionState {
    fn default() -> Self {
        Self::new()
    }
}

impl BreakpointsSectionState {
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
        Some(bp.enabled)
    }

    pub fn remove_source_breakpoint(&mut self, id: u64) -> Option<String> {
        let pos = self.source_breakpoints.iter().position(|b| b.id == id)?;
        let removed = self.source_breakpoints.remove(pos);
        Some(removed.path)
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
        Some(bp.enabled)
    }

    pub fn remove_function_breakpoint(&mut self, id: u64) -> bool {
        let prev = self.function_breakpoints.len();
        self.function_breakpoints.retain(|b| b.id != id);
        self.function_breakpoints.len() != prev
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
        Some(bp.enabled)
    }

    pub fn remove_data_breakpoint(&mut self, id: u64) -> bool {
        let prev = self.data_breakpoints.len();
        self.data_breakpoints.retain(|b| b.id != id);
        self.data_breakpoints.len() != prev
    }

    /// Global toggle: disables/enables all breakpoints without deleting them.
    pub fn toggle_global_enabled(&mut self) -> bool {
        self.global_enabled = !self.global_enabled;
        self.global_enabled
    }

    /// Remove all source, function, and data breakpoints (and uncheck all exception filters).
    pub fn remove_all(&mut self) {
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
                }
            }
            BreakpointEditTarget::Function(id) => {
                if let Some(bp) = self.function_breakpoints.iter_mut().find(|b| b.id == *id) {
                    match editor.field {
                        BreakpointEditField::Condition => bp.condition = val,
                        BreakpointEditField::HitCondition => bp.hit_condition = val,
                        BreakpointEditField::LogMessage => {}
                    }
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
                }
            }
        }
        Some(editor.target)
    }

    pub fn cancel_condition_edit(&mut self) {
        self.condition_editor = None;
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

    /// Push all breakpoint categories (source, function, exception, data) to a live `DapClient`.
    pub async fn sync_all_to_client(&mut self, client: &DapClient) -> Result<(), DapError> {
        let mut by_path: BTreeMap<String, Vec<SourceBreakpoint>> = BTreeMap::new();
        for bp in &self.source_breakpoints {
            let entry = by_path.entry(bp.path.clone()).or_default();
            if self.global_enabled && bp.enabled {
                entry.push(bp.to_dap());
            }
        }
        for (path, bps) in by_path {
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
            }
        }

        let func_bps = self.active_function_breakpoints();
        if !self.function_breakpoints.is_empty() {
            let _ = client.set_function_breakpoints(&func_bps).await;
        }

        let (exc_ids, exc_opts) = self.active_exception_filter_args();
        let _ = client
            .set_exception_breakpoints(&exc_ids, exc_opts, None)
            .await;

        let data_bps = self.active_data_breakpoints();
        if !self.data_breakpoints.is_empty() {
            let _ = client.set_data_breakpoints(&data_bps).await;
        }
        Ok(())
    }
}
