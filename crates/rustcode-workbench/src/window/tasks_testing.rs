//! Live wiring for Terminal-backed Tasks, Rich Output Panel actions, and Testing & Coverage
//! extended actions (including interactive task input resolution via `CallbackTaskInputResolver`,
//! Test Results panel tab, inline peek overlay, Run/Debug at Cursor, and continuous-run on save).

use super::{PendingLocalPrompt, WorkbenchWindow};
use crate::output_panel::{OutputAction, OutputLogLevel};
use crate::tasks::{
    CallbackTaskInputResolver, TaskDefinition, TaskError, TaskPickOption, TaskRevealKind,
    TaskTerminalEvent,
};
use crate::testing::{ContinuousRunTrigger, TestingExtendedAction};
use crate::workbench_view::FocusedRegion;
use parking_lot::Mutex;
use rustcode_ext_host::testing::ExtTestRunRequestOptions;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;

/// Pending interactive task `${input:...}` request queued by `CallbackTaskInputResolver`
/// when no cached answer exists yet, fulfilled via `PromptOverlay`.
#[derive(Debug, Clone)]
pub(super) enum PendingTaskInputPrompt {
    PromptString {
        id: String,
        description: Option<String>,
        default: Option<String>,
        password: bool,
    },
    PickString {
        id: String,
        description: Option<String>,
        options: Vec<TaskPickOption>,
        default: Option<String>,
    },
}

/// Target task to retry after an interactive `${input:...}` prompt completes.
#[derive(Debug, Clone)]
pub(super) enum PendingTaskRetry {
    ByLabel(String),
    Definition(Box<TaskDefinition>),
}

/// Record of an extended test run request dispatched to `ExtHostTestManager`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispatchedTestRequest {
    pub controller_id: String,
    pub options: ExtTestRunRequestOptions,
}

#[derive(Default)]
pub(super) struct TasksTestingState {
    /// Maps `TaskRunner` `terminal_id` -> `(local_terminal_panel_id, active_exec_id)`.
    task_terminals: HashMap<String, (String, String)>,
    /// Maps `local_terminal_panel_id` -> active `TaskRunner` `exec_id`.
    local_to_exec: HashMap<String, String>,
    /// Shared queue populated by `CallbackTaskInputResolver` when a task needs interactive input.
    pending_input_request: Arc<Mutex<Option<PendingTaskInputPrompt>>>,
    /// Shared command answers cached across retries.
    cached_input_answers: Arc<Mutex<HashMap<String, String>>>,
    /// Auto-detected `TaskDefinition` entries keyed by label for the currently open picker.
    picker_definitions: HashMap<String, TaskDefinition>,
    /// Task waiting for an interactive `${input:...}` prompt answer.
    pending_retry: Option<PendingTaskRetry>,
    /// Recent dispatched test run requests (drained by tests or runtime inspection).
    dispatched_test_runs: Vec<DispatchedTestRequest>,
    /// Recent cancelled `(controller_id, run_id)` pairs.
    dispatched_test_cancels: Vec<(String, String)>,
}

const INPUT_REQUIRED_SENTINEL: &str = "__rustcode_task_input_pending__:";

