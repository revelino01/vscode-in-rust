//! Phase 2 Extension Host Production Wiring (`M2.2`, `M2.3`, `M2.4`) on `WorkbenchWindow`.
//!
//! Wires all previously disconnected Rust extension-host managers (`scm_manager`, `debug_manager`,
//! `task_manager`, `auth_manager`, `vfs_manager`, `comments_manager`), high-frequency workbench
//! handlers (`withProgress`, `setStatusBarMessage`, native dialogs, stateful QuickInput,
//! `TextEditor` decorations/actions, `Pseudoterminal`, `tabGroups`/`activeColorTheme`/`window.state`,
//! `onWillSaveTextDocument`, `on{Will,Did}{Create,Delete,Rename}Files`), and ALL VS Code manifest
//! contribution points via `ExtensionContributionRegistry`.

use super::*;
use rustcode_ext_host::auth::ExtAuthSessionInfo;
use rustcode_ext_host::comments::CommentThreadState;
use rustcode_ext_host::debug::{ExtDebugEvent, ExtDebugSessionState};
use rustcode_ext_host::manifest::{ExtensionContributionRegistry, LoadedExtension};
use rustcode_ext_host::tasks::ExtTaskEvent;
use rustcode_ext_host::terminal::ExtTerminalPtyEvent;
use rustcode_ext_host::vfs::{extract_uri_scheme, VfsEvent};
use rustcode_ext_host::window::{
    ExtColorTheme, ExtDialogKind, ExtTabGroupState, ExtTabState, ExtWindowEvent,
    ExtWindowFocusState,
};
use serde_json::{json, Value};

impl WorkbenchWindow {
    // ── M2.1 Activation & Deactivation Queues ───────────────────────────────

    pub fn queue_activation_event(&mut self, event: impl Into<String>) {
        let ev = event.into();
        if !ev.trim().is_empty() && !self.pending_activation_events.contains(&ev) {
            self.pending_activation_events.push(ev);
        }
    }

    pub fn take_pending_activation_events(&mut self) -> Vec<String> {
        std::mem::take(&mut self.pending_activation_events)
    }

    pub fn queue_extension_deactivation(&mut self, extension_id: impl Into<String>) {
        let id = extension_id.into();
        if !id.trim().is_empty() && !self.pending_deactivation_extension_ids.contains(&id) {
            self.pending_deactivation_extension_ids.push(id);
        }
    }

    pub fn take_pending_deactivations(&mut self) -> Vec<String> {
        std::mem::take(&mut self.pending_deactivation_extension_ids)
    }

    pub fn has_pending_ext_lifecycle_work(&self) -> bool {
        !self.pending_activation_events.is_empty()
            || !self.pending_deactivation_extension_ids.is_empty()
            || !self.pending_ext_debug_starts.is_empty()
    }

