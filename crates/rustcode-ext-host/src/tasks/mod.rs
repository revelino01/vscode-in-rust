//! Extension Host Task Manager (`vscode.tasks.*` and Problem Matchers).

pub mod problem_matcher;
pub use problem_matcher::{
    strip_ansi_sequences, BackgroundMatcher, BackgroundPatternSpec, ProblemMatcherContribution,
    ProblemMatcherRegistry, ProblemPattern, ProblemPatternSpec,
};

use crate::rpc::RpcBridge;
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ExtTaskProviderInfo {
    pub id: String,
    pub task_type: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ExtTaskExecutionState {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub task_type: String,
    pub status: String,
    #[serde(default)]
    pub process_id: Option<u32>,
    #[serde(default)]
    pub exit_code: Option<i32>,
    #[serde(default)]
    pub definition: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum ExtTaskEvent {
    ProviderRegistered {
        id: String,
        task_type: String,
    },
    ProviderUnregistered {
        id: String,
    },
    TaskStarted {
        id: String,
        name: String,
        source: String,
    },
    TaskTerminated {
        id: String,
    },
    TaskProcessStarted {
        id: String,
        process_id: u32,
    },
    TaskProcessEnded {
        id: String,
        exit_code: i32,
    },
    CustomExecutionWrite {
        id: String,
        data: String,
    },
    CustomExecutionClose {
        id: String,
        exit_code: Option<i32>,
    },
    TerminalBound {
        id: String,
        terminal_id: String,
    },
}

/// Parsed presentation options carried by an extension `vscode.Task` (`presentationOptions`).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ExtTaskPresentationSpec {
    #[serde(default)]
    pub reveal: Option<String>,
    #[serde(default)]
    pub panel: Option<String>,
    #[serde(default)]
    pub clear: Option<bool>,
    #[serde(default)]
    pub echo: Option<bool>,
    #[serde(default)]
    pub focus: Option<bool>,
    #[serde(default)]
    pub close: Option<bool>,
    #[serde(default)]
    pub show_reuse_message: Option<bool>,
    #[serde(default)]
    pub group: Option<String>,
}

/// Normalized execution specification extracted from an extension task definition.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ExtTaskExecutionSpec {
    pub kind: String,
    pub command: Option<String>,
    pub args: Vec<String>,
    pub cwd: Option<String>,
    pub env: HashMap<String, String>,
    pub is_background: bool,
    pub problem_matchers: Vec<String>,
    pub presentation: ExtTaskPresentationSpec,
    pub detail: Option<String>,
}

impl ExtTaskExecutionState {
    /// Extract a normalized execution specification (shell / process / custom, presentation,
    /// problem matchers, cwd, env) from this task's definition payload.
    pub fn execution_spec(&self) -> ExtTaskExecutionSpec {
        let def = &self.definition;
        let exec = def.get("execution").unwrap_or(def);
        let kind = exec
            .get("kind")
            .and_then(Value::as_str)
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_else(|| {
                if exec.get("process").is_some() || self.task_type.eq_ignore_ascii_case("process") {
                    "process".to_string()
                } else {
                    "shell".to_string()
                }
            });
        let command = exec
            .get("commandLine")
            .or_else(|| exec.get("command"))
            .or_else(|| exec.get("process"))
            .and_then(Value::as_str)
            .map(ToString::to_string);
        let args = exec
            .get("args")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|a| {
                        a.as_str()
                            .or_else(|| a.get("value").and_then(Value::as_str))
                            .map(ToString::to_string)
                    })
                    .collect()
            })
            .unwrap_or_default();
        let cwd = exec
            .get("options")
            .and_then(|o| o.get("cwd"))
            .or_else(|| exec.get("cwd"))
            .and_then(Value::as_str)
            .map(ToString::to_string);
        let env = exec
            .get("options")
            .and_then(|o| o.get("env"))
            .or_else(|| exec.get("env"))
            .and_then(Value::as_object)
            .map(|obj| {
                obj.iter()
                    .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                    .collect()
            })
            .unwrap_or_default();
        let is_background = def
            .get("isBackground")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let problem_matchers = def
            .get("problemMatchers")
            .or_else(|| def.get("problemMatcher"))
            .map(|v| match v {
                Value::String(s) => vec![s.clone()],
                Value::Array(arr) => arr
                    .iter()
                    .filter_map(|item| item.as_str().map(ToString::to_string))
                    .collect(),
                _ => Vec::new(),
            })
            .unwrap_or_default();
        let presentation = def
            .get("presentationOptions")
            .or_else(|| def.get("presentation"))
            .and_then(|v| serde_json::from_value::<ExtTaskPresentationSpec>(v.clone()).ok())
            .unwrap_or_default();
        let detail = def
            .get("detail")
            .and_then(Value::as_str)
            .map(ToString::to_string);

        ExtTaskExecutionSpec {
            kind,
            command,
            args,
            cwd,
            env,
            is_background,
            problem_matchers,
            presentation,
            detail,
        }
    }
}