impl WorkbenchWindow {
    /// Install a `CallbackTaskInputResolver` on `self.task_runner` bridging `promptString`,
    /// `pickString`, and `command` inputs to `PromptOverlay` and `CommandRegistry`.
    pub fn install_task_input_resolver(&mut self) {
        let pending_slot = Arc::clone(&self.tasks_testing.pending_input_request);
        let answers_cache = Arc::clone(&self.tasks_testing.cached_input_answers);
        let pending_pick = Arc::clone(&pending_slot);
        let answers_pick = Arc::clone(&answers_cache);
        let commands = self.commands.clone();

        let resolver = CallbackTaskInputResolver::new()
            .with_prompt(move |id, description, default, password| {
                if let Some(val) = answers_cache.lock().get(id).cloned() {
                    return Ok(Some(val));
                }
                *pending_slot.lock() = Some(PendingTaskInputPrompt::PromptString {
                    id: id.to_string(),
                    description: description.map(str::to_string),
                    default: default.map(str::to_string),
                    password,
                });
                Err(format!("{INPUT_REQUIRED_SENTINEL}{id}"))
            })
            .with_pick(move |id, description, options, default| {
                if let Some(val) = answers_pick.lock().get(id).cloned() {
                    return Ok(Some(val));
                }
                *pending_pick.lock() = Some(PendingTaskInputPrompt::PickString {
                    id: id.to_string(),
                    description: description.map(str::to_string),
                    options: options.to_vec(),
                    default: default.map(str::to_string),
                });
                Err(format!("{INPUT_REQUIRED_SENTINEL}{id}"))
            })
            .with_command(move |command_id, args| {
                if !commands.has_command(command_id) {
                    return Ok(None);
                }
                match commands.execute(command_id, args.cloned()) {
                    Ok(Value::String(s)) => Ok(Some(s)),
                    Ok(Value::Null) => Ok(None),
                    Ok(other) => Ok(Some(other.to_string())),
                    Err(err) => Err(err.to_string()),
                }
            });
        self.task_runner.set_input_resolver(Arc::new(resolver));
    }

    /// Look up the active `TaskRunner` execution ID mirrored by `local_terminal_id`.
    pub(super) fn task_exec_id_for_local_terminal(&self, local_terminal_id: &str) -> Option<String> {
        self.tasks_testing
            .local_to_exec
            .get(local_terminal_id)
            .cloned()
    }

    /// Look up the local `TerminalPanelView` terminal ID backing a `TaskRunner` `terminal_id`.
    pub fn local_terminal_id_for_task_terminal(&self, task_terminal_id: &str) -> Option<String> {
        self.tasks_testing
            .task_terminals
            .get(task_terminal_id)
            .map(|(lid, _)| lid.clone())
    }

    /// Drain recorded test run dispatches (mirrors the exact requests sent via `ExtHostTestManager`).
    pub fn take_dispatched_test_runs(&mut self) -> Vec<DispatchedTestRequest> {
        std::mem::take(&mut self.tasks_testing.dispatched_test_runs)
    }

    /// Drain recorded test cancel dispatches `(controller_id, run_id)`.
    pub fn take_dispatched_test_cancels(&mut self) -> Vec<(String, String)> {
        std::mem::take(&mut self.tasks_testing.dispatched_test_cancels)
    }

