//! Extension Host Terminal Management (`vscode.window.createTerminal`).

use crate::env::ExtHostEnvVarManager;
use crate::rpc::RpcBridge;
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ExtTerminalState {
    pub id: String,
    pub name: String,
    pub shell_path: Option<String>,
    pub shell_args: Vec<String>,
    pub cwd: Option<String>,
    pub sent_texts: Vec<String>,
    pub is_visible: bool,
    pub preserve_focus: bool,
    pub is_disposed: bool,
    #[serde(default)]
    pub rows: Option<u16>,
    #[serde(default)]
    pub cols: Option<u16>,
    #[serde(default)]
    pub exit_code: Option<i32>,
    #[serde(default)]
    pub has_exited: bool,
    #[serde(default)]
    pub shell_integration: Option<ExtTerminalShellIntegrationInfo>,
    #[serde(default)]
    pub is_extension_terminal: bool,
    #[serde(default)]
    pub process_id: Option<u32>,
    #[serde(default)]
    pub pty_output: Vec<String>,
    /// Per-terminal `TerminalOptions.env` overrides (`None` unsets an inherited variable).
    #[serde(default)]
    pub env: HashMap<String, Option<String>>,
    /// VS Code `TerminalOptions.strictEnv` — do not inherit host env or extension env collections.
    #[serde(default)]
    pub strict_env: bool,
    #[serde(default)]
    pub hide_from_user: bool,
    #[serde(default)]
    pub icon_path: Option<String>,
    #[serde(default)]
    pub color: Option<String>,
    /// Requested hosting location (`"panel"` or `"editor"`).
    #[serde(default)]
    pub location: Option<String>,
    #[serde(default)]
    pub is_transient: bool,
    /// Snapshot of [`ExtHostEnvVarManager::revision`] when this terminal was spawned/reconciled.
    #[serde(default)]
    pub env_collection_revision: u64,
}