pub type TaskEventListener = Arc<dyn Fn(&ExtTaskEvent) + Send + Sync>;

#[derive(Clone, Default)]
pub struct ExtHostTaskManager {
    providers: Arc<RwLock<HashMap<String, ExtTaskProviderInfo>>>,
    executions: Arc<RwLock<HashMap<String, ExtTaskExecutionState>>>,
    execution_outputs: Arc<RwLock<HashMap<String, String>>>,
    terminal_bindings: Arc<RwLock<HashMap<String, String>>>,
    execution_order: Arc<RwLock<Vec<String>>>,
    listeners: Arc<RwLock<Vec<TaskEventListener>>>,
    pending_events: Arc<RwLock<Vec<ExtTaskEvent>>>,
    problem_matchers: Arc<ProblemMatcherRegistry>,
    revision: Arc<AtomicU64>,
    next_exec_seq: Arc<AtomicU64>,
}

impl ExtHostTaskManager {
    pub fn new() -> Self {
        Self {
            problem_matchers: Arc::new(ProblemMatcherRegistry::new()),
            ..Self::default()
        }
    }

    pub fn problem_matchers(&self) -> &Arc<ProblemMatcherRegistry> {
        &self.problem_matchers
    }

    pub fn execution_output(&self, id: &str) -> Option<String> {
        self.execution_outputs.read().get(id).cloned()
    }

    pub fn append_execution_output(&self, id: &str, data: &str) {
        if !data.is_empty() {
            self.execution_outputs
                .write()
                .entry(id.to_string())
                .or_default()
                .push_str(data);
        }
    }

    /// Associates an extension task execution with the Integrated Terminal instance running it.
    pub fn bind_terminal(&self, id: &str, terminal_id: impl Into<String>) {
        let tid = terminal_id.into();
        self.terminal_bindings
            .write()
            .insert(id.to_string(), tid.clone());
        self.emit(ExtTaskEvent::TerminalBound {
            id: id.to_string(),
            terminal_id: tid,
        });
    }

    pub fn terminal_for_execution(&self, id: &str) -> Option<String> {
        self.terminal_bindings.read().get(id).cloned()
    }

    pub fn revision(&self) -> u64 {
        self.revision.load(Ordering::SeqCst)
    }

    pub fn take_pending_events(&self) -> Vec<ExtTaskEvent> {
        std::mem::take(&mut *self.pending_events.write())
    }

    pub fn on_task_event<F>(&self, listener: F)
    where
        F: Fn(&ExtTaskEvent) + Send + Sync + 'static,
    {
        self.listeners.write().push(Arc::new(listener));
    }

    fn emit(&self, event: ExtTaskEvent) {
        self.revision.fetch_add(1, Ordering::SeqCst);
        self.pending_events.write().push(event.clone());
        let listeners = self.listeners.read().clone();
        for cb in listeners {
            cb(&event);
        }
    }

    pub fn list_providers(&self) -> Vec<ExtTaskProviderInfo> {
        self.providers.read().values().cloned().collect()
    }