    /// Drain `TaskRunner::take_terminal_events()` and synchronize interactive task terminals
    /// inside `TerminalPanelView` (forwarding output, clear, banners, reveal, reuse, exit,
    /// interactive stdin/Ctrl+C, resize, close, and `ExtHostTaskManager::bind_terminal`).
    pub(super) fn drain_task_terminal_events(&mut self) -> bool {
        let mut changed = self.forward_task_terminal_input_and_resize();
        let events = self.task_runner.take_terminal_events();
        if events.is_empty() {
            return changed;
        }
        changed = true;
        for ev in events {
            match ev {
                TaskTerminalEvent::TerminalLaunched {
                    exec_id,
                    terminal_id,
                    title,
                    reused,
                    presentation,
                    ..
                } => {
                    let local_id = if reused {
                        if let Some((existing_lid, active_exec)) =
                            self.tasks_testing.task_terminals.get_mut(&terminal_id)
                        {
                            if self
                                .view
                                .terminal_panel
                                .manager
                                .terminal(existing_lid)
                                .is_some()
                            {
                                *active_exec = exec_id.clone();
                                let lid = existing_lid.clone();
                                let _ = self
                                    .view
                                    .terminal_panel
                                    .rename_terminal(&lid, Some(title.clone()));
                                if let Some(term) =
                                    self.view.terminal_panel.manager.terminal_mut(&lid)
                                {
                                    term.exited = false;
                                    term.exit_code = None;
                                }
                                Some(lid)
                            } else {
                                None
                            }
                        } else {
                            None
                        }
                    } else {
                        None
                    };

                    let local_id = local_id.unwrap_or_else(|| {
                        let (lid, _handle) = self
                            .view
                            .terminal_panel
                            .create_extension_pty_terminal(
                                &format!("task:{terminal_id}"),
                                &title,
                                None,
                                None,
                            );
                        let _ = self
                            .view
                            .terminal_panel
                            .set_terminal_icon(&lid, Some("rocket".to_string()));
                        self.tasks_testing
                            .task_terminals
                            .insert(terminal_id.clone(), (lid.clone(), exec_id.clone()));
                        lid
                    });
                    self.tasks_testing
                        .local_to_exec
                        .insert(local_id.clone(), exec_id.clone());

                    if let Some(ext_id) = self.ext_task_exec_reverse.get(&exec_id).cloned() {
                        if let Some(bridge) = &self.language_bridge {
                            bridge.task_manager.bind_terminal(&ext_id, &local_id);
                        }
                    }

                    if presentation.clear {
                        if let Some(handle) =
                            self.view.terminal_panel.extension_pty_handle(&local_id)
                        {
                            handle.push_output("\x1b[2J\x1b[H");
                        }
                    }
                    if presentation.reveal == TaskRevealKind::Always {
                        self.reveal_task_terminal(&local_id, presentation.focus);
                    }
                }
                TaskTerminalEvent::TerminalClear { terminal_id, .. } => {
                    if let Some((local_id, _)) =
                        self.tasks_testing.task_terminals.get(&terminal_id)
                    {
                        let local_id = local_id.clone();
                        if let Some(handle) =
                            self.view.terminal_panel.extension_pty_handle(&local_id)
                        {
                            handle.push_output("\x1b[2J\x1b[H");
                        }
                    }
                }
                TaskTerminalEvent::TerminalBanner {
                    terminal_id, text, ..
                } => {
                    if let Some((local_id, _)) =
                        self.tasks_testing.task_terminals.get(&terminal_id)
                    {
                        let local_id = local_id.clone();
                        if let Some(handle) =
                            self.view.terminal_panel.extension_pty_handle(&local_id)
                        {
                            handle.push_output(&text);
                        }
                    }
                }
                TaskTerminalEvent::TerminalReveal {
                    terminal_id,
                    reveal,
                    focus,
                    ..
                } => {
                    if reveal == TaskRevealKind::Always {
                        if let Some((local_id, _)) =
                            self.tasks_testing.task_terminals.get(&terminal_id)
                        {
                            let lid = local_id.clone();
                            self.reveal_task_terminal(&lid, focus);
                        }
                    }
                }
                TaskTerminalEvent::TerminalOutput {
                    exec_id,
                    terminal_id,
                    data,
                } => {
                    if let Some((local_id, _)) =
                        self.tasks_testing.task_terminals.get(&terminal_id)
                    {
                        let local_id = local_id.clone();
                        if let Some(handle) =
                            self.view.terminal_panel.extension_pty_handle(&local_id)
                        {
                            handle.push_output(&data);
                        }
                    }
                    if let Some(ext_id) = self.ext_task_exec_reverse.get(&exec_id).cloned() {
                        if let Some(bridge) = &self.language_bridge {
                            bridge.task_manager.append_execution_output(&ext_id, &data);
                        }
                    }
                }
                TaskTerminalEvent::TerminalExited {
                    exec_id,
                    terminal_id,
                    exit_code,
                    reuse_message,
                    should_close,
                    ..
                } => {
                    if let Some((local_id, active_exec)) =
                        self.tasks_testing.task_terminals.get(&terminal_id).cloned()
                    {
                        if let Some(msg) = reuse_message {
                            if let Some(handle) =
                                self.view.terminal_panel.extension_pty_handle(&local_id)
                            {
                                handle.push_output(&format!("\r\n{msg}\r\n"));
                            }
                        }
                        if active_exec == exec_id {
                            self.tasks_testing.local_to_exec.remove(&local_id);
                        }
                        if let Some(term) =
                            self.view.terminal_panel.manager.terminal_mut(&local_id)
                        {
                            term.last_exit_code = exit_code;
                        }
                        if should_close {
                            if let Some(handle) =
                                self.view.terminal_panel.extension_pty_handle(&local_id)
                            {
                                handle.close_with_exit_code(exit_code);
                            }
                            self.view.terminal_panel.manager.close_terminal(&local_id);
                            self.tasks_testing.task_terminals.remove(&terminal_id);
                        }
                    }
                }
                TaskTerminalEvent::TerminalCloseRequested { terminal_id, .. } => {
                    if let Some((local_id, _)) =
                        self.tasks_testing.task_terminals.remove(&terminal_id)
                    {
                        self.tasks_testing.local_to_exec.remove(&local_id);
                        self.view.terminal_panel.manager.close_terminal(&local_id);
                    }
                }
            }
        }
        // Flush pushed pseudoterminal bytes directly into the VT grid so frames see output immediately.
        let _ = self.view.terminal_panel.poll_all_ptys();
        changed
    }