/// Summary describing why an existing terminal's environment is stale relative to active
/// extension `EnvironmentVariableCollection` mutations (used for stale-env relaunch badges).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ExtTerminalStaleEnvInfo {
    pub terminal_id: String,
    pub spawn_revision: u64,
    pub current_revision: u64,
    pub affected_extensions: Vec<String>,
    pub affected_variables: Vec<String>,
    pub descriptions: Vec<String>,
    pub tooltip: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub struct ExtTerminalShellExecutionRecord {
    pub command_line: String,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub exit_code: Option<i32>,
    #[serde(default)]
    pub output: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub struct ExtTerminalShellIntegrationInfo {
    pub active: bool,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub executions: Vec<ExtTerminalShellExecutionRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum ExtTerminalLifecycleEvent {
    Resized {
        id: String,
        rows: u16,
        cols: u16,
    },
    Exited {
        id: String,
        exit_code: Option<i32>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum ExtTerminalEvent {
    Created {
        id: String,
        name: String,
        shell_path: Option<String>,
        shell_args: Vec<String>,
        cwd: Option<String>,
    },
    Shown {
        id: String,
        preserve_focus: bool,
    },
    TextSent {
        id: String,
        text: String,
        add_new_line: bool,
    },
    Disposed {
        id: String,
    },
    ShellIntegrationActivated {
        id: String,
        cwd: Option<String>,
    },
    ShellExecutionStarted {
        id: String,
        command_line: String,
        cwd: Option<String>,
    },
    ShellExecutionEnded {
        id: String,
        command_line: String,
        exit_code: Option<i32>,
    },
}

/// Extension Pseudoterminal and visibility/rename events (`M2.3`), separated from
/// `ExtTerminalEvent` to preserve exhaustive-match backwards compatibility for downstream callers.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum ExtTerminalPtyEvent {
    Hidden {
        id: String,
    },
    PtyOutput {
        id: String,
        data: String,
    },
    PtyClosed {
        id: String,
        exit_code: Option<i32>,
    },
    PtyDimensionsOverridden {
        id: String,
        rows: u16,
        cols: u16,
    },
    Renamed {
        id: String,
        name: String,
    },
}

pub type TerminalEventListener = Arc<dyn Fn(&ExtTerminalEvent) + Send + Sync>;
pub type TerminalLifecycleListener = Arc<dyn Fn(&ExtTerminalLifecycleEvent) + Send + Sync>;
pub type TerminalPtyEventListener = Arc<dyn Fn(&ExtTerminalPtyEvent) + Send + Sync>;

#[derive(Clone, Default)]
pub struct ExtHostTerminalManager {
    terminals: Arc<RwLock<HashMap<String, ExtTerminalState>>>,
    order: Arc<RwLock<Vec<String>>>,
    listeners: Arc<RwLock<Vec<TerminalEventListener>>>,
    pending_events: Arc<RwLock<Vec<ExtTerminalEvent>>>,
    lifecycle_listeners: Arc<RwLock<Vec<TerminalLifecycleListener>>>,
    pending_lifecycle_events: Arc<RwLock<Vec<ExtTerminalLifecycleEvent>>>,
    pty_listeners: Arc<RwLock<Vec<TerminalPtyEventListener>>>,
    pending_pty_events: Arc<RwLock<Vec<ExtTerminalPtyEvent>>>,
    revision: Arc<AtomicU64>,
}

impl ExtHostTerminalManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn revision(&self) -> u64 {
        self.revision.load(Ordering::SeqCst)
    }

    pub fn take_pending_events(&self) -> Vec<ExtTerminalEvent> {
        std::mem::take(&mut *self.pending_events.write())
    }

    pub fn take_pending_lifecycle_events(&self) -> Vec<ExtTerminalLifecycleEvent> {
        std::mem::take(&mut *self.pending_lifecycle_events.write())
    }

    pub fn take_pending_pty_events(&self) -> Vec<ExtTerminalPtyEvent> {
        std::mem::take(&mut *self.pending_pty_events.write())
    }

    pub fn on_pty_event<F>(&self, listener: F)
    where
        F: Fn(&ExtTerminalPtyEvent) + Send + Sync + 'static,
    {
        self.pty_listeners.write().push(Arc::new(listener));
    }

    fn emit_pty(&self, event: ExtTerminalPtyEvent) {
        self.revision.fetch_add(1, Ordering::SeqCst);
        self.pending_pty_events.write().push(event.clone());
        let listeners = self.pty_listeners.read().clone();
        for listener in listeners {
            listener(&event);
        }
    }

    pub fn on_terminal_event<F>(&self, listener: F)
    where
        F: Fn(&ExtTerminalEvent) + Send + Sync + 'static,
    {
        self.listeners.write().push(Arc::new(listener));
    }

    pub fn on_lifecycle_event<F>(&self, listener: F)
    where
        F: Fn(&ExtTerminalLifecycleEvent) + Send + Sync + 'static,
    {
        self.lifecycle_listeners.write().push(Arc::new(listener));
    }

    fn emit(&self, event: ExtTerminalEvent) {
        self.revision.fetch_add(1, Ordering::SeqCst);
        self.pending_events.write().push(event.clone());
        let listeners = self.listeners.read().clone();
        for listener in listeners {
            listener(&event);
        }
    }

    fn emit_lifecycle(&self, event: ExtTerminalLifecycleEvent) {
        self.revision.fetch_add(1, Ordering::SeqCst);
        self.pending_lifecycle_events.write().push(event.clone());
        let listeners = self.lifecycle_listeners.read().clone();
        for listener in listeners {
            listener(&event);
        }
    }

    pub fn create_terminal(
        &self,
        id: impl Into<String>,
        name: impl Into<String>,
        shell_path: Option<String>,
        shell_args: Vec<String>,
        cwd: Option<String>,
    ) -> ExtTerminalState {
        let id = id.into();
        let name = name.into();
        let state = ExtTerminalState {
            id: id.clone(),
            name: name.clone(),
            shell_path: shell_path.clone(),
            shell_args: shell_args.clone(),
            cwd: cwd.clone(),
            sent_texts: Vec::new(),
            is_visible: false,
            preserve_focus: false,
            is_disposed: false,
            rows: None,
            cols: None,
            exit_code: None,
            has_exited: false,
            shell_integration: None,
            is_extension_terminal: false,
            process_id: None,
            pty_output: Vec::new(),
            env: HashMap::new(),
            strict_env: false,
            hide_from_user: false,
            icon_path: None,
            color: None,
            location: None,
            is_transient: false,
            env_collection_revision: 0,
        };

        {
            let mut terminals = self.terminals.write();
            let mut order = self.order.write();
            if !terminals.contains_key(&id) {
                order.push(id.clone());
            }
            terminals.insert(id.clone(), state.clone());
        }

        self.emit(ExtTerminalEvent::Created {
            id,
            name,
            shell_path,
            shell_args,
            cwd,
        });

        state
    }

    pub fn show_terminal(&self, id: &str, preserve_focus: bool) -> Result<(), String> {
        {
            let mut terminals = self.terminals.write();
            let term = terminals
                .get_mut(id)
                .ok_or_else(|| format!("Terminal '{}' not found", id))?;
            if term.is_disposed {
                return Err(format!("Terminal '{}' is disposed", id));
            }
            term.is_visible = true;
            term.preserve_focus = preserve_focus;
        }

        self.emit(ExtTerminalEvent::Shown {
            id: id.to_string(),
            preserve_focus,
        });
        Ok(())
    }

    pub fn hide_terminal(&self, id: &str) -> Result<(), String> {
        {
            let mut terminals = self.terminals.write();
            let term = terminals
                .get_mut(id)
                .ok_or_else(|| format!("Terminal '{}' not found", id))?;
            if term.is_disposed {
                return Err(format!("Terminal '{}' is disposed", id));
            }
            term.is_visible = false;
        }
        self.emit_pty(ExtTerminalPtyEvent::Hidden { id: id.to_string() });
        Ok(())
    }

    pub fn set_terminal_process_id(&self, id: &str, pid: Option<u32>) -> bool {
        if let Some(term) = self.terminals.write().get_mut(id) {
            term.process_id = pid;
            self.revision.fetch_add(1, Ordering::SeqCst);
            true
        } else {
            false
        }
    }

    pub fn get_terminal_process_id(&self, id: &str) -> Option<u32> {
        self.terminals.read().get(id).and_then(|t| t.process_id)
    }

    pub fn write_pty_output(&self, id: &str, data: &str) -> Result<(), String> {
        {
            let mut terminals = self.terminals.write();
            let term = terminals
                .get_mut(id)
                .ok_or_else(|| format!("Terminal '{}' not found", id))?;
            term.pty_output.push(data.to_string());
        }
        self.emit_pty(ExtTerminalPtyEvent::PtyOutput {
            id: id.to_string(),
            data: data.to_string(),
        });
        Ok(())
    }

    pub fn rename_terminal(&self, id: &str, name: &str) -> Result<(), String> {
        {
            let mut terminals = self.terminals.write();
            let term = terminals
                .get_mut(id)
                .ok_or_else(|| format!("Terminal '{}' not found", id))?;
            term.name = name.to_string();
        }
        self.emit_pty(ExtTerminalPtyEvent::Renamed {
            id: id.to_string(),
            name: name.to_string(),
        });
        Ok(())
    }

    /// Invoke JS `window.ptyOpen` on an extension Pseudoterminal.
    pub async fn request_pty_open(
        &self,
        rpc: &RpcBridge,
        id: &str,
        rows: u16,
        cols: u16,
        timeout: Duration,
    ) -> Result<Value, String> {
        rpc.request(
            "window.ptyOpen",
            json!({
                "id": id,
                "initialDimensions": { "rows": rows, "columns": cols },
            }),
            timeout,
        )
        .await
    }

    /// Invoke JS `window.ptyClose` on an extension Pseudoterminal.
    pub async fn request_pty_close(
        &self,
        rpc: &RpcBridge,
        id: &str,
        timeout: Duration,
    ) -> Result<Value, String> {
        rpc.request("window.ptyClose", json!({ "id": id }), timeout)
            .await
    }

    /// Forward user input to a JS Pseudoterminal via `window.ptyHandleInput`.
    pub async fn request_pty_handle_input(
        &self,
        rpc: &RpcBridge,
        id: &str,
        data: &str,
        timeout: Duration,
    ) -> Result<Value, String> {
        rpc.request(
            "window.ptyHandleInput",
            json!({ "id": id, "data": data }),
            timeout,
        )
        .await
    }

    /// Notify a JS Pseudoterminal of terminal dimension changes via `window.ptySetDimensions`.
    pub async fn request_pty_set_dimensions(
        &self,
        rpc: &RpcBridge,
        id: &str,
        rows: u16,
        cols: u16,
        timeout: Duration,
    ) -> Result<Value, String> {
        rpc.request(
            "window.ptySetDimensions",
            json!({
                "id": id,
                "dimensions": { "rows": rows, "columns": cols },
            }),
            timeout,
        )
        .await
    }

    pub fn notify_did_open_terminal(&self, rpc: &RpcBridge, id: &str, name: &str) {
        rpc.notify(
            "window.onDidOpenTerminal",
            json!({ "id": id, "name": name }),
        );
    }

    pub fn notify_did_close_terminal(
        &self,
        rpc: &RpcBridge,
        id: &str,
        exit_code: Option<i32>,
    ) {
        rpc.notify(
            "window.onDidCloseTerminal",
            json!({
                "id": id,
                "exitStatus": exit_code.map(|code| json!({ "code": code, "reason": 0 })),
            }),
        );
    }

    pub fn notify_did_change_active_terminal(&self, rpc: &RpcBridge, id: Option<&str>) {
        rpc.notify(
            "window.onDidChangeActiveTerminal",
            json!({ "id": id }),
        );
    }

    pub fn notify_did_change_terminal_state(
        &self,
        rpc: &RpcBridge,
        id: &str,
        is_interacted_with: bool,
    ) {
        rpc.notify(
            "window.onDidChangeTerminalState",
            json!({ "id": id, "state": { "isInteractedWith": is_interacted_with } }),
        );
    }

    pub fn notify_did_write_terminal_data(&self, rpc: &RpcBridge, id: &str, data: &str) {
        rpc.notify(
            "window.onDidWriteTerminalData",
            json!({ "id": id, "data": data }),
        );
    }

    pub fn notify_did_change_terminal_shell_integration(
        &self,
        rpc: &RpcBridge,
        id: &str,
        cwd: Option<&str>,
    ) {
        rpc.notify(
            "window.onDidChangeTerminalShellIntegration",
            json!({
                "terminalId": id,
                "shellIntegration": { "cwd": cwd },
            }),
        );
    }

    pub fn notify_did_start_terminal_shell_execution(
        &self,
        rpc: &RpcBridge,
        id: &str,
        command_line: &str,
        cwd: Option<&str>,
    ) {
        rpc.notify(
            "window.onDidStartTerminalShellExecution",
            json!({
                "terminalId": id,
                "execution": { "commandLine": { "value": command_line }, "cwd": cwd },
            }),
        );
    }

    pub fn notify_did_end_terminal_shell_execution(
        &self,
        rpc: &RpcBridge,
        id: &str,
        command_line: &str,
        exit_code: Option<i32>,
    ) {
        rpc.notify(
            "window.onDidEndTerminalShellExecution",
            json!({
                "terminalId": id,
                "execution": { "commandLine": { "value": command_line } },
                "exitCode": exit_code,
            }),
        );
    }

    /// Update the recorded `ExtHostEnvVarManager` revision for `id` (call at spawn or relaunch).
    pub fn mark_env_synced(&self, id: &str, revision: u64) -> bool {
        if let Some(term) = self.terminals.write().get_mut(id) {
            term.env_collection_revision = revision;
            self.revision.fetch_add(1, Ordering::SeqCst);
            true
        } else {
            false
        }
    }

    /// Update icon/color/location appearance fields for `id`.
    pub fn set_terminal_appearance(
        &self,
        id: &str,
        icon_path: Option<String>,
        color: Option<String>,
        location: Option<String>,
    ) -> Result<(), String> {
        let mut terminals = self.terminals.write();
        let term = terminals
            .get_mut(id)
            .ok_or_else(|| format!("Terminal '{}' not found", id))?;
        if let Some(ic) = icon_path {
            term.icon_path = (!ic.trim().is_empty()).then_some(ic);
        }
        if let Some(col) = color {
            term.color = (!col.trim().is_empty()).then_some(col);
        }
        if let Some(loc) = location {
            term.location = (!loc.trim().is_empty()).then_some(loc);
        }
        self.revision.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    /// Resolve the effective spawn environment for terminal `id`, honoring `strictEnv`,
    /// scoped extension `EnvironmentVariableCollection` mutators (`replace`/`append`/`prepend`),
    /// and per-terminal `env` overrides (`None` unsets a variable).
    pub fn compute_effective_env_for_terminal(
        &self,
        id: &str,
        env_mgr: Option<&ExtHostEnvVarManager>,
        workspace_scope: Option<&str>,
        base_env: &HashMap<String, String>,
    ) -> HashMap<String, String> {
        let term = self.terminals.read().get(id).cloned();
        let strict = term.as_ref().is_some_and(|t| t.strict_env);
        let mut resolved = if strict {
            HashMap::new()
        } else {
            base_env.clone()
        };

        if !strict {
            if let Some(mgr) = env_mgr {
                mgr.apply_to_env_for_scope(workspace_scope, &mut resolved);
            }
        }

        if let Some(ref st) = term {
            for (k, v) in &st.env {
                match v {
                    Some(val) => {
                        resolved.insert(k.clone(), val.clone());
                    }
                    None => {
                        remove_env_key(&mut resolved, k);
                    }
                }
            }
        }

        resolved
    }

    /// Return stale environment metadata if extension `EnvironmentVariableCollection` changed
    /// since terminal `id` was spawned (returns `None` for disposed, exited, or `strictEnv` terminals).
    pub fn stale_env_info(
        &self,
        id: &str,
        env_mgr: &ExtHostEnvVarManager,
        workspace_scope: Option<&str>,
    ) -> Option<ExtTerminalStaleEnvInfo> {
        let term = self.terminals.read().get(id).cloned()?;
        if term.is_disposed || term.has_exited || term.strict_env {
            return None;
        }
        let current = env_mgr.revision();
        if current == term.env_collection_revision {
            return None;
        }
        let mut exts = Vec::new();
        let mut vars = Vec::new();
        let mut descs = Vec::new();
        let scope_norm = workspace_scope.map(str::trim).filter(|s| !s.is_empty());

        for coll in env_mgr.collections() {
            let matches_scope = coll.scope.is_none() || coll.scope.as_deref() == scope_norm;
            if !matches_scope || coll.mutators.is_empty() {
                continue;
            }
            if !exts.iter().any(|e| e == &coll.extension_id) {
                exts.push(coll.extension_id.clone());
            }
            if let Some(desc) = coll.description.filter(|d| !d.trim().is_empty()) {
                if !descs.contains(&desc) {
                    descs.push(desc);
                }
            }
            for m in coll.mutators {
                if !vars.iter().any(|v| v == &m.variable) {
                    vars.push(m.variable);
                }
            }
        }

        let tooltip = if exts.is_empty() {
            "Environment variables were cleared or modified by extensions. Relaunch terminal to apply.".to_string()
        } else if vars.is_empty() {
            format!(
                "Relaunch terminal to apply environment changes from: {}",
                exts.join(", ")
            )
        } else {
            format!(
                "Relaunch terminal to apply environment changes ({}) from: {}",
                vars.join(", "),
                exts.join(", ")
            )
        };

        Some(ExtTerminalStaleEnvInfo {
            terminal_id: id.to_string(),
            spawn_revision: term.env_collection_revision,
            current_revision: current,
            affected_extensions: exts,
            affected_variables: vars,
            descriptions: descs,
            tooltip,
        })
    }

    /// Return stale-env badges across all active (non-disposed, non-exited) extension terminals.
    pub fn list_stale_env_terminals(
        &self,
        env_mgr: &ExtHostEnvVarManager,
        workspace_scope: Option<&str>,
    ) -> Vec<ExtTerminalStaleEnvInfo> {
        let ids: Vec<String> = self.list_terminals().into_iter().map(|t| t.id).collect();
        ids.into_iter()
            .filter_map(|id| self.stale_env_info(&id, env_mgr, workspace_scope))
            .collect()
    }

    pub fn send_text(&self, id: &str, text: &str, add_new_line: bool) -> Result<(), String> {
        let recorded = if add_new_line && !text.ends_with('\n') {
            format!("{}\n", text)
        } else {
            text.to_string()
        };

        {
            let mut terminals = self.terminals.write();
            let term = terminals
                .get_mut(id)
                .ok_or_else(|| format!("Terminal '{}' not found", id))?;
            if term.is_disposed {
                return Err(format!("Terminal '{}' is disposed", id));
            }
            term.sent_texts.push(recorded);
        }

        self.emit(ExtTerminalEvent::TextSent {
            id: id.to_string(),
            text: text.to_string(),
            add_new_line,
        });
        Ok(())
    }

    pub fn send_stdin(&self, id: &str, data: &str) -> Result<(), String> {
        self.send_text(id, data, false)
    }

    pub fn resize_terminal(&self, id: &str, rows: u16, cols: u16) -> Result<(), String> {
        let rows = rows.max(1);
        let cols = cols.max(1);
        {
            let mut terminals = self.terminals.write();
            let term = terminals
                .get_mut(id)
                .ok_or_else(|| format!("Terminal '{}' not found", id))?;
            if term.is_disposed {
                return Err(format!("Terminal '{}' is disposed", id));
            }
            term.rows = Some(rows);
            term.cols = Some(cols);
        }
        self.emit_lifecycle(ExtTerminalLifecycleEvent::Resized {
            id: id.to_string(),
            rows,
            cols,
        });
        Ok(())
    }

    pub fn notify_terminal_exit(&self, id: &str, exit_code: Option<i32>) -> Result<(), String> {
        {
            let mut terminals = self.terminals.write();
            let term = terminals
                .get_mut(id)
                .ok_or_else(|| format!("Terminal '{}' not found", id))?;
            term.has_exited = true;
            term.exit_code = exit_code;
        }
        self.emit_lifecycle(ExtTerminalLifecycleEvent::Exited {
            id: id.to_string(),
            exit_code,
        });
        Ok(())
    }

    pub fn dispose_terminal(&self, id: &str) -> bool {
        {
            let mut terminals = self.terminals.write();
            let Some(term) = terminals.get_mut(id) else {
                return false;
            };
            if term.is_disposed {
                return false;
            }
            term.is_disposed = true;
            term.is_visible = false;
        }

        self.emit(ExtTerminalEvent::Disposed { id: id.to_string() });
        true
    }

    pub fn get_terminal(&self, id: &str) -> Option<ExtTerminalState> {
        self.terminals.read().get(id).cloned()
    }

    pub fn list_terminals(&self) -> Vec<ExtTerminalState> {
        let terminals = self.terminals.read();
        let order = self.order.read();
        order
            .iter()
            .filter_map(|id| terminals.get(id))
            .filter(|t| !t.is_disposed)
            .cloned()
            .collect()
    }

    pub fn handle_rpc_call(&self, method: &str, params: &Value) -> Result<Value, String> {
        match method {
            "window.createTerminal" => {
                let id = params
                    .get("id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "Missing terminal id".to_string())?
                    .to_string();
                let name = params
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("Terminal")
                    .to_string();
                let shell_path = params
                    .get("shellPath")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());
                let shell_args = params
                    .get("shellArgs")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|item| item.as_str().map(|s| s.to_string()))
                            .collect()
                    })
                    .unwrap_or_default();
                let cwd = params
                    .get("cwd")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());
                let state = self.create_terminal(id.clone(), name, shell_path, shell_args, cwd);
                {
                    let mut terminals = self.terminals.write();
                    if let Some(term) = terminals.get_mut(&id) {
                        if params
                            .get("isExtensionTerminal")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false)
                        {
                            term.is_extension_terminal = true;
                        }
                        if let Some(strict) = params.get("strictEnv").and_then(|v| v.as_bool()) {
                            term.strict_env = strict;
                        }
                        if let Some(hide) = params.get("hideFromUser").and_then(|v| v.as_bool()) {
                            term.hide_from_user = hide;
                        }
                        if let Some(transient) = params.get("isTransient").and_then(|v| v.as_bool())
                        {
                            term.is_transient = transient;
                        }
                        if let Some(env_obj) = params.get("env").and_then(|v| v.as_object()) {
                            for (k, v) in env_obj {
                                let mapped = if v.is_null() {
                                    None
                                } else {
                                    v.as_str().map(str::to_string)
                                };
                                term.env.insert(k.clone(), mapped);
                            }
                        }
                        term.icon_path = params
                            .get("iconPath")
                            .and_then(|v| {
                                v.as_str()
                                    .or_else(|| v.get("id").and_then(|i| i.as_str()))
                            })
                            .map(str::to_string);
                        term.color = params
                            .get("color")
                            .and_then(|v| {
                                v.as_str()
                                    .or_else(|| v.get("id").and_then(|i| i.as_str()))
                            })
                            .map(str::to_string);
                        term.location = params
                            .get("location")
                            .and_then(|v| {
                                if let Some(s) = v.as_str() {
                                    Some(s.to_ascii_lowercase())
                                } else if let Some(n) = v.as_u64() {
                                    // VS Code TerminalLocation enum: Panel = 1, Editor = 2
                                    match n {
                                        2 => Some("editor".to_string()),
                                        1 => Some("panel".to_string()),
                                        _ => None,
                                    }
                                } else if v.get("viewColumn").is_some() {
                                    Some("editor".to_string())
                                } else {
                                    None
                                }
                            });
                        if let Some(rev) = params
                            .get("envCollectionRevision")
                            .and_then(|v| v.as_u64())
                        {
                            term.env_collection_revision = rev;
                        }
                    }
                }
                Ok(json!({ "created": true, "id": state.id, "name": state.name }))
            }
            "window.showTerminal" => {
                let id = params
                    .get("id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "Missing terminal id".to_string())?;
                let preserve_focus = params
                    .get("preserveFocus")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                self.show_terminal(id, preserve_focus)?;
                Ok(json!({ "shown": true, "id": id, "preserveFocus": preserve_focus }))
            }
            "window.hideTerminal" => {
                let id = params
                    .get("id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "Missing terminal id".to_string())?;
                self.hide_terminal(id)?;
                Ok(json!({ "hidden": true, "id": id }))
            }
            "window.getTerminalProcessId" => {
                let id = params
                    .get("id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "Missing terminal id".to_string())?;
                let pid = self.get_terminal_process_id(id);
                Ok(pid.map(|p| json!(p)).unwrap_or(Value::Null))
            }
            "window.writeTerminalPty" => {
                let id = params
                    .get("id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "Missing terminal id".to_string())?;
                let data = params.get("data").and_then(|v| v.as_str()).unwrap_or("");
                self.write_pty_output(id, data)?;
                Ok(json!({ "written": true, "id": id }))
            }
            "window.closeTerminalPty" => {
                let id = params
                    .get("id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "Missing terminal id".to_string())?;
                let exit_code = params
                    .get("exitCode")
                    .and_then(|v| v.as_i64())
                    .map(|c| c as i32);
                self.notify_terminal_exit(id, exit_code)?;
                self.emit_pty(ExtTerminalPtyEvent::PtyClosed {
                    id: id.to_string(),
                    exit_code,
                });
                Ok(json!({ "closed": true, "id": id, "exitCode": exit_code }))
            }
            "window.overrideTerminalPtyDimensions" => {
                let id = params
                    .get("id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "Missing terminal id".to_string())?;
                let rows = params
                    .get("rows")
                    .or_else(|| params.get("dimensions").and_then(|d| d.get("rows")))
                    .and_then(|v| v.as_u64())
                    .unwrap_or(24)
                    .clamp(1, u16::MAX as u64) as u16;
                let cols = params
                    .get("cols")
                    .or_else(|| params.get("columns"))
                    .or_else(|| params.get("dimensions").and_then(|d| d.get("columns")))
                    .and_then(|v| v.as_u64())
                    .unwrap_or(80)
                    .clamp(1, u16::MAX as u64) as u16;
                self.resize_terminal(id, rows, cols)?;
                self.emit_pty(ExtTerminalPtyEvent::PtyDimensionsOverridden {
                    id: id.to_string(),
                    rows,
                    cols,
                });
                Ok(json!({ "overridden": true, "id": id, "rows": rows, "cols": cols }))
            }
            "window.changeTerminalPtyName" => {
                let id = params
                    .get("id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "Missing terminal id".to_string())?;
                let name = params
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("Terminal");
                self.rename_terminal(id, name)?;
                Ok(json!({ "renamed": true, "id": id, "name": name }))
            }
            "window.sendTerminalText" => {
                let id = params
                    .get("id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "Missing terminal id".to_string())?;
                let text = params.get("text").and_then(|v| v.as_str()).unwrap_or("");
                let add_new_line = params
                    .get("addNewLine")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(true);
                self.send_text(id, text, add_new_line)?;
                Ok(json!({ "sent": true, "id": id }))
            }
            "window.resizeTerminal" => {
                let id = params
                    .get("id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "Missing terminal id".to_string())?;
                let rows = params
                    .get("rows")
                    .or_else(|| params.get("dimensions").and_then(|d| d.get("rows")))
                    .and_then(|v| v.as_u64())
                    .unwrap_or(24)
                    .clamp(1, u16::MAX as u64) as u16;
                let cols = params
                    .get("cols")
                    .or_else(|| params.get("columns"))
                    .or_else(|| params.get("dimensions").and_then(|d| d.get("columns")))
                    .and_then(|v| v.as_u64())
                    .unwrap_or(80)
                    .clamp(1, u16::MAX as u64) as u16;
                self.resize_terminal(id, rows, cols)?;
                Ok(json!({ "resized": true, "id": id, "rows": rows, "cols": cols }))
            }
            "window.exitTerminal" => {
                let id = params
                    .get("id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "Missing terminal id".to_string())?;
                let exit_code = params
                    .get("exitCode")
                    .and_then(|v| v.as_i64())
                    .map(|c| c as i32);
                self.notify_terminal_exit(id, exit_code)?;
                Ok(json!({ "exited": true, "id": id, "exitCode": exit_code }))
            }
            "window.disposeTerminal" => {
                let id = params
                    .get("id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "Missing terminal id".to_string())?;
                let disposed = self.dispose_terminal(id);
                Ok(json!({ "disposed": disposed, "id": id }))
            }
            "window.reportTerminalShellIntegration" => {
                let id = params
                    .get("id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "Missing terminal id".to_string())?;
                let cwd = params
                    .get("cwd")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());
                {
                    let mut terminals = self.terminals.write();
                    let term = terminals
                        .get_mut(id)
                        .ok_or_else(|| format!("Terminal '{}' not found", id))?;
                    let si = term
                        .shell_integration
                        .get_or_insert_with(ExtTerminalShellIntegrationInfo::default);
                    si.active = true;
                    if let Some(c) = &cwd {
                        si.cwd = Some(c.clone());
                    }
                }
                self.emit(ExtTerminalEvent::ShellIntegrationActivated {
                    id: id.to_string(),
                    cwd,
                });
                Ok(json!({ "activated": true, "id": id }))
            }
            "window.executeTerminalCommand" => {
                let id = params
                    .get("id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "Missing terminal id".to_string())?;
                let command_line = params
                    .get("commandLine")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "Missing commandLine".to_string())?
                    .to_string();
                let exit_code = params
                    .get("exitCode")
                    .and_then(|v| v.as_i64())
                    .map(|c| c as i32);
                let output = params
                    .get("output")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let cwd = self.get_terminal(id).and_then(|t| t.cwd);
                self.emit(ExtTerminalEvent::ShellExecutionStarted {
                    id: id.to_string(),
                    command_line: command_line.clone(),
                    cwd: cwd.clone(),
                });
                {
                    let mut terminals = self.terminals.write();
                    if let Some(term) = terminals.get_mut(id) {
                        let si = term
                            .shell_integration
                            .get_or_insert_with(ExtTerminalShellIntegrationInfo::default);
                        si.active = true;
                        si.executions.push(ExtTerminalShellExecutionRecord {
                            command_line: command_line.clone(),
                            cwd: si.cwd.clone().or(cwd),
                            exit_code,
                            output: output.clone(),
                        });
                    }
                }
                self.emit(ExtTerminalEvent::ShellExecutionEnded {
                    id: id.to_string(),
                    command_line: command_line.clone(),
                    exit_code,
                });
                Ok(json!({
                    "executed": true,
                    "id": id,
                    "commandLine": command_line,
                    "exitCode": exit_code,
                    "output": output,
                }))
            }
            "window.setTerminalAppearance" => {
                let id = params
                    .get("id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "Missing terminal id".to_string())?;
                let icon = params
                    .get("iconPath")
                    .or_else(|| params.get("icon"))
                    .and_then(|v| v.as_str().or_else(|| v.get("id").and_then(|i| i.as_str())))
                    .map(str::to_string);
                let color = params
                    .get("color")
                    .and_then(|v| v.as_str().or_else(|| v.get("id").and_then(|i| i.as_str())))
                    .map(str::to_string);
                let location = params
                    .get("location")
                    .and_then(|v| v.as_str())
                    .map(str::to_string);
                self.set_terminal_appearance(id, icon, color, location)?;
                Ok(json!({ "updated": true, "id": id }))
            }
            _ => Err(format!("Unsupported terminal RPC method: {}", method)),
        }
    }
}

fn remove_env_key(map: &mut HashMap<String, String>, key: &str) {
    #[cfg(windows)]
    {
        map.retain(|k, _| !k.eq_ignore_ascii_case(key));
    }
    #[cfg(not(windows))]
    {
        map.remove(key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[test]
    fn test_ext_host_terminal_manager_lifecycle() {
        let mgr = ExtHostTerminalManager::new();
        let events: Arc<Mutex<Vec<ExtTerminalEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let events_clone = events.clone();
        mgr.on_terminal_event(move |ev| {
            events_clone.lock().unwrap().push(ev.clone());
        });

        let rev0 = mgr.revision();
        mgr.handle_rpc_call(
            "window.createTerminal",
            &json!({ "id": "term_1", "name": "Build", "cwd": "/tmp" }),
        )
        .unwrap();
        assert!(mgr.revision() > rev0);
        assert_eq!(mgr.list_terminals().len(), 1);

        mgr.handle_rpc_call(
            "window.showTerminal",
            &json!({ "id": "term_1", "preserveFocus": true }),
        )
        .unwrap();
        assert!(mgr.get_terminal("term_1").unwrap().is_visible);
        assert!(mgr.get_terminal("term_1").unwrap().preserve_focus);

        mgr.handle_rpc_call(
            "window.sendTerminalText",
            &json!({ "id": "term_1", "text": "echo ok", "addNewLine": true }),
        )
        .unwrap();
        assert_eq!(mgr.get_terminal("term_1").unwrap().sent_texts, vec!["echo ok\n"]);

        mgr.handle_rpc_call("window.disposeTerminal", &json!({ "id": "term_1" }))
            .unwrap();
        assert!(mgr.get_terminal("term_1").unwrap().is_disposed);
        assert!(mgr.list_terminals().is_empty());
        assert!(mgr
            .handle_rpc_call(
                "window.sendTerminalText",
                &json!({ "id": "term_1", "text": "fail" }),
            )
            .is_err());
        assert_eq!(events.lock().unwrap().len(), 4);
        assert_eq!(mgr.take_pending_events().len(), 4);
    }

    #[test]
    fn test_ext_host_terminal_resize_exit_and_stdin() {
        let mgr = ExtHostTerminalManager::new();
        mgr.create_terminal("term_pty", "Shell", None, Vec::new(), None);
        mgr.send_stdin("term_pty", "ls -la").unwrap();
        mgr.handle_rpc_call(
            "window.resizeTerminal",
            &json!({ "id": "term_pty", "rows": 40, "cols": 120 }),
        )
        .unwrap();
        mgr.handle_rpc_call(
            "window.exitTerminal",
            &json!({ "id": "term_pty", "exitCode": 0 }),
        )
        .unwrap();

        let state = mgr.get_terminal("term_pty").unwrap();
        assert_eq!(state.sent_texts, vec!["ls -la"]);
        assert_eq!(state.rows, Some(40));
        assert_eq!(state.cols, Some(120));
        assert!(state.has_exited);
        assert_eq!(state.exit_code, Some(0));

        let lifecycle = mgr.take_pending_lifecycle_events();
        assert_eq!(
            lifecycle,
            vec![
                ExtTerminalLifecycleEvent::Resized {
                    id: "term_pty".to_string(),
                    rows: 40,
                    cols: 120,
                },
                ExtTerminalLifecycleEvent::Exited {
                    id: "term_pty".to_string(),
                    exit_code: Some(0),
                },
            ]
        );
    }

    #[test]
    fn test_ext_host_terminal_env_collection_strict_env_and_stale_badge() {
        use crate::env::{EnvVarMutator, EnvVarMutatorOptions, EnvVarMutatorType};

        let mgr = ExtHostTerminalManager::new();
        let env_mgr = ExtHostEnvVarManager::new();
        env_mgr.upsert_mutator(
            "ms-python.python",
            None,
            true,
            EnvVarMutator {
                variable: "PATH".to_string(),
                mutator_type: EnvVarMutatorType::Prepend,
                value: "/venv/bin:".to_string(),
                options: EnvVarMutatorOptions::default(),
            },
        );
        env_mgr.upsert_mutator(
            "acme.tools",
            Some("file:///ws/a".to_string()),
            true,
            EnvVarMutator {
                variable: "ACME_MODE".to_string(),
                mutator_type: EnvVarMutatorType::Replace,
                value: "scoped".to_string(),
                options: EnvVarMutatorOptions::default(),
            },
        );

        let rev_at_spawn = env_mgr.revision();
        mgr.handle_rpc_call(
            "window.createTerminal",
            &json!({
                "id": "t_env",
                "name": "Python",
                "env": { "CUSTOM": "1", "REMOVE_ME": null },
                "iconPath": { "id": "beaker" },
                "color": { "id": "terminal.ansiGreen" },
                "location": 2,
                "isTransient": true,
                "envCollectionRevision": rev_at_spawn,
            }),
        )
        .unwrap();

        let st = mgr.get_terminal("t_env").unwrap();
        assert_eq!(st.icon_path.as_deref(), Some("beaker"));
        assert_eq!(st.color.as_deref(), Some("terminal.ansiGreen"));
        assert_eq!(st.location.as_deref(), Some("editor"));
        assert!(st.is_transient);

        let mut base = HashMap::new();
        base.insert("PATH".to_string(), "/usr/bin".to_string());
        base.insert("REMOVE_ME".to_string(), "drop".to_string());
        let effective = mgr.compute_effective_env_for_terminal(
            "t_env",
            Some(&env_mgr),
            Some("file:///ws/a"),
            &base,
        );
        assert_eq!(effective.get("PATH").map(String::as_str), Some("/venv/bin:/usr/bin"));
        assert_eq!(effective.get("ACME_MODE").map(String::as_str), Some("scoped"));
        assert_eq!(effective.get("CUSTOM").map(String::as_str), Some("1"));
        assert!(!effective.contains_key("REMOVE_ME"));

        // Initially not stale
        assert!(mgr.stale_env_info("t_env", &env_mgr, Some("file:///ws/a")).is_none());

        // After extension updates environment collection, stale badge is produced
        env_mgr.upsert_mutator(
            "ms-python.python",
            None,
            true,
            EnvVarMutator {
                variable: "VIRTUAL_ENV".to_string(),
                mutator_type: EnvVarMutatorType::Replace,
                value: "/venv".to_string(),
                options: EnvVarMutatorOptions::default(),
            },
        );
        let stale = mgr
            .stale_env_info("t_env", &env_mgr, Some("file:///ws/a"))
            .expect("terminal should report stale env");
        assert!(stale.affected_extensions.contains(&"ms-python.python".to_string()));
        assert!(stale.affected_variables.contains(&"VIRTUAL_ENV".to_string()));
        assert!(stale.tooltip.contains("Relaunch terminal"));

        // Syncing after relaunch clears stale badge
        assert!(mgr.mark_env_synced("t_env", env_mgr.revision()));
        assert!(mgr.stale_env_info("t_env", &env_mgr, Some("file:///ws/a")).is_none());

        // strictEnv ignores host base env and extension env collections
        mgr.handle_rpc_call(
            "window.createTerminal",
            &json!({
                "id": "t_strict",
                "name": "Isolated",
                "strictEnv": true,
                "env": { "ONLY_THIS": "yes" },
            }),
        )
        .unwrap();
        let strict_env = mgr.compute_effective_env_for_terminal(
            "t_strict",
            Some(&env_mgr),
            Some("file:///ws/a"),
            &base,
        );
        assert_eq!(strict_env.len(), 1);
        assert_eq!(strict_env.get("ONLY_THIS").map(String::as_str), Some("yes"));
        assert!(mgr.stale_env_info("t_strict", &env_mgr, None).is_none());
    }
}