    /// Dispatch a custom URI (`vscode://...` / `rustcode://...` / `simple-browser://...`),
    /// routing built-in Simple Browser URIs directly and triggering `onUri` activation otherwise.
    pub fn dispatch_uri(&mut self, uri: &str) {
        if crate::webview::is_simple_browser_uri(uri) {
            self.open_simple_browser(Some(uri));
            return;
        }
        self.queue_activation_event("onUri");
        if let Some(bridge) = self.language_bridge.clone() {
            let uri_owned = uri.to_string();
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn(async move {
                    let _ = bridge
                        .rpc_bridge
                        .request(
                            "window.handleUri",
                            json!({ "uri": uri_owned }),
                            std::time::Duration::from_secs(3),
                        )
                        .await;
                });
            }
        }
    }

    /// Spawn a contributed terminal profile by ID, triggering `onTerminalProfile:<id>`.
    pub fn spawn_contributed_terminal_profile(&mut self, profile_id: &str) {
        self.queue_activation_event(format!("onTerminalProfile:{profile_id}"));
        if let Some(bridge) = self.language_bridge.clone() {
            let pid = profile_id.to_string();
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn(async move {
                    let _ = bridge
                        .rpc_bridge
                        .request(
                            "window.provideTerminalProfile",
                            json!({ "id": pid }),
                            std::time::Duration::from_secs(3),
                        )
                        .await;
                });
            }
        }
    }

    // ── M2.2: 1. ExtHostScmManager ──────────────────────────────────────────

    pub fn sync_scm_manager(&mut self) -> bool {
        let Some(bridge) = self.language_bridge.clone() else {
            return false;
        };
        let rev = bridge.scm_manager.revision();
        if rev == self.synced_scm_revision {
            return false;
        }
        let _events = bridge.scm_manager.take_pending_events();
        let providers = bridge.scm_manager.list_source_controls();

        // Remove stale SCM status bar commands
        for old_id in self.synced_scm_status_ids.drain() {
            self.view.status_bar.model.remove_item(&old_id);
        }
        for (p_idx, prov) in providers.iter().enumerate() {
            if prov.is_disposed {
                continue;
            }
            for (c_idx, cmd_val) in prov.status_bar_commands.iter().enumerate() {
                let text = cmd_val
                    .get("title")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim();
                if text.is_empty() {
                    continue;
                }
                let sb_id = format!("ext.scm.sb:{}:{p_idx}:{c_idx}", prov.id);
                let tooltip = cmd_val
                    .get("tooltip")
                    .and_then(|v| v.as_str())
                    .map(ToString::to_string);
                let command = cmd_val
                    .get("command")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string);
                self.view
                    .status_bar
                    .model
                    .set_item(crate::statusbar::StatusBarItem {
                        id: sb_id.clone(),
                        text: text.to_string(),
                        tooltip,
                        command,
                        alignment: crate::statusbar::StatusBarAlignment::Left,
                        priority: 90 - c_idx as i32,
                    });
                self.synced_scm_status_ids.insert(sb_id);
            }
        }

        self.view.scm_view.sync_ext_providers(providers);
        let native_total = self.view.scm_view.repo.staged.len()
            + self.view.scm_view.repo.changes.len()
            + self.view.scm_view.repo.untracked.len();
        let total = native_total + self.view.scm_view.ext_total_changes();
        let badge = if total > 0 { Some(total as u32) } else { None };
        self.view.activity_bar.set_badge("workbench.view.scm", badge);
        self.synced_scm_revision = rev;
        true
    }

    pub(super) fn execute_ext_or_builtin_command(
        &mut self,
        command: &str,
        arguments: Vec<Value>,
    ) {
        self.queue_activation_event(format!("onCommand:{command}"));
        let arg_val = if arguments.is_empty() {
            None
        } else {
            Some(Value::Array(arguments.clone()))
        };
        if let Some(bridge) = self.language_bridge.clone() {
            if bridge.is_js_command(command) {
                if let Ok(handle) = tokio::runtime::Handle::try_current() {
                    let cmd = command.to_string();
                    handle.spawn(async move {
                        let _ = bridge.request_execute_command(&cmd, arguments).await;
                    });
                }
                return;
            }
        }
        self.execute_command_from_dispatch_with_args(command, arg_val);
        self.handle_builtin_command_effects(command);
    }

    pub(super) fn handle_ext_scm_accept_input(&mut self, source_control_id: &str, value: &str) {
        let Some(bridge) = self.language_bridge.clone() else {
            return;
        };
        let _ = bridge.scm_manager.handle_rpc_call(
            "scm.updateInputBox",
            &json!({ "id": source_control_id, "value": value }),
        );
        if let Some(sc) = bridge.scm_manager.get_source_control(source_control_id) {
            if let Some(cmd_val) = sc.accept_input_command {
                if let Some(cmd) = cmd_val
                    .get("command")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                {
                    let args = cmd_val
                        .get("arguments")
                        .and_then(|v| v.as_array())
                        .cloned()
                        .unwrap_or_default();
                    self.execute_ext_or_builtin_command(cmd, args);
                    return;
                }
            }
        }
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let sc_id = source_control_id.to_string();
            let val = value.to_string();
            handle.spawn(async move {
                let _ = bridge
                    .scm_manager
                    .request_accept_input(&bridge.rpc_bridge, &sc_id, Some(&val))
                    .await;
            });
        }
    }

    // ── M2.2: 2. ExtHostDebugManager ────────────────────────────────────────

    pub fn sync_debug_manager(&mut self) -> bool {
        let Some(bridge) = self.language_bridge.clone() else {
            return false;
        };
        let rev = bridge.debug_manager.revision();
        if rev == self.synced_debug_revision {
            return false;
        }
        let events = bridge.debug_manager.take_pending_events();
        for ev in events {
            match ev {
                ExtDebugEvent::SessionStarted {
                    session_id,
                    session_type,
                    ..
                } => {
                    self.queue_activation_event("onDebug");
                    if !session_type.trim().is_empty() {
                        self.queue_activation_event(format!("onDebugResolve:{session_type}"));
                    }
                    if let Some(session) = bridge
                        .debug_manager
                        .list_sessions()
                        .into_iter()
                        .find(|s| s.id == session_id)
                    {
                        self.pending_ext_debug_starts.push(session);
                    }
                    self.view.debug_sidebar.on_session_started();
                    self.view.debug_toolbar.on_session_started(false);
                }
                ExtDebugEvent::SessionStopped { session_id } => {
                    self.pending_ext_debug_stops.push(Some(session_id));
                    if let Some(client) = self.dap_client.take() {
                        if let Ok(handle) = tokio::runtime::Handle::try_current() {
                            handle.spawn(async move {
                                let _ = client.disconnect(false).await;
                            });
                        }
                    }
                    self.view.debug_sidebar.on_session_terminated();
                    self.view.debug_toolbar.is_visible = false;
                    self.view.debug_toolbar.is_paused = false;
                }
                ExtDebugEvent::ConsoleAppended { value, new_line } => {
                    let text = if new_line && !value.ends_with('\n') {
                        format!("{value}\n")
                    } else {
                        value
                    };
                    self.view
                        .debug_sidebar
                        .append_console_output("console", &text);
                    self.view.debug_console.append_output("console", &text);
                }
                ExtDebugEvent::BreakpointsAdded { .. }
                | ExtDebugEvent::BreakpointsRemoved { .. } => {}
                _ => {}
            }
        }
        let sessions = bridge.debug_manager.list_sessions();
        let breakpoints = bridge.debug_manager.list_breakpoints();
        self.view
            .debug_sidebar
            .sync_ext_debug_state(sessions, &breakpoints);
        self.synced_debug_revision = rev;
        true
    }

    pub fn take_pending_ext_debug_starts(&mut self) -> Vec<ExtDebugSessionState> {
        std::mem::take(&mut self.pending_ext_debug_starts)
    }

    /// Wire `ExtHostDebugManager::set_custom_request_handler` to forward `debugSession.customRequest`
    /// straight to the active `DapClient`.
    pub(super) fn wire_debug_custom_request_handler(&self, client: Arc<DapClient>) {
        let Some(bridge) = &self.language_bridge else {
            return;
        };
        let rt_handle = tokio::runtime::Handle::try_current().ok();
        bridge.debug_manager.set_custom_request_handler(move |_sid, command, args| {
            let Some(handle) = &rt_handle else {
                return Err("No active async runtime for DAP customRequest".to_string());
            };
            let cmd = command.to_string();
            let arg_opt = if args.is_null() {
                None
            } else {
                Some(args.clone())
            };
            let c = Arc::clone(&client);
            tokio::task::block_in_place(|| {
                handle.block_on(async move {
                    c.send_request(&cmd, arg_opt)
                        .await
                        .map_err(|e| e.to_string())
                })
            })
        });
    }

    /// Resolve a debug session started via `vscode.debug.startDebugging`, querying registered
    /// `DebugConfigurationProvider`, `DebugAdapterDescriptorFactory`, and `DebugAdapterTrackerFactory`,
    /// then spawning/attaching the real `DapClient` when an executable descriptor is returned.
    pub async fn process_ext_debug_session_start(
        &mut self,
        session: ExtDebugSessionState,
    ) -> Result<(), String> {
        let Some(bridge) = self.language_bridge.clone() else {
            return Err("LanguageFeatureBridge not attached".to_string());
        };
        let folder_val = session
            .workspace_folder
            .as_ref()
            .map(|u| json!({ "uri": u }));
        let mut resolved_config = session.configuration.clone();

        // 1. Resolve debug configuration via registered DebugConfigurationProviders
        let providers: Vec<String> = bridge
            .debug_manager
            .list_configuration_providers()
            .into_iter()
            .filter(|p| p.debug_type == session.session_type || p.debug_type == "*")
            .map(|p| p.id)
            .collect();
        for pid in providers {
            if let Ok(updated) = bridge
                .debug_manager
                .request_resolve_debug_configuration(
                    &bridge.rpc_bridge,
                    &pid,
                    folder_val.clone(),
                    resolved_config.clone(),
                )
                .await
            {
                if updated.is_object() {
                    resolved_config = updated;
                }
            }
        }

        // 2. Ask DebugAdapterDescriptorFactory for adapter descriptor
        let session_payload = json!({
            "id": session.id,
            "type": session.session_type,
            "name": session.name,
            "configuration": resolved_config,
        });
        let factories: Vec<String> = bridge
            .debug_manager
            .list_adapter_factories()
            .into_iter()
            .filter(|f| f.debug_type == session.session_type || f.debug_type == "*")
            .map(|f| f.id)
            .collect();
        let mut descriptor: Option<Value> = None;
        for fid in factories {
            if let Ok(desc) = bridge
                .debug_manager
                .request_create_debug_adapter_descriptor(
                    &bridge.rpc_bridge,
                    &fid,
                    session_payload.clone(),
                )
                .await
            {
                if desc.is_object() {
                    descriptor = Some(desc);
                    break;
                }
            }
        }

        // 3. Attach registered DebugAdapterTrackerFactory trackers
        let trackers: Vec<String> = bridge
            .debug_manager
            .list_tracker_factories()
            .into_iter()
            .filter(|t| t.debug_type == session.session_type || t.debug_type == "*")
            .map(|t| t.id)
            .collect();
        for tid in trackers {
            let _ = bridge
                .debug_manager
                .request_create_debug_adapter_tracker(
                    &bridge.rpc_bridge,
                    &tid,
                    session_payload.clone(),
                    std::time::Duration::from_secs(2),
                )
                .await;
        }

        // 4. Spawn executable adapter descriptor into live DapClient if provided
        if let Some(desc) = descriptor {
            if let Some(command) = desc
                .get("command")
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
            {
                let args: Vec<String> = desc
                    .get("args")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|v| v.as_str().map(ToString::to_string))
                            .collect()
                    })
                    .unwrap_or_default();
                let arg_refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
                let cwd = desc
                    .get("options")
                    .and_then(|o| o.get("cwd"))
                    .and_then(|v| v.as_str())
                    .map(PathBuf::from)
                    .or_else(|| {
                        self.view
                            .workspace
                            .folders()
                            .first()
                            .map(|f| f.path.clone())
                    });
                let client = Arc::new(
                    DapClient::spawn_process(command, &arg_refs, cwd)
                        .map_err(|e| format!("Failed to spawn debug adapter '{command}': {e}"))?,
                );
                self.attach_dap_client(Arc::clone(&client));
                self.wire_debug_custom_request_handler(Arc::clone(&client));
                let _ = client
                    .initialize(InitializeRequestArguments {
                        client_id: Some("rustcode".to_string()),
                        client_name: Some("RustCode".to_string()),
                        adapter_id: session.session_type.clone(),
                        lines_start_at1: Some(true),
                        columns_start_at1: Some(true),
                        path_format: Some("path".to_string()),
                        supports_variable_type: Some(true),
                    })
                    .await;
                let req_kind = resolved_config
                    .get("request")
                    .and_then(|v| v.as_str())
                    .unwrap_or("launch");
                if req_kind.eq_ignore_ascii_case("attach") {
                    let _ = client.attach(resolved_config.clone()).await;
                } else {
                    let _ = client.launch(resolved_config.clone()).await;
                }
                let _ = client.configuration_done().await;
            }
        }
        Ok(())
    }

    // ── M2.2: 3. ExtHostTaskManager ─────────────────────────────────────────

    pub fn sync_task_manager(&mut self) -> bool {
        let Some(bridge) = self.language_bridge.clone() else {
            return false;
        };
        let rev = bridge.task_manager.revision();
        if rev == self.synced_task_revision {
            return false;
        }
        let events = bridge.task_manager.take_pending_events();
        for ev in events {
            match ev {
                ExtTaskEvent::TaskStarted { id, name, .. } => {
                    if let Some(exec_state) = bridge.task_manager.get_execution(&id) {
                        self.queue_activation_event(format!("onTaskType:{}", exec_state.task_type));
                        let ctx = self.build_task_variable_context();
                        let is_custom = exec_state
                            .definition
                            .get("execution")
                            .and_then(|e| e.get("kind"))
                            .and_then(|v| v.as_str())
                            .is_some_and(|k| k.eq_ignore_ascii_case("custom"));
                        if is_custom {
                            let ch_id = format!("task:ext:{id}");
                            self.view
                                .output_panel
                                .ensure_channel(&ch_id, &format!("Task - {name}"));
                            self.ext_task_custom_channels.insert(id.clone(), ch_id);
                            bridge
                                .task_manager
                                .notify_task_started(&bridge.rpc_bridge, &exec_state);
                        } else if let Ok(local_id) =
                            self.task_runner.start_ext_task(&exec_state, &ctx)
                        {
                            self.ext_task_exec_map.insert(id.clone(), local_id.clone());
                            self.ext_task_exec_reverse
                                .insert(local_id.clone(), id.clone());
                            bridge
                                .task_manager
                                .notify_task_started(&bridge.rpc_bridge, &exec_state);
                            if let Some(snap) = self.task_runner.execution_snapshot(&local_id) {
                                if let Some(tid) = snap.terminal_id.as_deref() {
                                    let bound = self
                                        .local_terminal_id_for_task_terminal(tid)
                                        .unwrap_or_else(|| tid.to_string());
                                    bridge.task_manager.bind_terminal(&id, bound);
                                }
                                if let Some(pid) = snap.process_id {
                                    let _ = bridge.task_manager.handle_rpc_call(
                                        "tasks.reportTaskProcessStart",
                                        &json!({ "id": id, "processId": pid }),
                                    );
                                    bridge.task_manager.notify_task_process_started(
                                        &bridge.rpc_bridge,
                                        &exec_state,
                                        pid,
                                    );
                                }
                            }
                        } else {
                            // Task has no shell/process command (e.g. CustomExecution or metadata-only):
                            // attach a dedicated output channel so CustomExecution writes stream cleanly.
                            let ch_id = format!("task:ext:{id}");
                            self.view
                                .output_panel
                                .ensure_channel(&ch_id, &format!("Task - {name}"));
                            self.ext_task_custom_channels.insert(id.clone(), ch_id);
                            bridge
                                .task_manager
                                .notify_task_started(&bridge.rpc_bridge, &exec_state);
                        }
                    }
                }
                ExtTaskEvent::CustomExecutionWrite { id, data } => {
                    let ch_id = self
                        .ext_task_custom_channels
                        .entry(id.clone())
                        .or_insert_with(|| {
                            let c = format!("task:ext:{id}");
                            self.view
                                .output_panel
                                .ensure_channel(&c, &format!("Task - {id}"));
                            c
                        })
                        .clone();
                    self.view.output_panel.append(&ch_id, &data);
                }
                ExtTaskEvent::CustomExecutionClose { id, exit_code } => {
                    if let Some(ch_id) = self.ext_task_custom_channels.remove(&id) {
                        let msg = match exit_code {
                            Some(code) => format!("\n * Custom task finished (exit code {code})\n"),
                            None => "\n * Custom task finished\n".to_string(),
                        };
                        self.view.output_panel.append(&ch_id, &msg);
                    }
                    if let Some(exec_state) = bridge.task_manager.get_execution(&id) {
                        bridge.task_manager.notify_task_process_ended(
                            &bridge.rpc_bridge,
                            &exec_state,
                            exit_code,
                        );
                        bridge
                            .task_manager
                            .notify_task_ended(&bridge.rpc_bridge, &exec_state);
                    }
                }
                ExtTaskEvent::TaskTerminated { id } => {
                    if let Some(local_id) = self.ext_task_exec_map.remove(&id) {
                        self.ext_task_exec_reverse.remove(&local_id);
                        let _ = self.task_runner.terminate_execution(&local_id);
                    }
                    self.ext_task_custom_channels.remove(&id);
                }
                _ => {}
            }
        }
        self.synced_task_revision = rev;
        true
    }

    pub(super) fn notify_ext_task_ended_if_mapped(
        &mut self,
        local_exec_id: &str,
        exit_code: Option<i32>,
    ) {
        let Some(ext_id) = self.ext_task_exec_reverse.remove(local_exec_id) else {
            return;
        };
        self.ext_task_exec_map.remove(&ext_id);
        let Some(bridge) = self.language_bridge.clone() else {
            return;
        };
        let code = exit_code.unwrap_or(0);
        let _ = bridge.task_manager.handle_rpc_call(
            "tasks.reportTaskProcessEnd",
            &json!({ "id": ext_id, "exitCode": code }),
        );
        if let Some(exec_state) = bridge.task_manager.get_execution(&ext_id) {
            bridge
                .task_manager
                .notify_task_process_ended(&bridge.rpc_bridge, &exec_state, exit_code);
            bridge
                .task_manager
                .notify_task_ended(&bridge.rpc_bridge, &exec_state);
        }
    }

    /// Fetch tasks from all registered extension `TaskProvider`s (triggering `onTaskType:<type>`).
    pub async fn fetch_extension_tasks(&mut self, task_type: Option<&str>) -> Vec<Value> {
        if let Some(ty) = task_type {
            self.queue_activation_event(format!("onTaskType:{ty}"));
        } else {
            let types: Vec<String> = self
                .task_runner
                .contributed_task_definitions
                .iter()
                .map(|d| d.task_type.clone())
                .collect();
            for ty in types {
                self.queue_activation_event(format!("onTaskType:{ty}"));
            }
        }
        let Some(bridge) = self.language_bridge.clone() else {
            return Vec::new();
        };
        bridge
            .task_manager
            .fetch_tasks_with_rpc(&bridge.rpc_bridge, task_type)
            .await
            .unwrap_or_default()
    }

    // ── M2.2: 4. ExtHostAuthManager ─────────────────────────────────────────

    pub fn sync_auth_manager(&mut self) -> bool {
        let Some(bridge) = self.language_bridge.clone() else {
            return false;
        };
        let rev = bridge.auth_manager.revision();
        if rev == self.synced_auth_revision {
            return false;
        }
        let _events = bridge.auth_manager.take_pending_events();
        let total_sessions: usize = bridge
            .auth_manager
            .list_providers()
            .iter()
            .map(|p| bridge.auth_manager.list_sessions(&p.id).len())
            .sum();
        let badge = if total_sessions > 0 {
            Some(total_sessions as u32)
        } else {
            None
        };
        self.view
            .activity_bar
            .set_badge("workbench.view.accounts", badge);
        self.synced_auth_revision = rev;
        true
    }

    /// Summary of registered & contributed authentication providers `(id, label, session_count)`.
    pub fn accounts_summary(&self) -> Vec<(String, String, usize)> {
        let mut out: Vec<(String, String, usize)> = Vec::new();
        if let Some(bridge) = &self.language_bridge {
            for p in bridge.auth_manager.list_providers() {
                let count = bridge.auth_manager.list_sessions(&p.id).len();
                out.push((p.id, p.label, count));
            }
        }
        for c in &self.contributed_auth_providers {
            if !out.iter().any(|(id, _, _)| id == &c.id) {
                out.push((c.id.clone(), c.label.clone(), 0));
            }
        }
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    /// Resolve an authentication session for `provider_id`, triggering `onAuthenticationRequest:<id>`.
    pub async fn request_auth_session(
        &mut self,
        provider_id: &str,
        scopes: &[String],
        options: Value,
    ) -> Result<Option<ExtAuthSessionInfo>, String> {
        self.queue_activation_event(format!("onAuthenticationRequest:{provider_id}"));
        let Some(bridge) = self.language_bridge.clone() else {
            return Err("LanguageFeatureBridge not attached".to_string());
        };
        let session = bridge
            .auth_manager
            .get_session_with_rpc(&bridge.rpc_bridge, provider_id, scopes, &options)
            .await?;
        let _ = self.sync_auth_manager();
        Ok(session)
    }

    /// Open a QuickPick summarizing registered Accounts & Authentication providers.
    pub fn show_accounts_quick_pick(&mut self) {
        let summary = self.accounts_summary();
        let items: Vec<Value> = if summary.is_empty() {
            vec![json!({
                "label": "No accounts signed in",
                "description": "Install an authentication extension to sign in"
            })]
        } else {
            summary
                .into_iter()
                .map(|(id, label, count)| {
                    json!({
                        "label": label,
                        "description": if count > 0 {
                            format!("{id} ({count} active session(s))")
                        } else {
                            format!("{id} (signed out)")
                        },
                        "providerId": id,
                    })
                })
                .collect()
        };
        self.view.prompt_overlay.open_local_quick_pick(
            "local:accounts",
            Some("Accounts".to_string()),
            Some("Select an account or authentication provider".to_string()),
            items,
        );
    }

    // ── M2.2: 5. ExtHostVfsManager ──────────────────────────────────────────

    pub fn sync_vfs_manager(&mut self) -> bool {
        let Some(bridge) = self.language_bridge.clone() else {
            return false;
        };
        let rev = bridge.vfs_manager.revision();
        if rev == self.synced_vfs_revision {
            return false;
        }
        let events = bridge.vfs_manager.take_pending_events();
        let mut uris_to_reload: Vec<String> = Vec::new();
        for ev in events {
            match ev {
                VfsEvent::TextDocumentContentChanged { uri } => {
                    uris_to_reload.push(uri);
                }
                VfsEvent::FilesChanged { changes, .. } => {
                    for ch in changes {
                        if ch.change_type == 1 || ch.change_type == 2 {
                            uris_to_reload.push(ch.uri);
                        }
                    }
                }
                _ => {}
            }
        }
        for uri in uris_to_reload {
            let is_clean_open = self
                .view
                .editor_area
                .any_editor_for_uri(&uri)
                .is_some_and(|ed| !ed.is_dirty());
            if is_clean_open {
                if let Ok(handle) = tokio::runtime::Handle::try_current() {
                    if handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread {
                        let b = Arc::clone(&bridge);
                        let u = uri.clone();
                        let loaded = tokio::task::block_in_place(|| {
                            handle.block_on(async move {
                                if b.vfs_manager.has_text_content_scheme(&u) {
                                    b.vfs_manager
                                        .request_provide_text_document_content(&b.rpc_bridge, &u)
                                        .await
                                } else if b.vfs_manager.has_file_system_scheme(&u) {
                                    b.vfs_manager
                                        .request_read_file(&b.rpc_bridge, &u)
                                        .await
                                        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
                                } else {
                                    Err("no provider".to_string())
                                }
                            })
                        });
                        if let Ok(new_text) = loaded {
                            self.view.editor_area.for_each_editor_for_uri_mut(&uri, |ed| {
                                *ed.buffer.write() = rustcode_editor::PieceTable::from_str(&new_text);
                                if let Some(doc) = &ed.document {
                                    let mut d = doc.write();
                                    d.is_dirty = false;
                                    d.saved_version_id = d.version_id;
                                }
                            });
                            self.view.editor_area.sync_dirty_states();
                        }
                    }
                }
            }
        }
        self.synced_vfs_revision = rev;
        true
    }

    /// Open a custom-scheme URI via `ExtHostVfsManager` (`registerFileSystemProvider` /
    /// `registerTextDocumentContentProvider`), activating `onFileSystem:<scheme>` and opening
    /// the document in the editor area (read-only when appropriate).
    pub async fn open_vfs_uri(&mut self, uri: &str, is_preview: bool) -> Result<bool, String> {
        let scheme = extract_uri_scheme(uri)
            .ok_or_else(|| format!("URI '{uri}' does not have a valid custom scheme"))?;
        self.queue_activation_event(format!("onFileSystem:{scheme}"));
        let bridge = self
            .language_bridge
            .clone()
            .ok_or_else(|| "LanguageFeatureBridge not attached".to_string())?;

        let (content, is_readonly) = if bridge.vfs_manager.has_file_system_scheme(uri) {
            let ro = bridge
                .vfs_manager
                .get_file_system_provider(&scheme)
                .is_some_and(|p| p.is_readonly);
            let bytes = bridge
                .vfs_manager
                .request_read_file(&bridge.rpc_bridge, uri)
                .await?;
            (String::from_utf8_lossy(&bytes).into_owned(), ro)
        } else if bridge.vfs_manager.has_text_content_scheme(uri) {
            let text = bridge
                .vfs_manager
                .request_provide_text_document_content(&bridge.rpc_bridge, uri)
                .await?;
            (text, true)
        } else {
            return Err(format!("No VFS or text content provider registered for scheme '{scheme}'"));
        };

        let title = self.format_resource_label(uri).unwrap_or_else(|| {
            uri.rsplit('/')
                .next()
                .filter(|s| !s.is_empty())
                .unwrap_or(uri)
                .to_string()
        });
        self.open_file(uri, &title, &content, is_preview);
        if is_readonly {
            self.readonly_vfs_uris.insert(uri.to_string());
        }
        Ok(true)
    }

    /// Save an open custom-scheme editor buffer back through `ExtHostVfsManager::request_write_file`.
    pub async fn save_vfs_uri(&mut self, uri: &str) -> Result<bool, String> {
        let bridge = self
            .language_bridge
            .clone()
            .ok_or_else(|| "LanguageFeatureBridge not attached".to_string())?;
        if !bridge.vfs_manager.has_file_system_scheme(uri) {
            return Err(format!("No writable FileSystemProvider for '{uri}'"));
        }
        let content = self
            .view
            .editor_area
            .any_editor_for_uri(uri)
            .map(|ed| ed.text())
            .ok_or_else(|| format!("Editor for '{uri}' is not open"))?;
        bridge
            .vfs_manager
            .request_write_file(&bridge.rpc_bridge, uri, content.as_bytes(), true, true)
            .await?;
        self.view.editor_area.for_each_editor_for_uri_mut(uri, |ed| {
            if let Some(doc) = &ed.document {
                let mut d = doc.write();
                d.is_dirty = false;
                d.saved_version_id = d.version_id;
            }
        });
        self.view.editor_area.sync_dirty_states();
        bridge.did_save_document_sync(uri);
        Ok(true)
    }

    pub async fn vfs_stat(&mut self, uri: &str) -> Result<Value, String> {
        if let Some(scheme) = extract_uri_scheme(uri) {
            self.queue_activation_event(format!("onFileSystem:{scheme}"));
        }
        let bridge = self
            .language_bridge
            .clone()
            .ok_or_else(|| "LanguageFeatureBridge not attached".to_string())?;
        bridge.vfs_manager.request_stat(&bridge.rpc_bridge, uri).await
    }

    pub async fn vfs_read_directory(&mut self, uri: &str) -> Result<Value, String> {
        if let Some(scheme) = extract_uri_scheme(uri) {
            self.queue_activation_event(format!("onFileSystem:{scheme}"));
        }
        let bridge = self
            .language_bridge
            .clone()
            .ok_or_else(|| "LanguageFeatureBridge not attached".to_string())?;
        bridge
            .vfs_manager
            .request_read_directory(&bridge.rpc_bridge, uri)
            .await
    }

    pub async fn vfs_create_directory(&mut self, uri: &str) -> Result<Value, String> {
        if let Some(scheme) = extract_uri_scheme(uri) {
            self.queue_activation_event(format!("onFileSystem:{scheme}"));
        }
        let bridge = self
            .language_bridge
            .clone()
            .ok_or_else(|| "LanguageFeatureBridge not attached".to_string())?;
        bridge
            .vfs_manager
            .request_create_directory(&bridge.rpc_bridge, uri)
            .await
    }

    pub async fn vfs_delete(&mut self, uri: &str, recursive: bool) -> Result<Value, String> {
        if let Some(scheme) = extract_uri_scheme(uri) {
            self.queue_activation_event(format!("onFileSystem:{scheme}"));
        }
        let bridge = self
            .language_bridge
            .clone()
            .ok_or_else(|| "LanguageFeatureBridge not attached".to_string())?;
        bridge
            .vfs_manager
            .request_delete(&bridge.rpc_bridge, uri, recursive)
            .await
    }

    pub async fn vfs_rename(
        &mut self,
        old_uri: &str,
        new_uri: &str,
        overwrite: bool,
    ) -> Result<Value, String> {
        if let Some(scheme) = extract_uri_scheme(old_uri) {
            self.queue_activation_event(format!("onFileSystem:{scheme}"));
        }
        let bridge = self
            .language_bridge
            .clone()
            .ok_or_else(|| "LanguageFeatureBridge not attached".to_string())?;
        bridge
            .vfs_manager
            .request_rename(&bridge.rpc_bridge, old_uri, new_uri, overwrite)
            .await
    }

    pub async fn vfs_copy(
        &mut self,
        source_uri: &str,
        dest_uri: &str,
        overwrite: bool,
    ) -> Result<Value, String> {
        if let Some(scheme) = extract_uri_scheme(source_uri) {
            self.queue_activation_event(format!("onFileSystem:{scheme}"));
        }
        let bridge = self
            .language_bridge
            .clone()
            .ok_or_else(|| "LanguageFeatureBridge not attached".to_string())?;
        bridge
            .vfs_manager
            .request_copy(&bridge.rpc_bridge, source_uri, dest_uri, overwrite)
            .await
    }

    // ── M2.3: Comments, Window Events, Progress, Dialogs, QuickInput, TextEditor ─

    pub fn sync_comments_manager(&mut self) -> bool {
        let Some(bridge) = self.language_bridge.clone() else {
            return false;
        };
        let rev = bridge.comments_manager.revision();
        if rev == self.synced_comments_revision {
            return false;
        }
        let _events = bridge.comments_manager.take_pending_events();
        let all_threads = bridge.comments_manager.list_threads();
        self.synced_comment_threads = all_threads;
        self.apply_comments_to_open_editors();
        self.synced_comments_revision = rev;
        true
    }

    pub fn comment_threads_for_uri(&self, uri: &str) -> Vec<CommentThreadState> {
        self.synced_comment_threads
            .iter()
            .filter(|t| t.uri == uri)
            .cloned()
            .collect()
    }

    pub fn all_comment_threads(&self) -> &[CommentThreadState] {
        &self.synced_comment_threads
    }

    pub(super) fn apply_comments_to_open_editors(&mut self) {
        let uris: Vec<String> = self.view.editor_area.editors.keys().cloned().collect();
        for uri in uris {
            let mapped: Vec<rustcode_editor::EditorCommentThread> = self
                .synced_comment_threads
                .iter()
                .filter(|t| t.uri == uri)
                .map(|t| {
                    let line = t
                        .range
                        .as_ref()
                        .and_then(|r| {
                            r.get("start")
                                .and_then(|s| s.get("line"))
                                .or_else(|| r.get("line"))
                                .and_then(Value::as_u64)
                        })
                        .unwrap_or(0) as usize;
                    let first = t.comments.first();
                    let author = first
                        .map(|c| c.author.name.clone())
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| "Comment".to_string());
                    let body = first
                        .map(|c| match &c.body {
                            Value::String(s) => s.clone(),
                            Value::Object(obj) => obj
                                .get("value")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string(),
                            other => other.to_string(),
                        })
                        .unwrap_or_default();
                    rustcode_editor::EditorCommentThread {
                        id: t.id.clone(),
                        controller_id: t.controller_id.clone(),
                        line,
                        label: t.label.clone(),
                        author,
                        body,
                        comment_count: t.comments.len(),
                        collapsed: t.collapsible_state == 0,
                    }
                })
                .collect();
            self.view.editor_area.for_each_editor_for_uri_mut(&uri, |ed| {
                ed.set_comment_threads(mapped.clone());
            });
        }
    }

    pub(super) fn apply_decorations_to_open_editors(&mut self) {
        let parsed_types: Vec<(String, rustcode_editor::DecorationTypeOptions)> = self
            .active_decoration_types
            .iter()
            .map(|(k, v)| {
                (
                    k.clone(),
                    rustcode_editor::DecorationTypeOptions::from_vscode_json(v),
                )
            })
            .collect();
        let uris: Vec<String> = self.view.editor_area.editors.keys().cloned().collect();
        for uri in uris {
            let per_type: Vec<(String, Vec<rustcode_editor::EditorDecorationItem>)> = self
                .pending_editor_decorations
                .get(&uri)
                .map(|m| {
                    m.iter()
                        .map(|(k, vals)| {
                            (
                                k.clone(),
                                rustcode_editor::EditorDecorationItem::parse_vscode_ranges_or_options(
                                    vals,
                                ),
                            )
                        })
                        .collect()
                })
                .unwrap_or_default();
            self.view.editor_area.for_each_editor_for_uri_mut(&uri, |ed| {
                ed.clear_all_decorations();
                for (k, opts) in &parsed_types {
                    ed.set_decoration_type(k.clone(), opts.clone());
                }
                for (k, items) in &per_type {
                    ed.set_decorations(k.clone(), items.clone());
                }
            });
        }
    }

    pub fn active_decoration_type_options(&self, key: &str) -> Option<&Value> {
        self.active_decoration_types.get(key)
    }

    pub fn editor_decorations_for_uri(&self, uri: &str) -> Option<&HashMap<String, Vec<Value>>> {
        self.pending_editor_decorations.get(uri)
    }

    pub(super) fn process_ext_window_events(&mut self, bridge: &Arc<LanguageFeatureBridge>) {
        let events = bridge.window_manager.take_pending_events();
        for ev in events {
            match ev {
                ExtWindowEvent::ProgressStarted { .. }
                | ExtWindowEvent::ProgressReported { .. }
                | ExtWindowEvent::ProgressEnded { .. } => {
                    self.sync_window_progress(bridge);
                }
                ExtWindowEvent::QuickInputChanged { .. } => {
                    let inputs = bridge.window_manager.list_quick_inputs();
                    self.view.prompt_overlay.sync_quick_inputs(&inputs);
                }
                ExtWindowEvent::DecorationTypeCreated { key, options } => {
                    self.active_decoration_types.insert(key, options);
                    self.apply_decorations_to_open_editors();
                }
                ExtWindowEvent::DecorationTypeDisposed { key } => {
                    self.active_decoration_types.remove(&key);
                    for map in self.pending_editor_decorations.values_mut() {
                        map.remove(&key);
                    }
                    self.apply_decorations_to_open_editors();
                }
                ExtWindowEvent::EditorDecorationsUpdated {
                    uri,
                    decoration_type_key,
                    ..
                } => {
                    let entries = bridge.window_manager.decorations_for_uri(&uri);
                    let ranges = entries
                        .into_iter()
                        .find(|e| e.decoration_type_key == decoration_type_key)
                        .map(|e| e.ranges_or_options)
                        .unwrap_or_default();
                    let entry = self
                        .pending_editor_decorations
                        .entry(uri)
                        .or_default();
                    if ranges.is_empty() {
                        entry.remove(&decoration_type_key);
                    } else {
                        entry.insert(decoration_type_key, ranges);
                    }
                    self.apply_decorations_to_open_editors();
                }
                ExtWindowEvent::TextEditorRevealRequested {
                    uri,
                    range,
                    reveal_type,
                    ..
                } => {
                    let start_line = range
                        .get("start")
                        .and_then(|s| s.get("line"))
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0) as usize;
                    let start_col = range
                        .get("start")
                        .and_then(|s| s.get("character"))
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0) as usize;
                    let end_line = range
                        .get("end")
                        .and_then(|s| s.get("line"))
                        .and_then(|v| v.as_u64())
                        .unwrap_or(start_line as u64) as usize;
                    let end_col = range
                        .get("end")
                        .and_then(|s| s.get("character"))
                        .and_then(|v| v.as_u64())
                        .unwrap_or(start_col as u64) as usize;
                    let reveal_range = Range::new(
                        Position::new(start_line, start_col),
                        Position::new(end_line, end_col),
                    );
                    self.view.editor_area.for_each_editor_for_uri_mut(&uri, |ed| {
                        ed.reveal_range(reveal_range, reveal_type);
                    });
                }
                ExtWindowEvent::TextEditorSnippetRequested {
                    uri,
                    snippet,
                    location,
                    ..
                } => {
                    let loc_range = location.as_ref().and_then(|loc| {
                        if let (Some(s), Some(e)) = (loc.get("start"), loc.get("end")) {
                            let sl = s.get("line")?.as_u64()? as usize;
                            let sc = s.get("character")?.as_u64()? as usize;
                            let el = e.get("line")?.as_u64()? as usize;
                            let ec = e.get("character")?.as_u64()? as usize;
                            Some(Range::new(Position::new(sl, sc), Position::new(el, ec)))
                        } else {
                            let line = loc.get("line")?.as_u64()? as usize;
                            let col = loc.get("character")?.as_u64()? as usize;
                            let pos = Position::new(line, col);
                            Some(Range::new(pos, pos))
                        }
                    });
                    self.view.editor_area.for_each_editor_for_uri_mut(&uri, |ed| {
                        let _ = ed.insert_snippet_at(&snippet, loc_range);
                    });
                }
                ExtWindowEvent::TextEditorEolChanged { uri, eol, .. } => {
                    let target_eol = if eol == 2 {
                        EndOfLine::Crlf
                    } else {
                        EndOfLine::Lf
                    };
                    self.view.editor_area.for_each_editor_for_uri_mut(&uri, |ed| {
                        let _ = ed.set_end_of_line(target_eol);
                    });
                }
                ExtWindowEvent::TextEditorSelectionsChanged {
                    uri, selections, ..
                } => {
                    if let Some(arr) = selections.as_array() {
                        let ranges: Vec<(Position, Position)> = arr
                            .iter()
                            .filter_map(|sel| {
                                let anchor = sel.get("anchor").or_else(|| sel.get("start"))?;
                                let active = sel.get("active").or_else(|| sel.get("end"))?;
                                let al = anchor.get("line")?.as_u64()? as usize;
                                let ac = anchor.get("character")?.as_u64()? as usize;
                                let bl = active.get("line")?.as_u64()? as usize;
                                let bc = active.get("character")?.as_u64()? as usize;
                                Some((Position::new(al, ac), Position::new(bl, bc)))
                            })
                            .collect();
                        if !ranges.is_empty() {
                            self.view.editor_area.for_each_editor_for_uri_mut(&uri, |ed| {
                                ed.set_selections_ranges(ranges.clone());
                            });
                        }
                    }
                }
                ExtWindowEvent::TextEditorOptionsChanged { uri, options, .. } => {
                    let tab_size = options
                        .get("tabSize")
                        .and_then(|v| v.as_u64())
                        .map(|n| n.clamp(1, 16) as usize);
                    let insert_spaces = options.get("insertSpaces").and_then(|v| v.as_bool());
                    self.view.editor_area.for_each_editor_for_uri_mut(&uri, |ed| {
                        if let Some(ts) = tab_size {
                            ed.tab_size = ts;
                        }
                        if let Some(is) = insert_spaces {
                            ed.insert_spaces = is;
                        }
                    });
                }
                ExtWindowEvent::CloseTabsRequested { tabs } => {
                    for tab_val in tabs {
                        if let Some(uri) = tab_val
                            .get("uri")
                            .or_else(|| tab_val.get("input").and_then(|i| i.get("uri")))
                            .and_then(|v| v.as_str())
                        {
                            let matches: Vec<(usize, usize)> = self
                                .view
                                .editor_area
                                .model
                                .groups
                                .iter()
                                .flat_map(|g| {
                                    g.tabs
                                        .iter()
                                        .enumerate()
                                        .filter(|(_, t)| t.uri == uri)
                                        .map(move |(idx, _)| (g.id, idx))
                                })
                                .collect();
                            for (gid, idx) in matches.into_iter().rev() {
                                let _ = self.view.editor_area.close_tab_in_group(gid, idx);
                            }
                        }
                    }
                }
                ExtWindowEvent::DialogRequested { id, kind, options } => {
                    self.handle_ext_dialog_request(bridge, &id, kind, &options);
                }
                _ => {}
            }
        }
        self.sync_window_progress(bridge);
    }

    fn sync_window_progress(&mut self, bridge: &LanguageFeatureBridge) {
        let active = bridge.window_manager.active_progress();
        self.view.notifications.sync_progress(&active);

        // Project Window-location (10) progress into the status bar
        let window_prog = active.iter().find(|p| {
            !p.completed
                && !p.cancelled
                && (p.location.as_u64() == Some(10)
                    || p.location
                        .as_str()
                        .is_some_and(|s| s == "10" || s.eq_ignore_ascii_case("window")))
        });
        if let Some(prog) = window_prog {
            let label = match (prog.title.as_deref(), prog.message.as_deref()) {
                (Some(t), Some(m)) if !m.is_empty() => format!("$(sync~spin) {t}: {m}"),
                (Some(t), _) => format!("$(sync~spin) {t}"),
                (None, Some(m)) if !m.is_empty() => format!("$(sync~spin) {m}"),
                _ => "$(sync~spin) Working...".to_string(),
            };
            self.view
                .status_bar
                .model
                .set_item(crate::statusbar::StatusBarItem {
                    id: "workbench.status.extProgress".to_string(),
                    text: label,
                    tooltip: prog.title.clone(),
                    command: None,
                    alignment: crate::statusbar::StatusBarAlignment::Left,
                    priority: 50,
                });
        } else {
            self.view
                .status_bar
                .model
                .remove_item("workbench.status.extProgress");
        }
    }

    fn handle_ext_dialog_request(
        &mut self,
        bridge: &LanguageFeatureBridge,
        id: &str,
        kind: ExtDialogKind,
        options: &Value,
    ) {
        // Only handle if not already resolved by an installed DialogResponder
        let pending = bridge
            .window_manager
            .active_dialogs()
            .into_iter()
            .any(|d| d.id == id && !d.resolved);
        if !pending {
            return;
        }
        let default_dir = options
            .get("defaultUri")
            .and_then(|v| v.as_str())
            .map(rustcode_platform::file_uri_to_path)
            .or_else(|| {
                self.view
                    .workspace
                    .folders()
                    .first()
                    .map(|f| f.path.clone())
            });
        let title = options
            .get("title")
            .and_then(|v| v.as_str())
            .map(ToString::to_string);
        let filters: Vec<(String, Vec<String>)> = options
            .get("filters")
            .and_then(|v| v.as_object())
            .map(|obj| {
                obj.iter()
                    .filter_map(|(name, exts)| {
                        let list: Vec<String> = exts
                            .as_array()?
                            .iter()
                            .filter_map(|e| e.as_str().map(ToString::to_string))
                            .collect();
                        Some((name.clone(), list))
                    })
                    .collect()
            })
            .unwrap_or_default();

        match kind {
            ExtDialogKind::OpenDialog => {
                let can_select_folders = options
                    .get("canSelectFolders")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let can_select_files = options
                    .get("canSelectFiles")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(!can_select_folders);
                let fd_opts = FileDialogOptions {
                    title,
                    default_directory: default_dir,
                    filters,
                    ..Default::default()
                };
                let picked = if can_select_folders && !can_select_files {
                    self.file_dialog_backend.pick_open_folder(&fd_opts)
                } else {
                    self.file_dialog_backend.pick_open_file(&fd_opts)
                };
                let resp = picked.map(|p| json!([rustcode_platform::path_to_file_uri(&p)]));
                let _ = bridge.window_manager.respond_dialog(id, resp);
            }
            ExtDialogKind::SaveDialog => {
                let fd_opts = FileDialogOptions {
                    title,
                    default_directory: default_dir,
                    filters,
                    ..Default::default()
                };
                let picked = self.file_dialog_backend.pick_save_file(&fd_opts);
                let resp = picked.map(|p| Value::String(rustcode_platform::path_to_file_uri(&p)));
                let _ = bridge.window_manager.respond_dialog(id, resp);
            }
            ExtDialogKind::WorkspaceFolderPick => {
                let folders = self.view.workspace.folders();
                if folders.is_empty() {
                    let _ = bridge.window_manager.respond_dialog(id, None);
                } else {
                    let first = &folders[0];
                    let uri = rustcode_platform::path_to_file_uri(&first.path);
                    let _ = bridge.window_manager.respond_dialog(
                        id,
                        Some(json!({
                            "uri": uri,
                            "name": first.name,
                            "index": 0
                        })),
                    );
                }
            }
        }
    }

    // ── M2.3: Live tabGroups / activeColorTheme / window.state ──────────────

    pub fn push_tab_groups_to_bridge(&mut self) {
        let Some(bridge) = self.language_bridge.clone() else {
            return;
        };
        let active_group_id = self.view.editor_area.model.active_group_id();
        let mut groups = Vec::new();
        let mut fp = String::new();
        for (idx, group) in self.view.editor_area.model.groups.iter().enumerate() {
            let is_active = group.id == active_group_id;
            let active_idx = group.active_tab_index;
            let mut tabs = Vec::new();
            for (t_idx, tab) in group.tabs.iter().enumerate() {
                let tab_active = active_idx == Some(t_idx);
                fp.push_str(&format!(
                    "{}:{}:{}:{}:{};",
                    idx, tab.uri, tab_active, tab.is_dirty, tab.is_preview
                ));
                tabs.push(ExtTabState {
                    label: tab.title.clone(),
                    is_active: tab_active,
                    is_dirty: tab.is_dirty,
                    is_pinned: false,
                    is_preview: tab.is_preview,
                    input: json!({ "uri": tab.uri }),
                });
            }
            groups.push(ExtTabGroupState {
                view_column: (idx + 1) as i32,
                is_active,
                tabs,
            });
        }
        if self.last_pushed_tab_groups_fingerprint.as_deref() == Some(fp.as_str()) {
            return;
        }
        self.last_pushed_tab_groups_fingerprint = Some(fp);
        bridge
            .window_manager
            .set_tab_groups(groups, Some(&bridge.rpc_bridge));
    }

    pub fn push_active_color_theme_to_bridge(&mut self) {
        let Some(bridge) = self.language_bridge.clone() else {
            return;
        };
        let kind: u8 = match self.theme.current().kind {
            rustcode_platform::ThemeKind::Light => 1,
            rustcode_platform::ThemeKind::Dark => 2,
            rustcode_platform::ThemeKind::HighContrast => 3,
            rustcode_platform::ThemeKind::HighContrastLight => 4,
        };
        if self.last_pushed_color_theme_kind == Some(kind) {
            return;
        }
        self.last_pushed_color_theme_kind = Some(kind);
        bridge
            .window_manager
            .set_active_color_theme(ExtColorTheme { kind }, Some(&bridge.rpc_bridge));
    }

    pub fn notify_window_focus_changed(&mut self, focused: bool) {
        let Some(bridge) = self.language_bridge.clone() else {
            return;
        };
        let state = (focused, focused);
        if self.last_pushed_window_focus == Some(state) {
            return;
        }
        self.last_pushed_window_focus = Some(state);
        bridge.window_manager.set_window_focus_state(
            ExtWindowFocusState {
                focused,
                active: focused,
            },
            Some(&bridge.rpc_bridge),
        );
    }

    // ── M2.3: Pseudoterminal (options.pty) Bidirectional Sync ───────────────

    pub(super) fn sync_ext_terminal_pty_events(&mut self, bridge: &Arc<LanguageFeatureBridge>) {
        for pty_ev in bridge.terminal_manager.take_pending_pty_events() {
            match pty_ev {
                ExtTerminalPtyEvent::PtyOutput { id, data } => {
                    if let Some(local_id) = self.ext_terminal_map.get(&id).cloned() {
                        if let Some(handle) = self.view.terminal_panel.extension_pty_handle(&local_id)
                        {
                            handle.push_output(&data);
                            if let Some(term) =
                                self.view.terminal_panel.manager.terminal_mut(&local_id)
                            {
                                let _ = term.poll_pty();
                            }
                        } else if let Some(term) =
                            self.view.terminal_panel.manager.terminal_mut(&local_id)
                        {
                            term.feed_vt_bytes(data.as_bytes());
                        }
                    }
                }
                ExtTerminalPtyEvent::PtyClosed { id, exit_code } => {
                    if let Some(local_id) = self.ext_terminal_map.get(&id).cloned() {
                        if let Some(handle) = self.view.terminal_panel.extension_pty_handle(&local_id)
                        {
                            handle.close_with_exit_code(exit_code);
                        }
                        if let Some(term) = self.view.terminal_panel.manager.terminal_mut(&local_id)
                        {
                            let _ = term.poll_pty();
                            term.exited = true;
                            term.exit_code = exit_code;
                            term.last_exit_code = exit_code;
                        }
                    }
                }
                ExtTerminalPtyEvent::PtyDimensionsOverridden { id, rows, cols } => {
                    if let Some(local_id) = self.ext_terminal_map.get(&id).cloned() {
                        if let Some(term) = self.view.terminal_panel.manager.terminal_mut(&local_id)
                        {
                            let _ = term.resize(rows.max(1), cols.max(1));
                        }
                    }
                }
                ExtTerminalPtyEvent::Renamed { id, name } => {
                    if let Some(local_id) = self.ext_terminal_map.get(&id).cloned() {
                        if let Some(term) = self.view.terminal_panel.manager.terminal_mut(&local_id)
                        {
                            term.title = name;
                        }
                    }
                }
                ExtTerminalPtyEvent::Hidden { id } => {
                    if let Some(local_id) = self.ext_terminal_map.get(&id) {
                        if self
                            .view
                            .terminal_panel
                            .manager
                            .active_terminal()
                            .is_some_and(|t| &t.id == local_id)
                        {
                            self.view.layout.mutate(|l| l.panel_visible = false);
                        }
                    }
                }
            }
        }
    }

    pub(super) fn poll_ext_pseudoterminals(&mut self, bridge: &Arc<LanguageFeatureBridge>) {
        let pairs: Vec<(String, String)> = self
            .ext_terminal_map
            .iter()
            .map(|(ext_id, local_id)| (ext_id.clone(), local_id.clone()))
            .collect();
        for (ext_id, local_id) in pairs {
            let Some(handle) = self.view.terminal_panel.extension_pty_handle(&local_id) else {
                continue;
            };
            let inputs = handle.drain_input();
            let resize = handle.take_pending_resize();
            let closed = handle.take_close_requested()
                || self.view.terminal_panel.manager.terminal(&local_id).is_none();

            if (!inputs.is_empty() || resize.is_some() || closed)
                && bridge.rpc_bridge.has_active_transport()
            {
                if let Ok(rt) = tokio::runtime::Handle::try_current() {
                    let b = Arc::clone(bridge);
                    let eid = ext_id.clone();
                    rt.spawn(async move {
                        let timeout = std::time::Duration::from_secs(2);
                        for data in inputs {
                            let _ = b
                                .terminal_manager
                                .request_pty_handle_input(&b.rpc_bridge, &eid, &data, timeout)
                                .await;
                        }
                        if let Some((rows, cols)) = resize {
                            let _ = b
                                .terminal_manager
                                .request_pty_set_dimensions(&b.rpc_bridge, &eid, rows, cols, timeout)
                                .await;
                        }
                        if closed {
                            let _ = b
                                .terminal_manager
                                .request_pty_close(&b.rpc_bridge, &eid, timeout)
                                .await;
                        }
                    });
                }
            }
            if closed {
                self.view.terminal_panel.remove_extension_pty_handle(&local_id);
                self.ext_terminal_map.remove(&ext_id);
                bridge
                    .terminal_manager
                    .notify_did_close_terminal(&bridge.rpc_bridge, &ext_id, Some(0));
            }
        }
    }

    // ── M2.3: onWillSaveTextDocument & on{Will,Did}{Create,Delete,Rename}Files

    pub(super) fn apply_will_save_edits_sync(&mut self, uri: &str, reason: u8) {
        let Some(bridge) = self.language_bridge.clone() else {
            return;
        };
        if !bridge.rpc_bridge.has_active_transport() {
            return;
        }
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        if handle.runtime_flavor() != tokio::runtime::RuntimeFlavor::MultiThread {
            return;
        }
        let uri_owned = uri.to_string();
        let edits = tokio::task::block_in_place(|| {
            handle.block_on(bridge.request_will_save_text_document(
                &uri_owned,
                reason,
                std::time::Duration::from_millis(750),
            ))
        })
        .unwrap_or_default();
        if !edits.is_empty() {
            let _ = self.apply_lsp_text_edits_to_uri(uri, edits);
        }
    }

    pub(super) async fn apply_will_save_edits_async(&mut self, uri: &str, reason: u8) {
        let Some(bridge) = self.language_bridge.clone() else {
            return;
        };
        if !bridge.rpc_bridge.has_active_transport() {
            return;
        }
        let edits = bridge
            .request_will_save_text_document(uri, reason, std::time::Duration::from_millis(750))
            .await
            .unwrap_or_default();
        if !edits.is_empty() {
            let _ = self.apply_lsp_text_edits_to_uri(uri, edits);
        }
    }

    pub fn notify_did_create_files(&self, paths: &[PathBuf]) {
        let uris: Vec<String> = paths
            .iter()
            .map(|p| rustcode_platform::path_to_file_uri(p))
            .collect();
        if let Some(bridge) = &self.language_bridge {
            bridge.notify_did_create_files(&uris);
        }
        self.notify_lsp_file_events(paths, &[], &[]);
    }

    pub fn notify_did_delete_files(&self, paths: &[PathBuf]) {
        let uris: Vec<String> = paths
            .iter()
            .map(|p| rustcode_platform::path_to_file_uri(p))
            .collect();
        if let Some(bridge) = &self.language_bridge {
            bridge.notify_did_delete_files(&uris);
        }
        self.notify_lsp_file_events(&[], &[], paths);
    }

    pub fn notify_did_rename_files(&self, pairs: &[(PathBuf, PathBuf)]) {
        let uri_pairs: Vec<(String, String)> = pairs
            .iter()
            .map(|(old_p, new_p)| {
                (
                    rustcode_platform::path_to_file_uri(old_p),
                    rustcode_platform::path_to_file_uri(new_p),
                )
            })
            .collect();
        if let Some(bridge) = &self.language_bridge {
            bridge.notify_did_rename_files(&uri_pairs);
        }
        self.notify_lsp_file_events(&[], pairs, &[]);
    }

    pub async fn request_will_create_files(&mut self, paths: &[PathBuf]) -> Value {
        let Some(bridge) = self.language_bridge.clone() else {
            return Value::Null;
        };
        let uris: Vec<String> = paths
            .iter()
            .map(|p| rustcode_platform::path_to_file_uri(p))
            .collect();
        bridge
            .request_will_create_files(&uris, std::time::Duration::from_millis(750))
            .await
            .unwrap_or(Value::Null)
    }

    pub async fn request_will_delete_files(&mut self, paths: &[PathBuf]) -> Value {
        let Some(bridge) = self.language_bridge.clone() else {
            return Value::Null;
        };
        let uris: Vec<String> = paths
            .iter()
            .map(|p| rustcode_platform::path_to_file_uri(p))
            .collect();
        bridge
            .request_will_delete_files(&uris, std::time::Duration::from_millis(750))
            .await
            .unwrap_or(Value::Null)
    }

    pub async fn request_will_rename_files(&mut self, pairs: &[(PathBuf, PathBuf)]) -> Value {
        let Some(bridge) = self.language_bridge.clone() else {
            return Value::Null;
        };
        let uri_pairs: Vec<(String, String)> = pairs
            .iter()
            .map(|(old_p, new_p)| {
                (
                    rustcode_platform::path_to_file_uri(old_p),
                    rustcode_platform::path_to_file_uri(new_p),
                )
            })
            .collect();
        bridge
            .request_will_rename_files(&uri_pairs, std::time::Duration::from_millis(750))
            .await
            .unwrap_or(Value::Null)
    }

    // ── M2.4: Complete Manifest Contribution Wiring (Startup + Hot-Install) ─

    /// Apply ALL contributions from a single `LoadedExtension` (e.g. on hot-install),
    /// incrementally merging `jsonValidation` rules instead of wiping previously loaded extensions.
    pub fn apply_loaded_extension_contributions(&mut self, ext: &LoadedExtension) {
        let mut reg = ExtensionContributionRegistry::new();
        reg.register_extension(ext);
        self.apply_extension_contribution_registry_inner(&reg, false);

        let ext_id = ext.id();
        self.json_validation.remove_extension(&ext_id);
        if let Some(jvs) = ext
            .manifest
            .contributes
            .as_ref()
            .and_then(|c| c.json_validation.as_ref())
        {
            for jv in jvs {
                let _ = self.json_validation.register(&ext_id, &ext.root_dir, jv);
            }
        }
        let open_uris: Vec<String> = self.view.editor_area.editors.keys().cloned().collect();
        for uri in open_uris {
            self.sync_editor_language_and_snippets(&uri);
            self.validate_json_document_if_applicable(&uri);
            self.refresh_builtin_language_intel_for_uri(&uri);
        }
    }

    /// Consume EVERY contribution point from `ExtensionContributionRegistry` into live
    /// workbench and platform services — zero parsed-only dead ends!
    pub fn apply_extension_contribution_registry(
        &mut self,
        registry: &ExtensionContributionRegistry,
    ) {
        self.apply_extension_contribution_registry_inner(registry, true);
    }

    fn apply_extension_contribution_registry_inner(
        &mut self,
        registry: &ExtensionContributionRegistry,
        replace_json_validation: bool,
    ) {
        // 1. Commands metadata (enablement, icon, shortTitle)
        for item in registry.commands() {
            self.contributed_command_meta
                .insert(item.contribution.command.clone(), item.contribution.clone());
        }

        // 2. Languages (extensions, filenames, filenamePatterns, firstLine, configuration)
        let mut lang_extensions: HashMap<String, Vec<String>> = HashMap::new();
        for item in registry.languages() {
            let lang = &item.contribution;
            if let Some(existing) = self
                .contributed_languages
                .iter_mut()
                .find(|l| l.id == lang.id)
            {
                *existing = lang.clone();
            } else {
                self.contributed_languages.push(lang.clone());
            }
            if !lang.extensions.is_empty() {
                lang_extensions
                    .entry(lang.id.clone())
                    .or_default()
                    .extend(lang.extensions.iter().cloned());
            }
            if let Some(cfg_rel) = lang.configuration.as_deref() {
                if let Some(path) = item.resolve_asset_path(cfg_rel) {
                    if let Ok(raw) = std::fs::read_to_string(&path) {
                        let _ = self
                            .view
                            .editor_area
                            .language_configs
                            .load_from_json_str(&lang.id, &raw);
                    }
                }
            }
        }

        // 3. Grammars (TextMate .tmLanguage.json / .plist -> live GrammarRegistry + re-highlight)
        let mut loaded_grammar_langs: HashSet<String> = HashSet::new();
        for item in registry.grammars() {
            let g = &item.contribution;
            if let Some(path) = item.resolve_asset_path(&g.path) {
                if path.is_file() {
                    let lang_id = if !g.language.trim().is_empty() {
                        g.language.as_str()
                    } else {
                        g.scope_name.as_deref().unwrap_or("")
                    };
                    if !lang_id.is_empty() {
                        let exts = lang_extensions
                            .get(lang_id)
                            .cloned()
                            .unwrap_or_default();
                        if self
                            .view
                            .editor_area
                            .grammar_registry
                            .register_textmate_from_file(lang_id, &path, &exts)
                            .is_ok()
                        {
                            self.registered_textmate_grammars
                                .insert(lang_id.to_string(), (path, exts));
                            loaded_grammar_langs.insert(lang_id.to_string());
                        }
                    }
                }
            }
        }
        for (lang_id, exts) in &lang_extensions {
            if !exts.is_empty() {
                self.view
                    .editor_area
                    .grammar_registry
                    .register_language_extensions(lang_id, exts);
            }
        }
        if !loaded_grammar_langs.is_empty() {
            let theme = self.theme.current().clone();
            let gram_reg = Arc::clone(&self.view.editor_area.grammar_registry);
            let open_uris: Vec<String> = self.view.editor_area.editors.keys().cloned().collect();
            for uri in open_uris {
                self.view.editor_area.for_each_editor_for_uri_mut(&uri, |ed| {
                    let cur_lang = ed
                        .document
                        .as_ref()
                        .map(|d| d.read().language_id.clone());
                    if let Some(lid) = cur_lang {
                        if loaded_grammar_langs.contains(&lid) {
                            ed.set_language(&lid, theme.clone(), &gram_reg);
                        }
                    }
                });
            }
        }

        // 4. Themes, Icon Themes, Product Icon Themes — register WITHOUT overwriting active theme!
        for item in registry.themes() {
            if let Some(path) = item.resolve_asset_path(&item.contribution.path) {
                if path.is_file() {
                    if let Ok(loaded) = self.theme.load_theme_from_disk(&path) {
                        if !item.contribution.label.trim().is_empty() {
                            self.theme
                                .register_alias(&item.contribution.label, &loaded.name);
                        }
                    }
                }
            }
        }
        for item in registry.icon_themes() {
            if let Some(path) = item.resolve_asset_path(&item.contribution.path) {
                if path.is_file() {
                    let _ = self.theme.load_icon_theme_from_disk(
                        &item.contribution.id,
                        &item.contribution.label,
                        &path,
                    );
                }
            }
        }
        for item in registry.product_icon_themes() {
            if let Some(path) = item.resolve_asset_path(&item.contribution.path) {
                if path.is_file() {
                    let _ = self.theme.load_product_icon_theme_from_disk(
                        &item.contribution.id,
                        &item.contribution.label,
                        &path,
                    );
                }
            }
        }

        // 5. Keybindings (platform-aware mac/win/linux + when + args)
        for item in registry.keybindings() {
            let kb = &item.contribution;
            if !kb.command.trim().is_empty() {
                let _ = self.keybindings.register_extension_keybinding(
                    &kb.key,
                    kb.mac.as_deref(),
                    kb.win.as_deref(),
                    kb.linux.as_deref(),
                    &kb.command,
                    kb.when.as_deref(),
                    kb.args.clone(),
                );
                if let Some(args) = &kb.args {
                    self.contributed_keybinding_args
                        .insert(kb.command.clone(), args.clone());
                }
            }
        }

        // 6. Configuration schemas + configurationDefaults -> ConfigurationService & SettingsUiView
        let prop_defaults = registry.configuration_property_defaults();
        let cfg_defaults = registry.merged_configuration_defaults();
        if !prop_defaults.is_empty() || !cfg_defaults.is_empty() {
            self.config
                .register_extension_defaults(prop_defaults, &cfg_defaults);
        }
        let mut settings_items = Vec::new();
        for item in registry.configuration_schemas() {
            settings_items.extend(
                crate::settings_ui::SettingsItem::from_configuration_schema(
                    &item.extension_id,
                    &item.contribution,
                ),
            );
        }
        if !settings_items.is_empty() {
            for item in &settings_items {
                if let Some(existing) = self
                    .contributed_settings_items
                    .iter_mut()
                    .find(|i| i.key == item.key)
                {
                    *existing = item.clone();
                } else {
                    self.contributed_settings_items.push(item.clone());
                }
            }
            for sv in self.view.editor_area.settings_views.values_mut() {
                sv.state
                    .register_extension_settings(self.contributed_settings_items.clone());
                sv.sync_from_config(&self.config);
            }
        }

        // 7. Debuggers -> DebugSidebarView
        let debuggers: Vec<_> = registry
            .debuggers()
            .iter()
            .map(|d| d.contribution.clone())
            .collect();
        if !debuggers.is_empty() {
            self.view
                .debug_sidebar
                .register_contributed_debuggers(&debuggers);
        }

        // 8. TaskDefinitions, ProblemPatterns & ProblemMatchers -> TaskRunner & ExtHostTaskManager
        let task_defs: Vec<_> = registry
            .task_definitions()
            .iter()
            .map(|t| t.contribution.clone())
            .collect();
        if !task_defs.is_empty() {
            self.task_runner
                .register_contributed_task_definitions(&task_defs);
        }
        for (idx, item) in registry.problem_patterns().iter().enumerate() {
            let pat = item.contribution.clone();
            let synth = rustcode_ext_host::tasks::ProblemMatcherContribution {
                name: Some(format!("{}.pattern.{}", item.extension_id, idx)),
                pattern: Some(rustcode_ext_host::tasks::ProblemPatternSpec::Single(
                    pat.clone(),
                )),
                ..Default::default()
            };
            let _ = self.problem_matchers.register(synth.clone());
            let _ = self.task_runner.problem_matchers.register(synth.clone());
            if let Some(bridge) = &self.language_bridge {
                let _ = bridge.task_manager.problem_matchers().register(synth);
            }
            self.contributed_problem_patterns.push(pat);
        }
        for item in registry.problem_matchers() {
            let pm = item.contribution.clone();
            let _ = self.problem_matchers.register(pm.clone());
            let _ = self.task_runner.problem_matchers.register(pm.clone());
            if let Some(bridge) = &self.language_bridge {
                let _ = bridge.task_manager.problem_matchers().register(pm);
            }
        }

        // 9. Authentication providers -> WorkbenchWindow & ExtHostAuthManager
        for item in registry.authentication() {
            let auth = &item.contribution;
            if !self
                .contributed_auth_providers
                .iter()
                .any(|a| a.id == auth.id)
            {
                self.contributed_auth_providers.push(auth.clone());
            }
            if let Some(bridge) = &self.language_bridge {
                if bridge.auth_manager.get_provider(&auth.id).is_none() {
                    let _ = bridge.auth_manager.handle_rpc_call(
                        "authentication.registerProvider",
                        &json!({
                            "id": auth.id,
                            "label": auth.label,
                            "supportsMultipleAccounts": false
                        }),
                    );
                }
            }
        }

        // 10. JSON Validation -> JsonValidationRegistry (full replace on startup sync only;
        //     hot-install merges incrementally in `apply_loaded_extension_contributions`).
        if replace_json_validation && !registry.json_validation().is_empty() {
            self.json_validation = registry.json_validation().clone();
        }

        // 11. Colors
        for item in registry.colors() {
            self.contributed_colors
                .insert(item.contribution.id.clone(), item.contribution.clone());
        }

        // 12. Semantic Token Types, Modifiers & Scopes
        for item in registry.semantic_token_types() {
            if !self
                .contributed_semantic_token_types
                .iter()
                .any(|t| t.id == item.contribution.id)
            {
                self.contributed_semantic_token_types
                    .push(item.contribution.clone());
            }
        }
        for item in registry.semantic_token_modifiers() {
            if !self
                .contributed_semantic_token_modifiers
                .iter()
                .any(|m| m.id == item.contribution.id)
            {
                self.contributed_semantic_token_modifiers
                    .push(item.contribution.clone());
            }
        }
        for item in registry.semantic_token_scopes() {
            self.contributed_semantic_token_scopes
                .push(item.contribution.clone());
        }

        // 13. Breakpoints
        for item in registry.breakpoints() {
            if !item.contribution.language.trim().is_empty() {
                self.contributed_breakpoints_languages
                    .insert(item.contribution.language.clone());
            }
        }

        // 14. Notebooks, Notebook Renderers & Notebook Preloads
        for item in registry.notebooks() {
            if !self
                .contributed_notebooks
                .iter()
                .any(|n| n.notebook_type == item.contribution.notebook_type)
            {
                self.contributed_notebooks.push(item.contribution.clone());
            }
        }
        for item in registry.notebook_renderers() {
            if !self
                .contributed_notebook_renderers
                .iter()
                .any(|r| r.id == item.contribution.id)
            {
                self.contributed_notebook_renderers
                    .push(item.contribution.clone());
            }
        }
        for item in registry.notebook_preloads() {
            self.contributed_notebook_preloads
                .push(item.contribution.clone());
        }

        // 15. Terminal Profiles -> TerminalPanelView
        let profiles: Vec<_> = registry
            .terminal_profiles()
            .iter()
            .map(|p| p.contribution.clone())
            .collect();
        if !profiles.is_empty() {
            let mut merged = self.view.terminal_panel.contributed_profiles.clone();
            for p in profiles {
                if !merged.iter().any(|existing| existing.id == p.id) {
                    merged.push(p);
                }
            }
            self.view.terminal_panel.set_contributed_profiles(merged);
        }

        // 16. Walkthroughs -> WelcomeView
        let mut wt_list = Vec::new();
        for item in registry.walkthroughs() {
            let wt = &item.contribution;
            let steps = wt
                .steps
                .iter()
                .map(|s| {
                    let mut desc = s.description.clone().unwrap_or_default();
                    if let Some(md_rel) = s
                        .media
                        .as_ref()
                        .and_then(|m| m.get("markdown"))
                        .and_then(|v| v.as_str())
                    {
                        if let Some(md_path) = item.resolve_asset_path(md_rel) {
                            if let Ok(md_text) = std::fs::read_to_string(&md_path) {
                                if !desc.is_empty() {
                                    desc.push_str("\n\n");
                                }
                                desc.push_str(&md_text);
                            }
                        }
                    }
                    crate::welcome::WalkthroughStep {
                        id: s.id.clone(),
                        title: s.title.clone(),
                        description_md: desc,
                        completed: false,
                    }
                })
                .collect();
            wt_list.push(crate::welcome::Walkthrough {
                id: format!("{}.{}", item.extension_id, wt.id),
                title: wt.title.clone(),
                description: wt.description.clone().unwrap_or_default(),
                steps,
            });
        }
        if !wt_list.is_empty() {
            let mut merged = self.contributed_walkthroughs.clone();
            for wt in wt_list {
                if let Some(existing) = merged.iter_mut().find(|w| w.id == wt.id) {
                    *existing = wt;
                } else {
                    merged.push(wt);
                }
            }
            self.contributed_walkthroughs = merged.clone();
            for welcome in self.view.editor_area.welcome_views.values_mut() {
                welcome.set_contributed_walkthroughs(merged.clone());
            }
        }

        // 17. Resource Label Formatters
        for item in registry.resource_label_formatters() {
            self.contributed_resource_label_formatters
                .push(item.contribution.clone());
        }

        // 18. Custom Editors, Views, View Containers, Views Welcome, Submenus, Menus, Snippets
        for item in registry.custom_editors() {
            self.register_custom_editor_contribution(item.contribution.clone());
        }
        for (loc_key, list) in registry.views_containers() {
            let default_loc = if loc_key.eq_ignore_ascii_case("panel") {
                crate::layout::ViewLocation::Panel
            } else {
                crate::layout::ViewLocation::PrimarySidebar
            };
            for item in list {
                self.view.register_view_container(item.contribution.clone());
                let c_id = item.contribution.id.clone();
                let c_title = item.contribution.title.clone();
                self.view.layout.mutate(|l| {
                    l.view_placements.register_view(c_id, c_title, default_loc);
                });
            }
        }
        for item in registry.views_welcome() {
            let w = &item.contribution;
            if !self
                .registered_view_welcome
                .iter()
                .any(|existing| existing.view == w.view && existing.contents == w.contents)
            {
                self.registered_view_welcome.push(w.clone());
                let mut guard = self.view.explorer.contributed_trees.write();
                if let Some(view) = guard.views.get_mut(&w.view) {
                    view.welcome_views.push(w.clone());
                }
            }
        }
        for (container_id, list) in registry.views() {
            let views: Vec<_> = list.iter().map(|v| v.contribution.clone()).collect();
            self.register_view_contributions(container_id, views);
        }
        let submenus: Vec<_> = registry
            .submenus()
            .iter()
            .map(|s| s.contribution.clone())
            .collect();
        if !submenus.is_empty() {
            self.view.context_menu_registry.register_submenus(&submenus);
        }
        if !registry.menus().is_empty() {
            let mut menus_map: HashMap<String, Vec<rustcode_ext_host::manifest::MenuContribution>> =
                HashMap::new();
            for (loc, list) in registry.menus() {
                menus_map.insert(
                    loc.clone(),
                    list.iter().map(|m| m.contribution.clone()).collect(),
                );
            }
            let titles: HashMap<String, String> = self
                .contributed_command_meta
                .iter()
                .map(|(k, v)| (k.clone(), v.title.clone()))
                .collect();
            self.view
                .context_menu_registry
                .register_contributions(&menus_map, &titles);
        }
        for item in registry.snippets() {
            if let Some(path) = item.resolve_asset_path(&item.contribution.path) {
                if let Ok(raw) = std::fs::read_to_string(&path) {
                    let _ = self
                        .view
                        .editor_area
                        .snippet_registry
                        .load_vscode_json(&item.contribution.language, &raw);
                }
            }
        }

        // Propagate contributed LanguageConfigurations & SnippetRegistry to all open editors
        // and re-detect languages and re-validate open JSON files.
        self.apply_contributed_languages_to_open_editors();
        self.propagate_snippets_and_lang_configs_to_open_editors();
    }

    // ── M2.4 Helper Lookups & Live JSON Schema Validation ───────────────────

    /// Resolve a language ID for `path_or_uri` using contributed `contributes.languages`
    /// (`filenames`, `extensions`, `filenamePatterns`, `firstLine`).
    pub fn detect_contributed_language_for_file(
        &self,
        path_or_uri: &str,
        first_line: Option<&str>,
    ) -> Option<String> {
        let normalized = path_or_uri.replace('\\', "/");
        let file_name = normalized.rsplit('/').next().unwrap_or(&normalized);

        // 1. Exact filename match
        for lang in &self.contributed_languages {
            if lang
                .filenames
                .iter()
                .any(|f| f.eq_ignore_ascii_case(file_name))
            {
                return Some(lang.id.clone());
            }
        }
        // 2. Extension match (byte-slice suffix comparison to avoid UTF-8 char-boundary panics)
        let fn_bytes = file_name.as_bytes();
        for lang in &self.contributed_languages {
            for ext in &lang.extensions {
                let dot_ext = if ext.starts_with('.') {
                    ext.as_str()
                } else {
                    continue;
                };
                let ext_bytes = dot_ext.as_bytes();
                if fn_bytes.len() > ext_bytes.len()
                    && fn_bytes[fn_bytes.len() - ext_bytes.len()..]
                        .eq_ignore_ascii_case(ext_bytes)
                {
                    return Some(lang.id.clone());
                }
            }
        }
        // 3. filenamePatterns glob match
        for lang in &self.contributed_languages {
            if lang.filename_patterns.iter().any(|p| {
                simple_glob_match(p, &normalized) || simple_glob_match(p, file_name)
            }) {
                return Some(lang.id.clone());
            }
        }
        // 4. firstLine regex match
        if let Some(line) = first_line {
            for lang in &self.contributed_languages {
                if let Some(pat) = lang.first_line.as_deref() {
                    if let Ok(re) = regex::Regex::new(pat) {
                        if re.is_match(line) {
                            return Some(lang.id.clone());
                        }
                    }
                }
            }
        }
        None
    }

    pub(super) fn apply_contributed_languages_to_open_editors(&mut self) {
        let uris: Vec<String> = self.view.editor_area.editors.keys().cloned().collect();
        let theme = self.theme.current().clone();
        let registry = Arc::clone(&self.view.editor_area.grammar_registry);
        for uri in uris {
            let first_line = self
                .view
                .editor_area
                .editors
                .get(&uri)
                .map(|ed| ed.text().lines().next().unwrap_or("").to_string());
            if let Some(lang_id) =
                self.detect_contributed_language_for_file(&uri, first_line.as_deref())
            {
                self.view.editor_area.for_each_editor_for_uri_mut(&uri, |ed| {
                    ed.set_language(&lang_id, theme.clone(), &registry);
                    if let Some(doc) = &ed.document {
                        doc.write().language_id = lang_id.clone();
                    }
                });
            }
            self.sync_editor_language_and_snippets(&uri);
            self.validate_json_document_if_applicable(&uri);
            self.refresh_builtin_language_intel_for_uri(&uri);
        }
    }

    /// Validate an open JSON document against any matching `contributes.jsonValidation` schemas
    /// and publish diagnostics into `DiagnosticCollectionManager` (`owner = "jsonValidation"`).
    pub fn validate_json_document_if_applicable(&mut self, uri: &str) {
        let schemas = self.json_validation.schemas_for_filename(uri);
        if schemas.is_empty() {
            return;
        }
        let Some(text) = self.view.editor_area.any_editor_for_uri(uri).map(|e| e.text()) else {
            return;
        };
        let mut diagnostics: Vec<LspDiagnostic> = Vec::new();
        let parsed = match serde_json::from_str::<Value>(&text) {
            Ok(v) => v,
            Err(err) => {
                let line = err.line().saturating_sub(1) as u32;
                let col = err.column().saturating_sub(1) as u32;
                diagnostics.push(LspDiagnostic {
                    range: LspRange::new(
                        LspPosition::new(line, col),
                        LspPosition::new(line, col + 1),
                    ),
                    severity: Some(rustcode_protocols::lsp::DiagnosticSeverity::Error),
                    code: Some(rustcode_protocols::lsp::DiagnosticCode::String(
                        "json-syntax".to_string(),
                    )),
                    source: Some("json".to_string()),
                    message: format!("Invalid JSON: {err}"),
                });
                self.publish_json_validation_diagnostics(uri, diagnostics);
                return;
            }
        };

        for entry in schemas {
            let Some(schema_path) = entry.resolved_path.as_deref() else {
                continue;
            };
            let Ok(raw_schema) = std::fs::read_to_string(schema_path) else {
                continue;
            };
            let Ok(schema_val) = serde_json::from_str::<Value>(&raw_schema) else {
                continue;
            };
            validate_json_value_against_schema(&parsed, &schema_val, "", &mut diagnostics);
        }
        self.publish_json_validation_diagnostics(uri, diagnostics);
    }

    fn publish_json_validation_diagnostics(&mut self, uri: &str, diags: Vec<LspDiagnostic>) {
        if let Some(bridge) = &self.language_bridge {
            bridge
                .diagnostic_manager
                .set_diagnostics("jsonValidation", uri, diags);
            self.sync_diagnostics();
        }
    }

    /// Format a URI label using extension-contributed `contributes.resourceLabelFormatters`.
    pub fn format_resource_label(&self, uri: &str) -> Option<String> {
        let scheme = extract_uri_scheme(uri)?;
        let rest = uri.strip_prefix(&format!("{scheme}:"))?;
        let (authority, path) = if let Some(after_slashes) = rest.strip_prefix("//") {
            match after_slashes.find('/') {
                Some(idx) => (Some(&after_slashes[..idx]), &after_slashes[idx..]),
                None => (Some(after_slashes), ""),
            }
        } else {
            (None, rest)
        };
        let formatter = self.contributed_resource_label_formatters.iter().find(|f| {
            f.scheme.eq_ignore_ascii_case(&scheme)
                && f.authority
                    .as_deref()
                    .is_none_or(|a| authority.is_some_and(|ua| a.eq_ignore_ascii_case(ua)))
        })?;
        let mut label = formatter.formatting.label.clone();
        if label.is_empty() {
            return None;
        }
        let clean_path = if formatter
            .formatting
            .strip_path_starting_separator
            .unwrap_or(false)
        {
            path.trim_start_matches('/')
        } else {
            path
        };
        let sep = formatter.formatting.separator.as_deref().unwrap_or("/");
        let formatted_path = clean_path.replace('/', sep);
        label = label.replace("${path}", &formatted_path);
        label = label.replace("${scheme}", &scheme);
        label = label.replace("${authority}", authority.unwrap_or(""));
        if let Some(suffix) = formatter.formatting.workspace_suffix.as_deref() {
            if !suffix.is_empty() {
                label.push_str(&format!(" [{suffix}]"));
            }
        }
        Some(label)
    }

    /// Returns `true` if `lang_id` supports breakpoints (either built-in or contributed via
    /// `contributes.breakpoints`).
    pub fn supports_breakpoints_for_language(&self, lang_id: &str) -> bool {
        self.contributed_breakpoints_languages.contains(lang_id)
            || matches!(
                lang_id,
                "rust"
                    | "typescript"
                    | "javascript"
                    | "typescriptreact"
                    | "javascriptreact"
                    | "python"
                    | "go"
                    | "c"
                    | "cpp"
                    | "java"
                    | "csharp"
            )
    }

    /// Check `contributes.commands[].enablement` context-key expression if declared.
    pub fn is_command_enabled(&self, command_id: &str) -> bool {
        let Some(meta) = self.contributed_command_meta.get(command_id) else {
            return true;
        };
        let Some(expr) = meta.enablement.as_deref().filter(|s| !s.trim().is_empty()) else {
            return true;
        };
        self.context_keys.evaluate_expr(expr)
    }

    /// Resolve a contributed command's shortTitle (or title) for menus/palette.
    pub fn contributed_command_title(&self, command_id: &str, prefer_short: bool) -> Option<String> {
        let meta = self.contributed_command_meta.get(command_id)?;
        if prefer_short {
            if let Some(short) = meta.short_title.as_deref().filter(|s| !s.trim().is_empty()) {
                return Some(short.to_string());
            }
        }
        if !meta.title.trim().is_empty() {
            Some(meta.title.clone())
        } else {
            None
        }
    }

    /// Resolve a contributed color default hex value for the current active theme kind.
    pub fn contributed_color_default(&self, color_id: &str) -> Option<&str> {
        let color = self.contributed_colors.get(color_id)?;
        match self.theme.current().kind {
            rustcode_platform::ThemeKind::Light => color
                .defaults
                .light
                .as_deref()
                .or(color.defaults.dark.as_deref()),
            rustcode_platform::ThemeKind::Dark => color
                .defaults
                .dark
                .as_deref()
                .or(color.defaults.light.as_deref()),
            rustcode_platform::ThemeKind::HighContrast => color
                .defaults
                .high_contrast
                .as_deref()
                .or(color.defaults.dark.as_deref()),
            rustcode_platform::ThemeKind::HighContrastLight => color
                .defaults
                .high_contrast_light
                .as_deref()
                .or(color.defaults.light.as_deref()),
        }
    }

    /// Find a contributed notebook type matching `path_or_uri`.
    pub fn find_matching_notebook_contribution(
        &self,
        path_or_uri: &str,
    ) -> Option<&rustcode_ext_host::manifest::NotebookContribution> {
        self.contributed_notebooks
            .iter()
            .find(|nb| nb.matches_path(path_or_uri))
    }
}