    fn reveal_task_terminal(&mut self, local_id: &str, focus: bool) {
        self.view
            .terminal_panel
            .manager
            .set_active_terminal(local_id);
        self.view.layout.mutate(|l| {
            l.panel_visible = true;
            l.set_panel_tab("terminal");
        });
        if focus {
            self.view.terminal_panel.is_focused = true;
            self.view.focused_region = FocusedRegion::Panel;
        }
        self.sync_focus_context_keys();
    }

    fn forward_task_terminal_input_and_resize(&mut self) -> bool {
        if self.tasks_testing.local_to_exec.is_empty() {
            return false;
        }
        let pairs: Vec<(String, String)> = self
            .tasks_testing
            .local_to_exec
            .iter()
            .map(|(lid, eid)| (lid.clone(), eid.clone()))
            .collect();
        let mut any = false;
        let mut closed_locals = Vec::new();
        for (local_id, exec_id) in pairs {
            let Some(handle) = self.view.terminal_panel.extension_pty_handle(&local_id) else {
                closed_locals.push((local_id, exec_id));
                continue;
            };
            for chunk in handle.drain_input() {
                if chunk.is_empty() {
                    continue;
                }
                any = true;
                if chunk == "\x03" {
                    let _ = self.task_runner.send_interrupt(&exec_id);
                } else {
                    let _ = self.task_runner.send_input(&exec_id, chunk.as_bytes());
                }
            }
            if let Some((rows, cols)) = handle.take_pending_resize() {
                any = true;
                let _ = self.task_runner.resize_execution(&exec_id, rows, cols);
            }
            if handle.take_close_requested() {
                any = true;
                let _ = self.task_runner.terminate_execution(&exec_id);
                closed_locals.push((local_id, exec_id));
            }
        }
        for (local_id, _) in closed_locals {
            self.tasks_testing.local_to_exec.remove(&local_id);
        }
        any
    }

    /// Record candidate task definitions (including auto-detected npm/cargo/tsc/gulp/grunt/jake)
    /// for quick-pick selection via `start_task_definition`.
    pub(super) fn populate_task_picker_items(
        &mut self,
        tasks: &[TaskDefinition],
    ) -> Vec<Value> {
        self.tasks_testing.picker_definitions.clear();
        tasks
            .iter()
            .map(|t| {
                self.tasks_testing
                    .picker_definitions
                    .insert(t.label.clone(), t.clone());
                json!({
                    "label": t.label,
                    "description": t.detail.as_deref().unwrap_or(t.command.as_deref().unwrap_or("")),
                })
            })
            .collect()
    }