    pub fn get_execution(&self, id: &str) -> Option<ExtTaskExecutionState> {
        self.executions.read().get(id).cloned()
    }

    pub fn list_active_executions(&self) -> Vec<ExtTaskExecutionState> {
        let map = self.executions.read();
        let order = self.execution_order.read();
        order
            .iter()
            .filter_map(|id| map.get(id))
            .filter(|exec| exec.status == "running")
            .cloned()
            .collect()
    }

    pub fn list_all_executions(&self) -> Vec<ExtTaskExecutionState> {
        let map = self.executions.read();
        let order = self.execution_order.read();
        order
            .iter()
            .filter_map(|id| map.get(id))
            .cloned()
            .collect()
    }

    /// Fetch tasks across all registered providers matching `type_filter` by invoking JS
    /// `tasks.provideTasks` when a live RPC transport is active (falling back to provider metadata otherwise).
    pub async fn fetch_tasks_with_rpc(
        &self,
        rpc_bridge: &RpcBridge,
        type_filter: Option<&str>,
    ) -> Result<Vec<Value>, String> {
        let providers: Vec<ExtTaskProviderInfo> = self
            .providers
            .read()
            .values()
            .filter(|p| type_filter.is_none_or(|tf| tf == p.task_type))
            .cloned()
            .collect();

        if !rpc_bridge.has_active_transport() {
            return Ok(providers
                .into_iter()
                .map(|p| json!({ "providerId": p.id, "type": p.task_type }))
                .collect());
        }

        let mut all_tasks = Vec::new();
        for provider in providers {
            if let Ok(tasks) = self
                .request_provide_tasks_by_id(rpc_bridge, &provider.id, &provider.task_type)
                .await
            {
                all_tasks.extend(tasks);
            }
        }
        Ok(all_tasks)
    }

    pub async fn request_provide_tasks_by_id(
        &self,
        rpc_bridge: &RpcBridge,
        provider_id: &str,
        task_type: &str,
    ) -> Result<Vec<Value>, String> {
        let val = rpc_bridge
            .request_cancellable(
                "tasks.provideTasks",
                json!({
                    "providerId": provider_id,
                    "taskType": task_type,
                }),
                std::time::Duration::from_millis(1500),
                None,
            )
            .await?;
        Ok(val.as_array().cloned().unwrap_or_default())
    }

    pub async fn request_custom_execution_input(
        &self,
        rpc_bridge: &RpcBridge,
        execution_id: &str,
        data: &str,
        timeout: std::time::Duration,
    ) -> Result<Value, String> {
        rpc_bridge
            .request(
                "tasks.customExecutionInput",
                json!({ "id": execution_id, "data": data }),
                timeout,
            )
            .await
    }

    pub async fn request_custom_execution_set_dimensions(
        &self,
        rpc_bridge: &RpcBridge,
        execution_id: &str,
        rows: u16,
        cols: u16,
        timeout: std::time::Duration,
    ) -> Result<Value, String> {
        rpc_bridge
            .request(
                "tasks.customExecutionSetDimensions",
                json!({
                    "id": execution_id,
                    "dimensions": { "rows": rows, "columns": cols },
                }),
                timeout,
            )
            .await
    }

    pub fn notify_task_started(&self, rpc_bridge: &RpcBridge, exec: &ExtTaskExecutionState) {
        rpc_bridge.notify(
            "tasks.onDidStartTask",
            json!({
                "execution": {
                    "id": exec.id,
                    "task": {
                        "name": exec.name,
                        "source": exec.source,
                        "definition": exec.definition,
                    }
                }
            }),
        );
    }

    pub fn notify_task_ended(&self, rpc_bridge: &RpcBridge, exec: &ExtTaskExecutionState) {
        rpc_bridge.notify(
            "tasks.onDidEndTask",
            json!({
                "execution": {
                    "id": exec.id,
                    "task": {
                        "name": exec.name,
                        "source": exec.source,
                        "definition": exec.definition,
                    }
                }
            }),
        );
    }