fn validate_json_value_against_schema(
    value: &Value,
    schema: &Value,
    path_prefix: &str,
    diagnostics: &mut Vec<LspDiagnostic>,
) {
    let range = LspRange::new(LspPosition::new(0, 0), LspPosition::new(0, 1));
    let label = if path_prefix.is_empty() {
        "root"
    } else {
        path_prefix
    };

    if let Some(expected_type) = schema.get("type").and_then(|v| v.as_str()) {
        let matches = match expected_type {
            "object" => value.is_object(),
            "array" => value.is_array(),
            "string" => value.is_string(),
            "boolean" => value.is_boolean(),
            "number" => value.is_number(),
            "integer" => value.as_i64().is_some() || value.as_u64().is_some(),
            "null" => value.is_null(),
            _ => true,
        };
        if !matches {
            diagnostics.push(LspDiagnostic {
                range,
                severity: Some(rustcode_protocols::lsp::DiagnosticSeverity::Warning),
                code: Some(rustcode_protocols::lsp::DiagnosticCode::String(
                    "json-schema-type".to_string(),
                )),
                source: Some("json".to_string()),
                message: format!("Property '{label}' expected type '{expected_type}'."),
            });
            return;
        }
    }

    if let Some(enum_vals) = schema.get("enum").and_then(|v| v.as_array()) {
        if !enum_vals.iter().any(|allowed| allowed == value) {
            diagnostics.push(LspDiagnostic {
                range,
                severity: Some(rustcode_protocols::lsp::DiagnosticSeverity::Warning),
                code: Some(rustcode_protocols::lsp::DiagnosticCode::String(
                    "json-schema-enum".to_string(),
                )),
                source: Some("json".to_string()),
                message: format!("Value for '{label}' is not one of the allowed enum values."),
            });
        }
    }

    if let Some(obj) = value.as_object() {
        if let Some(req) = schema.get("required").and_then(|v| v.as_array()) {
            for r in req.iter().filter_map(|v| v.as_str()) {
                if !obj.contains_key(r) {
                    let prop_path = if path_prefix.is_empty() {
                        r.to_string()
                    } else {
                        format!("{path_prefix}.{r}")
                    };
                    diagnostics.push(LspDiagnostic {
                        range,
                        severity: Some(rustcode_protocols::lsp::DiagnosticSeverity::Warning),
                        code: Some(rustcode_protocols::lsp::DiagnosticCode::String(
                            "json-schema-required".to_string(),
                        )),
                        source: Some("json".to_string()),
                        message: format!("Missing required property '{prop_path}'."),
                    });
                }
            }
        }
        let props = schema.get("properties").and_then(|v| v.as_object());
        let allow_additional = schema
            .get("additionalProperties")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        for (k, v) in obj {
            let child_path = if path_prefix.is_empty() {
                k.clone()
            } else {
                format!("{path_prefix}.{k}")
            };
            if let Some(sub_schema) = props.and_then(|p| p.get(k)) {
                validate_json_value_against_schema(v, sub_schema, &child_path, diagnostics);
            } else if !allow_additional {
                diagnostics.push(LspDiagnostic {
                    range,
                    severity: Some(rustcode_protocols::lsp::DiagnosticSeverity::Warning),
                    code: Some(rustcode_protocols::lsp::DiagnosticCode::String(
                        "json-schema-additional".to_string(),
                    )),
                    source: Some("json".to_string()),
                    message: format!("Property '{child_path}' is not allowed by schema."),
                });
            }
        }
    }
}

fn simple_glob_match(pattern: &str, text: &str) -> bool {
    let mut re_str = String::from("^");
    let chars: Vec<char> = pattern.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '*' => {
                if i + 1 < chars.len() && chars[i + 1] == '*' {
                    re_str.push_str(".*");
                    i += 2;
                    continue;
                }
                re_str.push_str("[^/]*");
            }
            '?' => re_str.push('.'),
            c => re_str.push_str(&regex::escape(&c.to_string())),
        }
        i += 1;
    }
    re_str.push('$');
    regex::Regex::new(&re_str).is_ok_and(|re| re.is_match(text))
}