    /// Run a picked task label: uses `start_task` if defined in `tasks.json`, or falls back to
    /// `start_task_definition` for auto-detected workspace tasks. Prompts interactively for any
    /// unresolved `${input:...}` via `PromptOverlay`.
    pub fn run_picked_task(&mut self, label: &str) {
        if !self.is_workspace_trusted() {
            self.pending_trust_action =
                Some(super::PendingTrustAction::RunTask(label.to_string()));
            self.push_restricted_action_prompt(&format!("Task '{label}'"));
            return;
        }
        let in_config = self
            .task_runner
            .list_tasks()
            .iter()
            .any(|t| t.label == label);
        let ctx = self.build_task_variable_context();
        *self.tasks_testing.pending_input_request.lock() = None;
        let result = if in_config {
            self.task_runner
                .start_task(label, &ctx)
                .map(|_| ())
        } else if let Some(def) = self.tasks_testing.picker_definitions.get(label).cloned() {
            self.task_runner
                .start_task_definition(def, &ctx)
                .map(|_| ())
        } else {
            self.task_runner.start_task(label, &ctx).map(|_| ())
        };

        if let Err(err) = result {
            let retry = if in_config {
                PendingTaskRetry::ByLabel(label.to_string())
            } else if let Some(def) = self.tasks_testing.picker_definitions.get(label).cloned() {
                PendingTaskRetry::Definition(Box::new(def))
            } else {
                PendingTaskRetry::ByLabel(label.to_string())
            };
            if self.try_open_pending_task_input_prompt(&err, retry) {
                return;
            }
            self.view
                .output_panel
                .ensure_channel("workbench.tasks", "Tasks");
            self.view.output_panel.append(
                "workbench.tasks",
                &format!("Failed to start task '{label}': {err}\n"),
            );
        } else {
            self.tasks_testing.cached_input_answers.lock().clear();
        }
        self.poll_tasks();
    }

    pub(super) fn try_open_pending_task_input_prompt(
        &mut self,
        err: &TaskError,
        retry: PendingTaskRetry,
    ) -> bool {
        let msg = err.to_string();
        if !msg.contains(INPUT_REQUIRED_SENTINEL) {
            *self.tasks_testing.pending_input_request.lock() = None;
            return false;
        }
        let Some(req) = self.tasks_testing.pending_input_request.lock().take() else {
            return false;
        };
        self.tasks_testing.pending_retry = Some(retry);
        match req {
            PendingTaskInputPrompt::PromptString {
                id,
                description,
                default,
                password,
            } => {
                let prompt_text = if password {
                    description
                        .map(|d| format!("{d} (secret)"))
                        .or_else(|| Some(format!("Enter secret value for '{id}'")))
                } else {
                    description.or_else(|| Some(format!("Enter value for '{id}'")))
                };
                self.pending_local_prompt =
                    Some(PendingLocalPrompt::TaskInputString { input_id: id.clone() });
                self.view.prompt_overlay.open_local_input_box(
                    &format!("tasks.input.{id}"),
                    Some(format!("Task Input: {id}")),
                    prompt_text,
                    default.clone(),
                    default,
                );
            }
            PendingTaskInputPrompt::PickString {
                id,
                description,
                mut options,
                default,
            } => {
                if let Some(def_val) = default.as_deref() {
                    if let Some(pos) = options
                        .iter()
                        .position(|o| o.value() == def_val || o.label() == def_val)
                    {
                        let chosen = options.remove(pos);
                        options.insert(0, chosen);
                    }
                }
                let items: Vec<Value> = options
                    .iter()
                    .map(|opt| {
                        let lbl = opt.label();
                        let val = opt.value();
                        json!({
                            "label": lbl,
                            "value": val,
                            "description": if lbl != val { val } else { "" },
                        })
                    })
                    .collect();
                self.pending_local_prompt =
                    Some(PendingLocalPrompt::TaskInputPick { input_id: id.clone() });
                self.view.prompt_overlay.open_local_quick_pick(
                    &format!("tasks.input.{id}"),
                    Some(format!("Task Input: {id}")),
                    description.or_else(|| Some(format!("Select value for '{id}'"))),
                    items,
                );
            }
        }
        true
    }

