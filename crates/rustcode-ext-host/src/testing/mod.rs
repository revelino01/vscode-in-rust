//! Extension Host Testing Manager (`vscode.tests.*`).

use crate::rpc::RpcBridge;
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ExtTestItemState {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub uri: Option<String>,
    #[serde(default)]
    pub children: Vec<ExtTestItemState>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub can_resolve_children: bool,
    #[serde(default)]
    pub busy: bool,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub sort_text: Option<String>,
    #[serde(default)]
    pub range: Option<Value>,
    #[serde(default)]
    pub error: Option<Value>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ExtTestCoverageCount {
    pub covered: u32,
    pub total: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ExtTestCoverageRange {
    pub start_line: u32,
    pub start_col: u32,
    pub end_line: u32,
    pub end_col: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ExtTestBranchCoverage {
    pub executed: u32,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub location: Option<ExtTestCoverageRange>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ExtTestStatementCoverage {
    pub executed: u32,
    pub location: ExtTestCoverageRange,
    #[serde(default)]
    pub branches: Vec<ExtTestBranchCoverage>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ExtTestDeclarationCoverage {
    pub name: String,
    pub executed: u32,
    pub location: ExtTestCoverageRange,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ExtTestDetailedCoverage {
    #[serde(default)]
    pub statements: Vec<ExtTestStatementCoverage>,
    #[serde(default)]
    pub declarations: Vec<ExtTestDeclarationCoverage>,
}

#[inline]
fn saturating_u32(val: u64) -> u32 {
    u32::try_from(val).unwrap_or(u32::MAX)
}

fn parse_executed_count(val: Option<&Value>) -> u32 {
    match val {
        Some(Value::Bool(true)) => 1,
        Some(Value::Bool(false)) => 0,
        Some(Value::Number(n)) => saturating_u32(n.as_u64().unwrap_or(0)),
        _ => 0,
    }
}

fn parse_coverage_range(val: Option<&Value>) -> Option<ExtTestCoverageRange> {
    let obj = val?.as_object()?;
    if let (Some(start), Some(end)) = (obj.get("start"), obj.get("end")) {
        let start_line = saturating_u32(start.get("line").and_then(Value::as_u64)?);
        let start_col = saturating_u32(start.get("character").and_then(Value::as_u64).unwrap_or(0));
        let end_line = end
            .get("line")
            .and_then(Value::as_u64)
            .map(saturating_u32)
            .unwrap_or(start_line);
        let end_col = saturating_u32(end.get("character").and_then(Value::as_u64).unwrap_or(0));
        return Some(ExtTestCoverageRange {
            start_line,
            start_col,
            end_line,
            end_col,
        });
    }
    if let Some(line) = obj.get("line").and_then(Value::as_u64) {
        let col = saturating_u32(obj.get("character").and_then(Value::as_u64).unwrap_or(0));
        let line = saturating_u32(line);
        return Some(ExtTestCoverageRange {
            start_line: line,
            start_col: col,
            end_line: line,
            end_col: col,
        });
    }
    if let Some(start_line) = obj.get("startLine").and_then(Value::as_u64) {
        let start_line = saturating_u32(start_line);
        let start_col = saturating_u32(obj.get("startCol").and_then(Value::as_u64).unwrap_or(0));
        let end_line = obj
            .get("endLine")
            .and_then(Value::as_u64)
            .map(saturating_u32)
            .unwrap_or(start_line);
        let end_col = saturating_u32(obj.get("endCol").and_then(Value::as_u64).unwrap_or(0));
        return Some(ExtTestCoverageRange {
            start_line,
            start_col,
            end_line,
            end_col,
        });
    }
    None
}

/// Parses VS Code `loadDetailedCoverage` results (either an array of `StatementCoverage` /
/// `DeclarationCoverage` items or an object containing `{ statements, declarations }`).
pub fn parse_detailed_coverage(val: &Value) -> ExtTestDetailedCoverage {
    let mut out = ExtTestDetailedCoverage::default();
    if let Some(obj) = val.as_object() {
        if let Some(stmts) = obj.get("statements").and_then(Value::as_array) {
            for s in stmts {
                if let Some(parsed) = parse_statement_cov(s) {
                    out.statements.push(parsed);
                }
            }
        }
        if let Some(decls) = obj.get("declarations").and_then(Value::as_array) {
            for d in decls {
                if let Some(parsed) = parse_declaration_cov(d) {
                    out.declarations.push(parsed);
                }
            }
        }
        if let Some(items) = obj.get("details").and_then(Value::as_array) {
            for item in items {
                push_mixed_detail_item(&mut out, item);
            }
        }
    } else if let Some(items) = val.as_array() {
        for item in items {
            push_mixed_detail_item(&mut out, item);
        }
    }
    out
}

fn push_mixed_detail_item(out: &mut ExtTestDetailedCoverage, item: &Value) {
    let kind = item.get("kind").and_then(Value::as_str).unwrap_or("");
    if kind.eq_ignore_ascii_case("declaration") || item.get("name").is_some() {
        if let Some(decl) = parse_declaration_cov(item) {
            out.declarations.push(decl);
        }
    } else if let Some(stmt) = parse_statement_cov(item) {
        out.statements.push(stmt);
    }
}

fn parse_statement_cov(val: &Value) -> Option<ExtTestStatementCoverage> {
    let location = parse_coverage_range(val.get("location").or_else(|| val.get("range")))?;
    let executed = parse_executed_count(val.get("executed").or_else(|| val.get("count")));
    let branches = val
        .get("branches")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .map(|b| ExtTestBranchCoverage {
                    executed: parse_executed_count(b.get("executed").or_else(|| b.get("count"))),
                    label: b.get("label").and_then(Value::as_str).map(ToString::to_string),
                    location: parse_coverage_range(b.get("location").or_else(|| b.get("range"))),
                })
                .collect()
        })
        .unwrap_or_default();
    Some(ExtTestStatementCoverage {
        executed,
        location,
        branches,
    })
}

fn parse_declaration_cov(val: &Value) -> Option<ExtTestDeclarationCoverage> {
    let name = val
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("<anonymous>")
        .to_string();
    let location = parse_coverage_range(val.get("location").or_else(|| val.get("range")))?;
    let executed = parse_executed_count(val.get("executed").or_else(|| val.get("count")));
    Some(ExtTestDeclarationCoverage {
        name,
        executed,
        location,
    })
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ExtTestFileCoverage {
    pub uri: String,
    #[serde(default)]
    pub statement_coverage: Option<ExtTestCoverageCount>,
    #[serde(default)]
    pub branch_coverage: Option<ExtTestCoverageCount>,
    #[serde(default)]
    pub declaration_coverage: Option<ExtTestCoverageCount>,
    #[serde(default)]
    pub raw: Value,
}

/// Structured options passed to [`ExtHostTestManager::request_run_tests_with_options`].
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ExtTestRunRequestOptions {
    #[serde(default)]
    pub include: Vec<String>,
    #[serde(default)]
    pub exclude: Vec<String>,
    #[serde(default)]
    pub profile_id: Option<String>,
    #[serde(default)]
    pub continuous: bool,
    /// VS Code `TestRunProfileKind`: `1` = Run, `2` = Debug, `3` = Coverage.
    #[serde(default = "default_profile_kind")]
    pub profile_kind: u8,
}

fn default_profile_kind() -> u8 {
    1
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ExtTestRunProfileInfo {
    pub id: String,
    pub controller_id: String,
    pub label: String,
    pub kind: u8,
    #[serde(default)]
    pub is_default: bool,
    #[serde(default)]
    pub tag: Option<String>,
    #[serde(default)]
    pub supports_continuous_run: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ExtTestResultRecord {
    pub test_id: String,
    pub state: String,
    #[serde(default)]
    pub duration: Option<u64>,
    #[serde(default)]
    pub messages: Vec<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ExtTestRunState {
    pub run_id: String,
    pub controller_id: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub persist: bool,
    #[serde(default)]
    pub is_ended: bool,
    #[serde(default)]
    pub results: HashMap<String, ExtTestResultRecord>,
    #[serde(default)]
    pub output: String,
    #[serde(default)]
    pub coverage: Vec<ExtTestFileCoverage>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ExtTestControllerState {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub items: Vec<ExtTestItemState>,
    #[serde(default)]
    pub profiles: HashMap<String, ExtTestRunProfileInfo>,
    #[serde(default)]
    pub is_disposed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum ExtTestEvent {
    ControllerCreated {
        id: String,
        label: String,
    },
    ControllerDisposed {
        id: String,
    },
    ItemsUpdated {
        controller_id: String,
        count: usize,
    },
    ProfileCreated {
        controller_id: String,
        profile_id: String,
        label: String,
    },
    ProfileDisposed {
        controller_id: String,
        profile_id: String,
    },
    RunCreated {
        run_id: String,
        controller_id: String,
    },
    TestStateUpdated {
        run_id: String,
        test_id: String,
        state: String,
    },
    RunOutputAppended {
        run_id: String,
        output: String,
    },
    RunEnded {
        run_id: String,
    },
    ResultsInvalidated {
        controller_id: String,
    },
    ItemPatched {
        controller_id: String,
        item_id: String,
    },
    CoverageAdded {
        run_id: String,
        uri: String,
    },
    RunCancelled {
        run_id: String,
    },
    DetailedCoverageLoaded {
        run_id: String,
        uri: String,
    },
}

pub type TestEventListener = Arc<dyn Fn(&ExtTestEvent) + Send + Sync>;

#[derive(Clone, Default)]
pub struct ExtHostTestManager {
    controllers: Arc<RwLock<HashMap<String, ExtTestControllerState>>>,
    runs: Arc<RwLock<HashMap<String, ExtTestRunState>>>,
    run_order: Arc<RwLock<Vec<String>>>,
    cancelled_runs: Arc<RwLock<HashSet<String>>>,
    detailed_coverage: Arc<RwLock<HashMap<(String, String), ExtTestDetailedCoverage>>>,
    listeners: Arc<RwLock<Vec<TestEventListener>>>,
    pending_events: Arc<RwLock<Vec<ExtTestEvent>>>,
    revision: Arc<AtomicU64>,
}

fn update_children_recursive(
    items: &mut [ExtTestItemState],
    parent_id: &str,
    new_children: &[ExtTestItemState],
) -> bool {
    for item in items.iter_mut() {
        if item.id == parent_id {
            item.children = new_children.to_vec();
            return true;
        }
        if update_children_recursive(&mut item.children, parent_id, new_children) {
            return true;
        }
    }
    false
}

fn patch_test_item_recursive(
    items: &mut [ExtTestItemState],
    target_id: &str,
    patch: &Value,
) -> bool {
    for item in items.iter_mut() {
        if item.id == target_id {
            if let Some(label) = patch.get("label").and_then(Value::as_str) {
                item.label = label.to_string();
            }
            if let Some(desc) = patch.get("description") {
                item.description = desc.as_str().map(str::to_string);
            }
            if let Some(st) = patch.get("sortText") {
                item.sort_text = st.as_str().map(str::to_string);
            }
            if let Some(busy) = patch.get("busy").and_then(Value::as_bool) {
                item.busy = busy;
            }
            if let Some(can_res) = patch.get("canResolveChildren").and_then(Value::as_bool) {
                item.can_resolve_children = can_res;
            }
            if let Some(tags) = patch.get("tags").and_then(Value::as_array) {
                item.tags = tags
                    .iter()
                    .filter_map(|t| {
                        t.as_str()
                            .or_else(|| t.get("id").and_then(Value::as_str))
                            .map(str::to_string)
                    })
                    .collect();
            }
            if let Some(range) = patch.get("range") {
                item.range = if range.is_null() {
                    None
                } else {
                    Some(range.clone())
                };
            }
            if let Some(err) = patch.get("error") {
                item.error = if err.is_null() {
                    None
                } else {
                    Some(err.clone())
                };
            }
            return true;
        }
        if patch_test_item_recursive(&mut item.children, target_id, patch) {
            return true;
        }
    }
    false
}

fn parse_coverage_count(v: Option<&Value>) -> Option<ExtTestCoverageCount> {
    let obj = v?.as_object()?;
    let covered = obj.get("covered").and_then(Value::as_u64)? as u32;
    let total = obj.get("total").and_then(Value::as_u64)? as u32;
    Some(ExtTestCoverageCount { covered, total })
}

impl ExtHostTestManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn revision(&self) -> u64 {
        self.revision.load(Ordering::SeqCst)
    }

    pub fn take_pending_events(&self) -> Vec<ExtTestEvent> {
        std::mem::take(&mut *self.pending_events.write())
    }

    pub fn on_test_event<F>(&self, listener: F)
    where
        F: Fn(&ExtTestEvent) + Send + Sync + 'static,
    {
        self.listeners.write().push(Arc::new(listener));
    }

    fn emit(&self, event: ExtTestEvent) {
        self.revision.fetch_add(1, Ordering::SeqCst);
        self.pending_events.write().push(event.clone());
        let listeners = self.listeners.read().clone();
        for cb in listeners {
            cb(&event);
        }
    }

    pub fn get_controller(&self, id: &str) -> Option<ExtTestControllerState> {
        self.controllers.read().get(id).cloned()
    }

    pub fn list_controllers(&self) -> Vec<ExtTestControllerState> {
        self.controllers
            .read()
            .values()
            .filter(|c| !c.is_disposed)
            .cloned()
            .collect()
    }

    pub fn get_run(&self, run_id: &str) -> Option<ExtTestRunState> {
        self.runs.read().get(run_id).cloned()
    }

    pub fn list_runs(&self) -> Vec<ExtTestRunState> {
        self.runs.read().values().cloned().collect()
    }

    /// Returns all known test runs in chronological creation order.
    pub fn list_runs_ordered(&self) -> Vec<ExtTestRunState> {
        let runs = self.runs.read();
        let order = self.run_order.read();
        order
            .iter()
            .filter_map(|id| runs.get(id).cloned())
            .collect()
    }

    /// Removes ended runs from history (active runs remain tracked).
    pub fn clear_ended_runs(&self) -> usize {
        let mut runs = self.runs.write();
        let mut order = self.run_order.write();
        let before = runs.len();
        let removed_ids: HashSet<String> = runs
            .iter()
            .filter(|(_, r)| r.is_ended)
            .map(|(id, _)| id.clone())
            .collect();
        runs.retain(|id, _| !removed_ids.contains(id));
        order.retain(|id| !removed_ids.contains(id));
        self.cancelled_runs
            .write()
            .retain(|id| !removed_ids.contains(id));
        self.detailed_coverage
            .write()
            .retain(|(rid, _), _| !removed_ids.contains(rid));
        let removed = before.saturating_sub(runs.len());
        if removed > 0 {
            self.revision.fetch_add(1, Ordering::SeqCst);
        }
        removed
    }

    pub fn is_run_cancelled(&self, run_id: &str) -> bool {
        self.cancelled_runs.read().contains(run_id)
    }

    pub fn cancel_run(&self, run_id: &str) -> Result<bool, String> {
        let changed = {
            let mut runs = self.runs.write();
            let run = runs
                .get_mut(run_id)
                .ok_or_else(|| format!("TestRun '{}' not found", run_id))?;
            if run.is_ended {
                return Ok(false);
            }
            run.is_ended = true;
            self.cancelled_runs.write().insert(run_id.to_string())
        };
        if changed {
            self.emit(ExtTestEvent::RunCancelled {
                run_id: run_id.to_string(),
            });
        }
        Ok(changed)
    }

    pub fn record_detailed_coverage(
        &self,
        run_id: &str,
        uri: &str,
        details: ExtTestDetailedCoverage,
    ) {
        self.detailed_coverage
            .write()
            .insert((run_id.to_string(), uri.to_string()), details);
        self.emit(ExtTestEvent::DetailedCoverageLoaded {
            run_id: run_id.to_string(),
            uri: uri.to_string(),
        });
    }

    pub fn get_detailed_coverage(
        &self,
        run_id: &str,
        uri: &str,
    ) -> Option<ExtTestDetailedCoverage> {
        self.detailed_coverage
            .read()
            .get(&(run_id.to_string(), uri.to_string()))
            .cloned()
    }

    pub fn latest_detailed_coverage_for_uri(&self, uri: &str) -> Option<ExtTestDetailedCoverage> {
        let order = self.run_order.read();
        let map = self.detailed_coverage.read();
        for rid in order.iter().rev() {
            if let Some(d) = map.get(&(rid.clone(), uri.to_string())) {
                return Some(d.clone());
            }
        }
        None
    }

    pub async fn request_cancel_test_run(
        &self,
        rpc_bridge: &RpcBridge,
        controller_id: &str,
        run_id: &str,
    ) -> Result<Value, String> {
        rpc_bridge
            .request(
                "tests.cancelTestRun",
                json!({
                    "controllerId": controller_id,
                    "runId": run_id,
                }),
                std::time::Duration::from_millis(500),
            )
            .await
    }

    pub async fn request_run_tests_with_options(
        &self,
        rpc_bridge: &RpcBridge,
        controller_id: &str,
        options: &ExtTestRunRequestOptions,
    ) -> Result<Value, String> {
        let mut req = serde_json::Map::new();
        if !options.include.is_empty() {
            req.insert("include".to_string(), json!(options.include));
        }
        if !options.exclude.is_empty() {
            req.insert("exclude".to_string(), json!(options.exclude));
        }
        if let Some(pid) = &options.profile_id {
            req.insert("profileId".to_string(), json!(pid));
        }
        req.insert("continuous".to_string(), json!(options.continuous));
        req.insert("kind".to_string(), json!(options.profile_kind));
        self.request_run_tests(rpc_bridge, controller_id, Value::Object(req))
            .await
    }

    pub async fn request_load_detailed_coverage(
        &self,
        rpc_bridge: &RpcBridge,
        controller_id: &str,
        run_id: &str,
        uri: &str,
        timeout: std::time::Duration,
    ) -> Result<Value, String> {
        rpc_bridge
            .request_cancellable(
                "tests.loadDetailedCoverage",
                json!({
                    "controllerId": controller_id,
                    "runId": run_id,
                    "uri": uri,
                }),
                timeout,
                None,
            )
            .await
    }

    pub fn handle_rpc_call(&self, method: &str, params: &Value) -> Result<Value, String> {
        match method {
            "tests.createController" => {
                let id = params
                    .get("id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "Missing test controller id".to_string())?
                    .to_string();
                let label = params
                    .get("label")
                    .and_then(|v| v.as_str())
                    .unwrap_or(&id)
                    .to_string();
                let ctrl = ExtTestControllerState {
                    id: id.clone(),
                    label: label.clone(),
                    items: Vec::new(),
                    profiles: HashMap::new(),
                    is_disposed: false,
                };
                self.controllers.write().insert(id.clone(), ctrl);
                self.emit(ExtTestEvent::ControllerCreated {
                    id: id.clone(),
                    label,
                });
                Ok(json!({ "created": true, "id": id }))
            }
            "tests.disposeController" => {
                let id = params
                    .get("id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "Missing test controller id".to_string())?;
                let disposed = {
                    let mut guard = self.controllers.write();
                    if let Some(ctrl) = guard.get_mut(id) {
                        if ctrl.is_disposed {
                            false
                        } else {
                            ctrl.is_disposed = true;
                            true
                        }
                    } else {
                        false
                    }
                };
                if disposed {
                    self.emit(ExtTestEvent::ControllerDisposed { id: id.to_string() });
                }
                Ok(json!({ "disposed": disposed, "id": id }))
            }
            "tests.updateItems" => {
                let controller_id = params
                    .get("controllerId")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "Missing controllerId".to_string())?;
                let parent_id = params.get("parentId").and_then(|v| v.as_str());
                let items: Vec<ExtTestItemState> = match params.get("items") {
                    Some(v) if !v.is_null() => serde_json::from_value(v.clone())
                        .map_err(|e| format!("Invalid test items: {}", e))?,
                    _ => Vec::new(),
                };

                {
                    let mut guard = self.controllers.write();
                    let ctrl = guard
                        .get_mut(controller_id)
                        .ok_or_else(|| format!("TestController '{}' not found", controller_id))?;
                    if ctrl.is_disposed {
                        return Err(format!("TestController '{}' is disposed", controller_id));
                    }
                    if let Some(pid) = parent_id {
                        if !update_children_recursive(&mut ctrl.items, pid, &items) {
                            return Err(format!("Parent test item '{}' not found", pid));
                        }
                    } else {
                        ctrl.items = items.clone();
                    }
                }

                self.emit(ExtTestEvent::ItemsUpdated {
                    controller_id: controller_id.to_string(),
                    count: items.len(),
                });
                Ok(json!({ "updated": true, "count": items.len() }))
            }
            "tests.createRunProfile" => {
                let controller_id = params
                    .get("controllerId")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "Missing controllerId".to_string())?;
                let profile_id = params
                    .get("id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "Missing profile id".to_string())?
                    .to_string();
                let label = params
                    .get("label")
                    .and_then(|v| v.as_str())
                    .unwrap_or(&profile_id)
                    .to_string();
                let kind = params.get("kind").and_then(|v| v.as_u64()).unwrap_or(1) as u8;
                let is_default = params
                    .get("isDefault")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let tag = params
                    .get("tag")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());
                let supports_continuous_run = params
                    .get("supportsContinuousRun")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);

                let profile = ExtTestRunProfileInfo {
                    id: profile_id.clone(),
                    controller_id: controller_id.to_string(),
                    label: label.clone(),
                    kind,
                    is_default,
                    tag,
                    supports_continuous_run,
                };

                {
                    let mut guard = self.controllers.write();
                    let ctrl = guard
                        .get_mut(controller_id)
                        .ok_or_else(|| format!("TestController '{}' not found", controller_id))?;
                    if ctrl.is_disposed {
                        return Err(format!("TestController '{}' is disposed", controller_id));
                    }
                    ctrl.profiles.insert(profile_id.clone(), profile);
                }

                self.emit(ExtTestEvent::ProfileCreated {
                    controller_id: controller_id.to_string(),
                    profile_id: profile_id.clone(),
                    label,
                });
                Ok(json!({ "created": true, "id": profile_id }))
            }
            "tests.disposeRunProfile" => {
                let controller_id = params
                    .get("controllerId")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "Missing controllerId".to_string())?;
                let profile_id = params
                    .get("id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "Missing profile id".to_string())?;

                let removed = {
                    let mut guard = self.controllers.write();
                    let ctrl = guard
                        .get_mut(controller_id)
                        .ok_or_else(|| format!("TestController '{}' not found", controller_id))?;
                    if ctrl.is_disposed {
                        return Err(format!("TestController '{}' is disposed", controller_id));
                    }
                    ctrl.profiles.remove(profile_id).is_some()
                };

                if removed {
                    self.emit(ExtTestEvent::ProfileDisposed {
                        controller_id: controller_id.to_string(),
                        profile_id: profile_id.to_string(),
                    });
                }
                Ok(json!({ "disposed": removed, "id": profile_id }))
            }
            "tests.createTestRun" => {
                let run_id = params
                    .get("runId")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "Missing runId".to_string())?
                    .to_string();
                let controller_id = params
                    .get("controllerId")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "Missing controllerId".to_string())?
                    .to_string();
                {
                    let guard = self.controllers.read();
                    let ctrl = guard
                        .get(&controller_id)
                        .ok_or_else(|| format!("TestController '{}' not found", controller_id))?;
                    if ctrl.is_disposed {
                        return Err(format!("TestController '{}' is disposed", controller_id));
                    }
                }
                let name = params
                    .get("name")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());
                let persist = params
                    .get("persist")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(true);

                let run = ExtTestRunState {
                    run_id: run_id.clone(),
                    controller_id: controller_id.clone(),
                    name,
                    persist,
                    is_ended: false,
                    results: HashMap::new(),
                    output: String::new(),
                    coverage: Vec::new(),
                };
                self.runs.write().insert(run_id.clone(), run);
                {
                    let mut order = self.run_order.write();
                    if !order.contains(&run_id) {
                        order.push(run_id.clone());
                    }
                }
                self.emit(ExtTestEvent::RunCreated {
                    run_id: run_id.clone(),
                    controller_id,
                });
                Ok(json!({ "created": true, "runId": run_id }))
            }
            "tests.updateTestState" => {
                let run_id = params
                    .get("runId")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "Missing runId".to_string())?;
                let test_id = params
                    .get("testId")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "Missing testId".to_string())?
                    .to_string();
                let state = params
                    .get("state")
                    .and_then(|v| v.as_str())
                    .unwrap_or("started")
                    .to_string();
                let duration = params.get("duration").and_then(|v| v.as_u64());
                let messages = match params.get("messages") {
                    Some(v) if !v.is_null() => v
                        .as_array()
                        .ok_or_else(|| "Invalid test messages: expected an array".to_string())?
                        .clone(),
                    _ => Vec::new(),
                };

                {
                    let mut runs = self.runs.write();
                    let run = runs
                        .get_mut(run_id)
                        .ok_or_else(|| format!("TestRun '{}' not found", run_id))?;
                    if run.is_ended {
                        return Err(format!("TestRun '{}' has already ended", run_id));
                    }
                    run.results.insert(
                        test_id.clone(),
                        ExtTestResultRecord {
                            test_id: test_id.clone(),
                            state: state.clone(),
                            duration,
                            messages,
                        },
                    );
                }

                self.emit(ExtTestEvent::TestStateUpdated {
                    run_id: run_id.to_string(),
                    test_id,
                    state,
                });
                Ok(json!({ "updated": true }))
            }
            "tests.appendRunOutput" => {
                let run_id = params
                    .get("runId")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "Missing runId".to_string())?;
                let output = params
                    .get("output")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                {
                    let mut runs = self.runs.write();
                    let run = runs
                        .get_mut(run_id)
                        .ok_or_else(|| format!("TestRun '{}' not found", run_id))?;
                    if run.is_ended {
                        return Err(format!("TestRun '{}' has already ended", run_id));
                    }
                    run.output.push_str(&output);
                }
                self.emit(ExtTestEvent::RunOutputAppended {
                    run_id: run_id.to_string(),
                    output,
                });
                Ok(json!({ "appended": true }))
            }
            "tests.endTestRun" => {
                let run_id = params
                    .get("runId")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "Missing runId".to_string())?;
                let controller_id = {
                    let runs = self.runs.read();
                    let run = runs
                        .get(run_id)
                        .ok_or_else(|| format!("TestRun '{}' not found", run_id))?;
                    if run.is_ended {
                        return Err(format!("TestRun '{}' has already ended", run_id));
                    }
                    run.controller_id.clone()
                };
                {
                    let controllers = self.controllers.read();
                    let ctrl = controllers
                        .get(&controller_id)
                        .ok_or_else(|| format!("TestController '{}' not found", controller_id))?;
                    if ctrl.is_disposed {
                        return Err(format!("TestController '{}' is disposed", controller_id));
                    }
                }
                {
                    let mut runs = self.runs.write();
                    let run = runs
                        .get_mut(run_id)
                        .ok_or_else(|| format!("TestRun '{}' not found", run_id))?;
                    if run.is_ended {
                        return Err(format!("TestRun '{}' has already ended", run_id));
                    }
                    run.is_ended = true;
                }
                self.emit(ExtTestEvent::RunEnded {
                    run_id: run_id.to_string(),
                });
                Ok(json!({ "ended": true, "runId": run_id }))
            }
            "tests.invalidateTestResults" => {
                let controller_id = params
                    .get("controllerId")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "Missing controllerId".to_string())?;
                {
                    let controllers = self.controllers.read();
                    let ctrl = controllers
                        .get(controller_id)
                        .ok_or_else(|| format!("TestController '{}' not found", controller_id))?;
                    if ctrl.is_disposed {
                        return Err(format!("TestController '{}' is disposed", controller_id));
                    }
                }
                self.emit(ExtTestEvent::ResultsInvalidated {
                    controller_id: controller_id.to_string(),
                });
                Ok(json!({ "invalidated": true }))
            }
            "tests.updateTestItem" => {
                let controller_id = params
                    .get("controllerId")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "Missing controllerId".to_string())?;
                let item_id = params
                    .get("id")
                    .or_else(|| params.get("itemId"))
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "Missing test item id".to_string())?;
                let patch = params.get("patch").unwrap_or(params);
                let patched = {
                    let mut guard = self.controllers.write();
                    let ctrl = guard
                        .get_mut(controller_id)
                        .ok_or_else(|| format!("TestController '{}' not found", controller_id))?;
                    if ctrl.is_disposed {
                        return Err(format!("TestController '{}' is disposed", controller_id));
                    }
                    patch_test_item_recursive(&mut ctrl.items, item_id, patch)
                };
                if patched {
                    self.emit(ExtTestEvent::ItemPatched {
                        controller_id: controller_id.to_string(),
                        item_id: item_id.to_string(),
                    });
                }
                Ok(json!({ "updated": patched, "id": item_id }))
            }
            "tests.addCoverage" => {
                let run_id = params
                    .get("runId")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "Missing runId".to_string())?;
                let cov_val = params.get("coverage").unwrap_or(params);
                let uri = cov_val
                    .get("uri")
                    .and_then(|v| {
                        v.as_str()
                            .or_else(|| v.get("path").and_then(Value::as_str))
                    })
                    .unwrap_or("")
                    .to_string();
                let entry = ExtTestFileCoverage {
                    uri: uri.clone(),
                    statement_coverage: parse_coverage_count(cov_val.get("statementCoverage")),
                    branch_coverage: parse_coverage_count(cov_val.get("branchCoverage")),
                    declaration_coverage: parse_coverage_count(cov_val.get("declarationCoverage")),
                    raw: cov_val.clone(),
                };
                {
                    let mut runs = self.runs.write();
                    let run = runs
                        .get_mut(run_id)
                        .ok_or_else(|| format!("TestRun '{}' not found", run_id))?;
                    if run.is_ended {
                        return Err(format!("TestRun '{}' has already ended", run_id));
                    }
                    run.coverage.retain(|c| c.uri != uri);
                    run.coverage.push(entry);
                }
                if let Some(inline_details) = cov_val
                    .get("detailedCoverage")
                    .or_else(|| cov_val.get("details"))
                {
                    let parsed = parse_detailed_coverage(inline_details);
                    if !parsed.statements.is_empty() || !parsed.declarations.is_empty() {
                        self.detailed_coverage
                            .write()
                            .insert((run_id.to_string(), uri.clone()), parsed);
                    }
                } else if cov_val.get("statements").is_some()
                    || cov_val.get("declarations").is_some()
                {
                    let parsed = parse_detailed_coverage(cov_val);
                    if !parsed.statements.is_empty() || !parsed.declarations.is_empty() {
                        self.detailed_coverage
                            .write()
                            .insert((run_id.to_string(), uri.clone()), parsed);
                    }
                }
                self.emit(ExtTestEvent::CoverageAdded {
                    run_id: run_id.to_string(),
                    uri: uri.clone(),
                });
                Ok(json!({ "added": true, "runId": run_id, "uri": uri }))
            }
            "tests.setDetailedCoverage" => {
                let run_id = params
                    .get("runId")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "Missing runId".to_string())?;
                let uri = params
                    .get("uri")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "Missing uri".to_string())?;
                if !self.runs.read().contains_key(run_id) {
                    return Err(format!("TestRun '{}' not found", run_id));
                }
                let payload = params
                    .get("details")
                    .or_else(|| params.get("detailedCoverage"))
                    .unwrap_or(params);
                let parsed = parse_detailed_coverage(payload);
                self.record_detailed_coverage(run_id, uri, parsed);
                Ok(json!({ "recorded": true, "runId": run_id, "uri": uri }))
            }
            "tests.cancelTestRun" => {
                let run_id = params
                    .get("runId")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "Missing runId".to_string())?;
                let cancelled = self.cancel_run(run_id)?;
                Ok(json!({ "cancelled": cancelled, "runId": run_id }))
            }
            _ => Err(format!("Unsupported test RPC method: {}", method)),
        }
    }

    pub async fn request_resolve_children(
        &self,
        rpc_bridge: &RpcBridge,
        controller_id: &str,
        item_id: Option<&str>,
    ) -> Result<Value, String> {
        rpc_bridge
            .request(
                "tests.resolveChildren",
                json!({
                    "controllerId": controller_id,
                    "providerId": controller_id,
                    "itemId": item_id,
                }),
                std::time::Duration::from_millis(500),
            )
            .await
            .map_err(|e| {
                if e.starts_with("RPC request 'tests.resolveChildren' timed out") {
                    "Timed out waiting for resolveChildren".to_string()
                } else {
                    e
                }
            })
    }

    pub async fn request_refresh_tests(
        &self,
        rpc_bridge: &RpcBridge,
        controller_id: &str,
    ) -> Result<Value, String> {
        rpc_bridge
            .request(
                "tests.refreshTests",
                json!({
                    "controllerId": controller_id,
                    "providerId": controller_id,
                }),
                std::time::Duration::from_millis(500),
            )
            .await
            .map_err(|e| {
                if e.starts_with("RPC request 'tests.refreshTests' timed out") {
                    "Timed out waiting for refreshTests".to_string()
                } else {
                    e
                }
            })
    }

    pub async fn request_run_tests(
        &self,
        rpc_bridge: &RpcBridge,
        controller_id: &str,
        request: Value,
    ) -> Result<Value, String> {
        rpc_bridge
            .request(
                "tests.runTests",
                json!({
                    "controllerId": controller_id,
                    "providerId": controller_id,
                    "request": request,
                }),
                std::time::Duration::from_millis(500),
            )
            .await
            .map_err(|e| {
                if e.starts_with("RPC request 'tests.runTests' timed out") {
                    "Timed out waiting for runTests".to_string()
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
    fn test_testing_manager_lifecycle() {
        let mgr = ExtHostTestManager::new();
        let events = Arc::new(Mutex::new(Vec::new()));
        let events_clone = events.clone();
        mgr.on_test_event(move |ev| {
            events_clone.lock().unwrap().push(ev.clone());
        });

        mgr.handle_rpc_call(
            "tests.createController",
            &json!({ "id": "rust-tests", "label": "Rust Tests" }),
        )
        .unwrap();
        mgr.handle_rpc_call(
            "tests.updateItems",
            &json!({
                "controllerId": "rust-tests",
                "items": [{ "id": "t1", "label": "test_a" }]
            }),
        )
        .unwrap();
        assert_eq!(mgr.get_controller("rust-tests").unwrap().items.len(), 1);

        mgr.handle_rpc_call(
            "tests.createRunProfile",
            &json!({
                "controllerId": "rust-tests",
                "id": "prof_1",
                "label": "Run",
                "kind": 1,
                "isDefault": true
            }),
        )
        .unwrap();
        mgr.handle_rpc_call(
            "tests.createTestRun",
            &json!({ "runId": "run_1", "controllerId": "rust-tests", "name": "CI" }),
        )
        .unwrap();
        mgr.handle_rpc_call(
            "tests.updateTestState",
            &json!({ "runId": "run_1", "testId": "t1", "state": "passed", "duration": 15 }),
        )
        .unwrap();
        mgr.handle_rpc_call(
            "tests.appendRunOutput",
            &json!({ "runId": "run_1", "output": "ok\n" }),
        )
        .unwrap();
        mgr.handle_rpc_call("tests.endTestRun", &json!({ "runId": "run_1" }))
            .unwrap();

        let run = mgr.get_run("run_1").unwrap();
        assert!(run.is_ended);
        assert_eq!(run.results["t1"].state, "passed");
        assert_eq!(run.output, "ok\n");

        mgr.handle_rpc_call("tests.disposeController", &json!({ "id": "rust-tests" }))
            .unwrap();
        assert!(mgr.list_controllers().is_empty());
        assert!(mgr
            .handle_rpc_call(
                "tests.updateItems",
                &json!({ "controllerId": "rust-tests", "items": [] }),
            )
            .is_err());
        assert_eq!(events.lock().unwrap().len(), 8);
    }

    #[tokio::test]
    async fn test_testing_request_roundtrip() {
        let mgr = ExtHostTestManager::new();
        let rpc = Arc::new(RpcBridge::new());
        let rpc_clone = rpc.clone();

        tokio::spawn(async move {
            tokio::task::yield_now().await;
            rpc_clone.handle_incoming_response(1, Some(json!({ "ran": true })), None);
        });

        let res = mgr
            .request_run_tests(&rpc, "rust-tests", json!({ "profileId": "prof_1" }))
            .await
            .unwrap();
        assert_eq!(res["ran"], true);
    }

    #[test]
    fn test_testing_malformed_items_and_post_lifecycle_guards() {
        let mgr = ExtHostTestManager::new();
        mgr.handle_rpc_call(
            "tests.createController",
            &json!({ "id": "c1", "label": "C1" }),
        )
        .unwrap();
        mgr.handle_rpc_call(
            "tests.updateItems",
            &json!({ "controllerId": "c1", "items": [{ "id": "t1", "label": "T1" }] }),
        )
        .unwrap();

        // Malformed items must return Err and preserve existing items.
        assert!(mgr
            .handle_rpc_call(
                "tests.updateItems",
                &json!({ "controllerId": "c1", "items": "not-an-array" }),
            )
            .is_err());
        assert_eq!(mgr.get_controller("c1").unwrap().items.len(), 1);

        mgr.handle_rpc_call(
            "tests.createRunProfile",
            &json!({ "controllerId": "c1", "id": "p1", "label": "Run", "kind": 1 }),
        )
        .unwrap();
        mgr.handle_rpc_call(
            "tests.createTestRun",
            &json!({ "runId": "r1", "controllerId": "c1" }),
        )
        .unwrap();
        assert!(mgr
            .handle_rpc_call(
                "tests.updateTestState",
                &json!({ "runId": "r1", "testId": "t1", "state": "failed", "messages": "bad" }),
            )
            .is_err());
        mgr.handle_rpc_call("tests.endTestRun", &json!({ "runId": "r1" }))
            .unwrap();
        let _ = mgr.take_pending_events();

        // Ending an already-ended run must return Err and not emit duplicate RunEnded.
        assert!(mgr
            .handle_rpc_call("tests.endTestRun", &json!({ "runId": "r1" }))
            .is_err());
        assert!(mgr.take_pending_events().is_empty());

        // Missing controller guards.
        assert!(mgr
            .handle_rpc_call(
                "tests.invalidateTestResults",
                &json!({ "controllerId": "missing" }),
            )
            .is_err());
        assert!(mgr
            .handle_rpc_call(
                "tests.disposeRunProfile",
                &json!({ "controllerId": "missing", "id": "p1" }),
            )
            .is_err());

        // Post-dispose controller guards.
        mgr.handle_rpc_call(
            "tests.createTestRun",
            &json!({ "runId": "r2", "controllerId": "c1" }),
        )
        .unwrap();
        mgr.handle_rpc_call("tests.disposeController", &json!({ "id": "c1" }))
            .unwrap();
        let _ = mgr.take_pending_events();

        assert!(mgr
            .handle_rpc_call(
                "tests.disposeRunProfile",
                &json!({ "controllerId": "c1", "id": "p1" }),
            )
            .is_err());
        assert!(mgr
            .handle_rpc_call(
                "tests.invalidateTestResults",
                &json!({ "controllerId": "c1" }),
            )
            .is_err());
        assert!(mgr
            .handle_rpc_call("tests.endTestRun", &json!({ "runId": "r2" }))
            .is_err());
        assert!(mgr.take_pending_events().is_empty());
    }

    #[test]
    fn test_detailed_coverage_cancel_and_run_history_ordering() {
        let mgr = ExtHostTestManager::new();
        mgr.handle_rpc_call(
            "tests.createController",
            &json!({ "id": "c1", "label": "Suite" }),
        )
        .unwrap();
        mgr.handle_rpc_call(
            "tests.createTestRun",
            &json!({ "runId": "r1", "controllerId": "c1", "name": "First" }),
        )
        .unwrap();
        mgr.handle_rpc_call(
            "tests.addCoverage",
            &json!({
                "runId": "r1",
                "coverage": {
                    "uri": "file:///repo/src/lib.rs",
                    "statementCoverage": { "covered": 3, "total": 4 },
                    "branchCoverage": { "covered": 1, "total": 2 },
                    "declarationCoverage": { "covered": 1, "total": 1 },
                    "details": [
                        {
                            "executed": 5,
                            "location": { "start": { "line": 10, "character": 0 }, "end": { "line": 10, "character": 20 } },
                            "branches": [
                                { "executed": 5, "label": "then" },
                                { "executed": 0, "label": "else" }
                            ]
                        },
                        {
                            "name": "compute",
                            "executed": 5,
                            "location": { "line": 9, "character": 0 }
                        }
                    ]
                }
            }),
        )
        .unwrap();
        let det = mgr
            .get_detailed_coverage("r1", "file:///repo/src/lib.rs")
            .unwrap();
        assert_eq!(det.statements.len(), 1);
        assert_eq!(det.statements[0].branches.len(), 2);
        assert_eq!(det.statements[0].branches[1].executed, 0);
        assert_eq!(det.declarations.len(), 1);
        assert_eq!(det.declarations[0].name, "compute");

        mgr.handle_rpc_call("tests.endTestRun", &json!({ "runId": "r1" }))
            .unwrap();
        mgr.handle_rpc_call(
            "tests.createTestRun",
            &json!({ "runId": "r2", "controllerId": "c1", "name": "Second" }),
        )
        .unwrap();
        let ordered: Vec<String> = mgr
            .list_runs_ordered()
            .into_iter()
            .map(|r| r.run_id)
            .collect();
        assert_eq!(ordered, vec!["r1", "r2"]);

        let cancel_res = mgr
            .handle_rpc_call("tests.cancelTestRun", &json!({ "runId": "r2" }))
            .unwrap();
        assert_eq!(cancel_res["cancelled"], true);
        assert!(mgr.is_run_cancelled("r2"));
        assert!(mgr.get_run("r2").unwrap().is_ended);

        assert_eq!(mgr.clear_ended_runs(), 2);
        assert!(mgr.list_runs_ordered().is_empty());

        // Oversized u64 line/column/executed values saturate to u32::MAX instead of wrapping
        let huge = parse_detailed_coverage(&json!([{
            "executed": u64::MAX,
            "location": {
                "start": { "line": 4_294_967_296u64, "character": 5_000_000_000u64 },
                "end": { "line": u64::MAX, "character": u64::MAX }
            }
        }]));
        assert_eq!(huge.statements.len(), 1);
        assert_eq!(huge.statements[0].executed, u32::MAX);
        assert_eq!(huge.statements[0].location.start_line, u32::MAX);
        assert_eq!(huge.statements[0].location.start_col, u32::MAX);
        assert_eq!(huge.statements[0].location.end_line, u32::MAX);
    }
}