    pub fn notify_task_process_started(
        &self,
        rpc_bridge: &RpcBridge,
        exec: &ExtTaskExecutionState,
        process_id: u32,
    ) {
        rpc_bridge.notify(
            "tasks.onDidStartTaskProcess",
            json!({
                "execution": { "id": exec.id },
                "processId": process_id,
            }),
        );
    }

    pub fn notify_task_process_ended(
        &self,
        rpc_bridge: &RpcBridge,
        exec: &ExtTaskExecutionState,
        exit_code: Option<i32>,
    ) {
        rpc_bridge.notify(
            "tasks.onDidEndTaskProcess",
            json!({
                "execution": { "id": exec.id },
                "exitCode": exit_code,
            }),
        );
    }

    pub fn handle_rpc_call(&self, method: &str, params: &Value) -> Result<Value, String> {
        match method {
            "tasks.registerProvider" => {
                let task_type = params
                    .get("type")
                    .or_else(|| params.get("taskType"))
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "Missing task type".to_string())?
                    .to_string();
                let id = params
                    .get("id")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| format!("task_provider_{}", task_type));
                let info = ExtTaskProviderInfo {
                    id: id.clone(),
                    task_type: task_type.clone(),
                };
                self.providers.write().insert(id.clone(), info);
                self.emit(ExtTaskEvent::ProviderRegistered {
                    id: id.clone(),
                    task_type,
                });
                Ok(json!({ "registered": true, "id": id }))
            }
            "tasks.unregisterProvider" => {
                let id = params
                    .get("id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "Missing provider id".to_string())?;
                let removed = self.providers.write().remove(id).is_some();
                if removed {
                    self.emit(ExtTaskEvent::ProviderUnregistered { id: id.to_string() });
                }
                Ok(json!({ "unregistered": removed, "id": id }))
            }
            "tasks.fetchTasks" => {
                let type_filter = params
                    .get("filter")
                    .and_then(|f| f.get("type"))
                    .and_then(|v| v.as_str());
                let list: Vec<Value> = self
                    .providers
                    .read()
                    .values()
                    .filter(|p| type_filter.is_none_or(|tf| tf == p.task_type))
                    .map(|p| json!({ "providerId": p.id, "type": p.task_type }))
                    .collect();
                Ok(json!(list))
            }
            "tasks.executeTask" => {
                let task = params.get("task").cloned().unwrap_or(Value::Null);
                let id = params
                    .get("id")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| {
                        let seq = self.next_exec_seq.fetch_add(1, Ordering::SeqCst) + 1;
                        format!("task_exec_{}", seq)
                    });
                let name = task
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("Task")
                    .to_string();
                let source = task
                    .get("source")
                    .and_then(|v| v.as_str())
                    .unwrap_or("Workspace")
                    .to_string();
                let mut definition = task.get("definition").cloned().unwrap_or(Value::Null);
                if let Some(pres) = task
                    .get("presentationOptions")
                    .or_else(|| task.get("presentation"))
                {
                    if let Some(obj) = definition.as_object_mut() {
                        obj.entry("presentationOptions".to_string())
                            .or_insert_with(|| pres.clone());
                    }
                }
                if let Some(pms) = task.get("problemMatchers") {
                    if let Some(obj) = definition.as_object_mut() {
                        obj.entry("problemMatchers".to_string())
                            .or_insert_with(|| pms.clone());
                    }
                }
                if let Some(bg) = task.get("isBackground") {
                    if let Some(obj) = definition.as_object_mut() {
                        obj.entry("isBackground".to_string())
                            .or_insert_with(|| bg.clone());
                    }
                }
                let task_type = definition
                    .get("type")
                    .and_then(|v| v.as_str())
                    .unwrap_or("shell")
                    .to_string();

                let state = ExtTaskExecutionState {
                    id: id.clone(),
                    name: name.clone(),
                    source: source.clone(),
                    task_type,
                    status: "running".to_string(),
                    process_id: None,
                    exit_code: None,
                    definition,
                };

                {
                    let mut map = self.executions.write();
                    let mut order = self.execution_order.write();
                    if !map.contains_key(&id) {
                        order.push(id.clone());
                    }
                    map.insert(id.clone(), state);
                }

                self.emit(ExtTaskEvent::TaskStarted {
                    id: id.clone(),
                    name,
                    source,
                });
                Ok(json!({ "executed": true, "id": id }))
            }
            "tasks.terminateTask" => {
                let id = params.get("id").and_then(|v| v.as_str());
                let name = params.get("name").and_then(|v| v.as_str());

                let resolved_id = {
                    let mut map = self.executions.write();
                    let target_key = if let Some(id_str) = id {
                        map.contains_key(id_str).then(|| id_str.to_string())
                    } else if let Some(n) = name {
                        map.values()
                            .find(|e| e.name == n && e.status == "running")
                            .map(|e| e.id.clone())
                    } else {
                        None
                    };
                    if let Some(ref key) = target_key {
                        if let Some(exec) = map.get_mut(key) {
                            if exec.status == "exited" || exec.status == "terminated" {
                                return Err(format!(
                                    "Task execution '{}' has already {}",
                                    key, exec.status
                                ));
                            }
                            exec.status = "terminated".to_string();
                        }
                    }
                    target_key
                };

                if let Some(terminated_id) = resolved_id {
                    self.emit(ExtTaskEvent::TaskTerminated {
                        id: terminated_id.clone(),
                    });
                    Ok(json!({ "terminated": true, "id": terminated_id }))
                } else {
                    Err("Task execution not found".to_string())
                }
            }
            "tasks.reportTaskProcessStart" => {
                let id = params
                    .get("id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "Missing task execution id".to_string())?;
                let process_id = params
                    .get("processId")
                    .and_then(|v| v.as_u64())
                    .ok_or_else(|| "Missing processId".to_string())?
                    as u32;
                {
                    let mut map = self.executions.write();
                    let exec = map
                        .get_mut(id)
                        .ok_or_else(|| format!("Task execution '{}' not found", id))?;
                    exec.process_id = Some(process_id);
                }
                self.emit(ExtTaskEvent::TaskProcessStarted {
                    id: id.to_string(),
                    process_id,
                });
                Ok(json!({ "recorded": true, "id": id, "processId": process_id }))
            }
            "tasks.reportTaskProcessEnd" => {
                let id = params
                    .get("id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "Missing task execution id".to_string())?;
                let exit_code = params
                    .get("exitCode")
                    .and_then(|v| v.as_i64())
                    .unwrap_or(0) as i32;
                {
                    let mut map = self.executions.write();
                    let exec = map
                        .get_mut(id)
                        .ok_or_else(|| format!("Task execution '{}' not found", id))?;
                    exec.exit_code = Some(exit_code);
                    exec.status = "exited".to_string();
                }
                self.emit(ExtTaskEvent::TaskProcessEnded {
                    id: id.to_string(),
                    exit_code,
                });
                Ok(json!({ "recorded": true, "id": id, "exitCode": exit_code }))
            }
            "tasks.writeCustomExecution" => {
                let id = params
                    .get("id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "Missing task execution id".to_string())?;
                let data = params
                    .get("data")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                self.execution_outputs
                    .write()
                    .entry(id.to_string())
                    .or_default()
                    .push_str(data);
                self.emit(ExtTaskEvent::CustomExecutionWrite {
                    id: id.to_string(),
                    data: data.to_string(),
                });
                Ok(json!({ "written": true, "id": id }))
            }
            "tasks.closeCustomExecution" => {
                let id = params
                    .get("id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "Missing task execution id".to_string())?;
                let exit_code = params
                    .get("exitCode")
                    .and_then(|v| v.as_i64())
                    .map(|c| c as i32);
                {
                    let mut map = self.executions.write();
                    if let Some(exec) = map.get_mut(id) {
                        exec.exit_code = exit_code;
                        exec.status = "exited".to_string();
                    }
                }
                self.emit(ExtTaskEvent::CustomExecutionClose {
                    id: id.to_string(),
                    exit_code,
                });
                Ok(json!({ "closed": true, "id": id, "exitCode": exit_code }))
            }
            _ => Err(format!("Unsupported task RPC method: {}", method)),
        }
    }

    pub async fn request_provide_tasks(
        &self,
        rpc_bridge: &RpcBridge,
        provider_id: &str,
    ) -> Result<Vec<Value>, String> {
        let val = rpc_bridge
            .request(
                "tasks.provideTasks",
                json!({
                    "providerId": provider_id,
                    "taskType": provider_id,
                }),
                std::time::Duration::from_millis(500),
            )
            .await
            .map_err(|e| {
                if e.starts_with("RPC request 'tasks.provideTasks' timed out") {
                    "Timed out waiting for provideTasks".to_string()
                } else {
                    e
                }
            })?;

        Ok(val.as_array().cloned().unwrap_or_default())
    }

    pub async fn request_resolve_task(
        &self,
        rpc_bridge: &RpcBridge,
        provider_id: &str,
        task: Value,
    ) -> Result<Value, String> {
        rpc_bridge
            .request(
                "tasks.resolveTask",
                json!({
                    "providerId": provider_id,
                    "taskType": provider_id,
                    "task": task,
                }),
                std::time::Duration::from_millis(500),
            )
            .await
            .map_err(|e| {
                if e.starts_with("RPC request 'tasks.resolveTask' timed out") {
                    "Timed out waiting for resolveTask".to_string()
                } else {
                    e
                }
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[test]
    fn test_task_manager_lifecycle_and_events() {
        let mgr = ExtHostTaskManager::new();
        let events = Arc::new(Mutex::new(Vec::new()));
        let events_clone = events.clone();
        mgr.on_task_event(move |ev| {
            events_clone.lock().unwrap().push(ev.clone());
        });

        mgr.handle_rpc_call(
            "tasks.registerProvider",
            &json!({ "id": "task_cargo", "type": "cargo" }),
        )
        .unwrap();
        assert_eq!(mgr.list_providers().len(), 1);

        let exec_res = mgr
            .handle_rpc_call(
                "tasks.executeTask",
                &json!({
                    "id": "exec_1",
                    "task": {
                        "name": "cargo build",
                        "source": "cargo",
                        "definition": { "type": "cargo", "command": "build" }
                    }
                }),
            )
            .unwrap();
        assert_eq!(exec_res["executed"], true);
        assert_eq!(mgr.list_active_executions().len(), 1);

        mgr.handle_rpc_call(
            "tasks.reportTaskProcessStart",
            &json!({ "id": "exec_1", "processId": 4242 }),
        )
        .unwrap();
        assert_eq!(mgr.get_execution("exec_1").unwrap().process_id, Some(4242));

        mgr.handle_rpc_call(
            "tasks.reportTaskProcessEnd",
            &json!({ "id": "exec_1", "exitCode": 0 }),
        )
        .unwrap();
        assert_eq!(mgr.get_execution("exec_1").unwrap().exit_code, Some(0));
        assert!(mgr.list_active_executions().is_empty());

        let exec2 = mgr
            .handle_rpc_call(
                "tasks.executeTask",
                &json!({
                    "id": "exec_2",
                    "task": { "name": "watch", "source": "cargo" }
                }),
            )
            .unwrap();
        assert_eq!(exec2["id"], "exec_2");
        mgr.handle_rpc_call("tasks.terminateTask", &json!({ "id": "exec_2" }))
            .unwrap();
        assert_eq!(mgr.get_execution("exec_2").unwrap().status, "terminated");

        mgr.handle_rpc_call("tasks.unregisterProvider", &json!({ "id": "task_cargo" }))
            .unwrap();
        assert!(mgr.list_providers().is_empty());
        assert_eq!(events.lock().unwrap().len(), 7);
    }

    #[tokio::test]
    async fn test_task_request_roundtrip() {
        let mgr = ExtHostTaskManager::new();
        let rpc = Arc::new(RpcBridge::new());
        let rpc_clone = rpc.clone();

        tokio::spawn(async move {
            tokio::task::yield_now().await;
            rpc_clone.handle_incoming_response(
                1,
                Some(json!([{ "name": "cargo test", "source": "cargo" }])),
                None,
            );
        });

        let tasks = mgr.request_provide_tasks(&rpc, "cargo").await.unwrap();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0]["name"], "cargo test");
    }

    #[test]
    fn test_task_terminate_rejects_exited_and_already_terminated() {
        let mgr = ExtHostTaskManager::new();
        mgr.handle_rpc_call(
            "tasks.executeTask",
            &json!({ "id": "ex1", "task": { "name": "build", "source": "cargo" } }),
        )
        .unwrap();
        mgr.handle_rpc_call(
            "tasks.reportTaskProcessEnd",
            &json!({ "id": "ex1", "exitCode": 0 }),
        )
        .unwrap();
        let _ = mgr.take_pending_events();

        // Terminating an already-exited task must error without overwriting status or emitting.
        assert!(mgr
            .handle_rpc_call("tasks.terminateTask", &json!({ "id": "ex1" }))
            .is_err());
        assert_eq!(mgr.get_execution("ex1").unwrap().status, "exited");
        assert!(mgr.take_pending_events().is_empty());

        mgr.handle_rpc_call(
            "tasks.executeTask",
            &json!({ "id": "ex2", "task": { "name": "watch", "source": "cargo" } }),
        )
        .unwrap();
        mgr.handle_rpc_call("tasks.terminateTask", &json!({ "id": "ex2" }))
            .unwrap();
        let _ = mgr.take_pending_events();

        // Terminating an already-terminated task must error without duplicate TaskTerminated.
        assert!(mgr
            .handle_rpc_call("tasks.terminateTask", &json!({ "id": "ex2" }))
            .is_err());
        assert!(mgr.take_pending_events().is_empty());
    }

    #[test]
    fn test_task_execution_spec_and_terminal_binding() {
        let mgr = ExtHostTaskManager::new();
        mgr.handle_rpc_call(
            "tasks.executeTask",
            &json!({
                "id": "term_exec_1",
                "task": {
                    "name": "Build TS",
                    "source": "Workspace",
                    "isBackground": true,
                    "problemMatchers": ["$tsc-watch"],
                    "presentationOptions": {
                        "panel": "dedicated",
                        "reveal": "silent",
                        "clear": true,
                        "close": false,
                        "group": "build-group"
                    },
                    "definition": {
                        "type": "shell",
                        "execution": {
                            "kind": "shell",
                            "command": "tsc",
                            "args": ["-w"],
                            "options": { "cwd": "/repo", "env": { "NODE_ENV": "development" } }
                        }
                    }
                }
            }),
        )
        .unwrap();

        let state = mgr.get_execution("term_exec_1").unwrap();
        let spec = state.execution_spec();
        assert_eq!(spec.kind, "shell");
        assert_eq!(spec.command.as_deref(), Some("tsc"));
        assert_eq!(spec.args, vec!["-w"]);
        assert_eq!(spec.cwd.as_deref(), Some("/repo"));
        assert_eq!(
            spec.env.get("NODE_ENV").map(String::as_str),
            Some("development")
        );
        assert!(spec.is_background);
        assert_eq!(spec.problem_matchers, vec!["$tsc-watch"]);
        assert_eq!(spec.presentation.panel.as_deref(), Some("dedicated"));
        assert_eq!(spec.presentation.reveal.as_deref(), Some("silent"));
        assert_eq!(spec.presentation.clear, Some(true));
        assert_eq!(spec.presentation.group.as_deref(), Some("build-group"));

        mgr.bind_terminal("term_exec_1", "term-42");
        assert_eq!(
            mgr.terminal_for_execution("term_exec_1").as_deref(),
            Some("term-42")
        );
        mgr.append_execution_output("term_exec_1", "\x1b[32mok\x1b[0m\n");
        assert_eq!(
            mgr.execution_output("term_exec_1").as_deref(),
            Some("\x1b[32mok\x1b[0m\n")
        );
    }
}