    pub(super) fn complete_task_input_prompt(&mut self, input_id: String, answer: String) {
        self.tasks_testing
            .cached_input_answers
            .lock()
            .insert(input_id.clone(), answer.clone());
        self.task_runner.set_preset_input(input_id, answer);
        let Some(retry) = self.tasks_testing.pending_retry.take() else {
            return;
        };
        let ctx = self.build_task_variable_context();
        *self.tasks_testing.pending_input_request.lock() = None;
        let res = match &retry {
            PendingTaskRetry::ByLabel(label) => self.task_runner.start_task(label, &ctx).map(|_| ()),
            PendingTaskRetry::Definition(def) => self
                .task_runner
                .start_task_definition((**def).clone(), &ctx)
                .map(|_| ()),
        };
        if let Err(err) = res {
            if self.try_open_pending_task_input_prompt(&err, retry) {
                return;
            }
            self.view
                .output_panel
                .ensure_channel("workbench.tasks", "Tasks");
            self.view
                .output_panel
                .append("workbench.tasks", &format!("Failed to start task: {err}\n"));
        } else {
            self.tasks_testing.cached_input_answers.lock().clear();
        }
        self.poll_tasks();
    }

    pub(super) fn cancel_task_input_prompt(&mut self) {
        self.tasks_testing.pending_retry = None;
        self.tasks_testing.cached_input_answers.lock().clear();
        *self.tasks_testing.pending_input_request.lock() = None;
    }

    /// Handle all [`OutputAction`] variants from `OutputPanelView`.
    pub fn handle_output_action(&mut self, act: OutputAction) {
        match act {
            OutputAction::ClearChannel(id) => {
                self.sync_output_channels();
                self.view.output_panel.clear_channel(&id);
                if let Some(bridge) = &self.language_bridge {
                    if bridge.output_manager.clear(&id).is_ok() {
                        let _ = bridge.output_manager.take_pending_events();
                        self.synced_output_revision = bridge.output_manager.revision();
                    }
                }
            }
            OutputAction::CopyText(text) => {
                if !text.is_empty() {
                    let _ = self.clipboard_backend.write_text(&text);
                }
            }
            OutputAction::OpenFileLink {
                path, line, column, ..
            } => {
                let _ = self.open_file_link_at(
                    &path,
                    line.map(|l| l as usize),
                    column.map(|c| c as usize),
                    None,
                );
            }
            OutputAction::ToggleWordWrap(enabled) => {
                self.view.output_panel.word_wrap = enabled;
                self.view.announce_live(if enabled {
                    "Output word wrap enabled"
                } else {
                    "Output word wrap disabled"
                });
            }
            OutputAction::SetLogLevel(level) => {
                self.view.output_panel.log_level = level;
                if let (Some(bridge), Some(ch_id)) = (
                    &self.language_bridge,
                    self.view.output_panel.active_channel_id.clone(),
                ) {
                    let level_num = match level {
                        OutputLogLevel::Off => 0,
                        OutputLogLevel::Trace => 1,
                        OutputLogLevel::Debug => 2,
                        OutputLogLevel::Info => 3,
                        OutputLogLevel::Warning => 4,
                        OutputLogLevel::Error => 5,
                    };
                    if bridge
                        .output_manager
                        .handle_rpc_call(
                            "window.setOutputChannelLogLevel",
                            &json!({ "id": ch_id, "logLevel": level_num }),
                        )
                        .is_ok()
                    {
                        let _ = bridge.output_manager.take_pending_events();
                        self.synced_output_revision = bridge.output_manager.revision();
                    }
                }
            }
            OutputAction::SelectChannel(_)
            | OutputAction::ToggleAutoScroll(_)
            | OutputAction::ToggleChannelDropdown(_)
            | OutputAction::ToggleFilterBar(_)
            | OutputAction::FilterChanged(_) => {
                self.sync_focus_context_keys();
            }
        }
    }

    /// Dispatch a test run with explicit [`ExtTestRunRequestOptions`] via `ExtHostTestManager`.
    fn dispatch_test_run_with_options(
        &mut self,
        controller_id: &str,
        options: ExtTestRunRequestOptions,
    ) {
        self.tasks_testing
            .dispatched_test_runs
            .push(DispatchedTestRequest {
                controller_id: controller_id.to_string(),
                options: options.clone(),
            });
        let Some(bridge) = self.language_bridge.as_ref().map(Arc::clone) else {
            return;
        };
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let cid = controller_id.to_string();
            handle.spawn(async move {
                let _ = bridge
                    .request_run_tests_with_options(&cid, &options)
                    .await;
            });
        }
    }

    fn dispatch_test_run_for_all(&mut self, profile_kind: u8) {
        let controller_ids: Vec<String> = self
            .language_bridge
            .as_ref()
            .map(|b| {
                b.test_manager
                    .list_controllers()
                    .into_iter()
                    .map(|c| c.id)
                    .collect()
            })
            .unwrap_or_default();
        for cid in controller_ids {
            self.dispatch_test_run_with_options(
                &cid,
                ExtTestRunRequestOptions {
                    profile_kind,
                    ..Default::default()
                },
            );
        }
    }

    fn dispatch_continuous_run_triggers(&mut self, triggers: Vec<ContinuousRunTrigger>) {
        for trigger in triggers {
            self.dispatch_test_run_with_options(
                &trigger.controller_id,
                ExtTestRunRequestOptions {
                    include: trigger.include_item_ids,
                    continuous: true,
                    profile_kind: 1,
                    ..Default::default()
                },
            );
        }
    }

    /// Notify `TestingSidebarView` when a document is saved and trigger continuous runs.
    pub fn notify_testing_file_saved(&mut self, saved_uri: &str) {
        let triggers = self.view.testing_view.on_file_saved(saved_uri);
        if !triggers.is_empty() {
            // `on_file_saved` already records `ContinuousRunTriggered` in `last_extended_action`.
            let _ = self.drain_testing_extended_actions();
        }
    }

    /// Drain and handle all pending [`TestingExtendedAction`]s from `TestingSidebarView`.
    pub fn drain_testing_extended_actions(&mut self) -> bool {
        let mut handled_any = false;
        while let Some(action) = self.view.testing_view.take_extended_action() {
            handled_any = true;
            self.handle_testing_extended_action(action);
        }
        handled_any
    }

    pub fn handle_testing_extended_action(&mut self, action: TestingExtendedAction) {
        match action {
            TestingExtendedAction::RunItem {
                controller_id,
                item_id,
            }
            | TestingExtendedAction::RunAtCursor {
                controller_id,
                item_id,
            } => {
                self.dispatch_test_run_with_options(
                    &controller_id,
                    ExtTestRunRequestOptions {
                        include: vec![item_id],
                        profile_kind: 1,
                        ..Default::default()
                    },
                );
            }
            TestingExtendedAction::DebugAll => {
                self.dispatch_test_run_for_all(2);
            }
            TestingExtendedAction::DebugController(controller_id) => {
                self.dispatch_test_run_with_options(
                    &controller_id,
                    ExtTestRunRequestOptions {
                        profile_kind: 2,
                        ..Default::default()
                    },
                );
            }
            TestingExtendedAction::DebugItem {
                controller_id,
                item_id,
            }
            | TestingExtendedAction::DebugAtCursor {
                controller_id,
                item_id,
            } => {
                self.dispatch_test_run_with_options(
                    &controller_id,
                    ExtTestRunRequestOptions {
                        include: vec![item_id],
                        profile_kind: 2,
                        ..Default::default()
                    },
                );
            }
            TestingExtendedAction::RunWithCoverage {
                controller_id,
                item_id,
            } => {
                if let Some(cid) = controller_id {
                    self.dispatch_test_run_with_options(
                        &cid,
                        ExtTestRunRequestOptions {
                            include: item_id.into_iter().collect(),
                            profile_kind: 3,
                            ..Default::default()
                        },
                    );
                } else {
                    self.dispatch_test_run_for_all(3);
                }
            }
            TestingExtendedAction::CancelRun {
                controller_id,
                run_id,
            } => {
                self.tasks_testing
                    .dispatched_test_cancels
                    .push((controller_id.clone(), run_id.clone()));
                if let Some(bridge) = self.language_bridge.as_ref().map(Arc::clone) {
                    let _ = bridge.test_manager.cancel_run(&run_id);
                    if let Ok(handle) = tokio::runtime::Handle::try_current() {
                        handle.spawn(async move {
                            let _ = bridge
                                .request_cancel_test_run(&controller_id, &run_id)
                                .await;
                        });
                    }
                }
            }
            TestingExtendedAction::ContinuousRunTriggered(triggers) => {
                self.dispatch_continuous_run_triggers(triggers);
            }
            TestingExtendedAction::OpenStackFrame(frame) => {
                let target = frame.path.as_deref().or(frame.uri.as_deref());
                if let Some(raw) = target {
                    let _ = self.open_file_link_at(
                        raw,
                        frame.line.map(|l| l as usize),
                        frame.column.map(|c| c as usize),
                        None,
                    );
                }
            }
            TestingExtendedAction::OpenCoverageFile(uri) => {
                let _ = self.open_file_link_at(&uri, None, None, None);
            }
            TestingExtendedAction::OpenPeek { .. } => {
                self.view.focused_region = FocusedRegion::Editor;
                self.sync_focus_context_keys();
            }
            TestingExtendedAction::ClosePeek => {
                self.view.focused_region = FocusedRegion::Editor;
                self.sync_focus_context_keys();
            }
            TestingExtendedAction::ToggleGlobalContinuousRun(enabled) => {
                self.view.announce_live(if enabled {
                    "Continuous test run enabled"
                } else {
                    "Continuous test run disabled"
                });
            }
            TestingExtendedAction::ToggleControllerContinuousRun { enabled, .. }
            | TestingExtendedAction::ToggleItemContinuousRun { enabled, .. } => {
                self.view.announce_live(if enabled {
                    "Watching test item for changes"
                } else {
                    "Stopped watching test item"
                });
            }
            TestingExtendedAction::ClearResultsHistory
            | TestingExtendedAction::SelectRun(_)
            | TestingExtendedAction::ToggleExpand { .. }
            | TestingExtendedAction::ExpandAll
            | TestingExtendedAction::CollapseAll
            | TestingExtendedAction::FilterChanged(_) => {}
        }
    }

    /// Execute built-in testing commands (`testing.runAtCursor`, `testing.debugAtCursor`,
    /// `testing.runWithCoverage`, `testing.showMostRecentOutput`, `testing.cancelRun`).
    pub(super) fn handle_testing_wiring_command(&mut self, command_id: &str) -> bool {
        match command_id {
            "testing.runAtCursor" | "testing.debugAtCursor" => {
                let active_uri = self
                    .view
                    .editor_area
                    .model
                    .current_group_ref()
                    .active_tab()
                    .map(|t| t.uri.clone());
                let cursor_line = self
                    .view
                    .editor_area
                    .active_editor()
                    .map(|ed| ed.cursor_state.primary().active.line.min(u32::MAX as usize) as u32);
                if let (Some(uri), Some(line)) = (active_uri, cursor_line) {
                    let _ = if command_id == "testing.runAtCursor" {
                        self.view.testing_view.run_at_cursor(&uri, line)
                    } else {
                        self.view.testing_view.debug_at_cursor(&uri, line)
                    };
                    // `run_at_cursor` / `debug_at_cursor` already record the action in `last_extended_action`.
                    let _ = self.drain_testing_extended_actions();
                }
                true
            }
            "testing.coverageAll" | "testing.runWithCoverage" => {
                self.handle_testing_extended_action(TestingExtendedAction::RunWithCoverage {
                    controller_id: None,
                    item_id: None,
                });
                true
            }
            "testing.debugAll" => {
                self.handle_testing_extended_action(TestingExtendedAction::DebugAll);
                true
            }
            "testing.showMostRecentOutput" | "workbench.panel.testResults.view.focus" => {
                self.view.layout.mutate(|l| {
                    l.panel_visible = true;
                    l.set_panel_tab("test_results");
                });
                self.view.focused_region = FocusedRegion::Panel;
                self.sync_focus_context_keys();
                true
            }
            _ => false,
        }
    }
}
