//! DAP (Debug Adapter Protocol) Workbench Integration (M6.2):
//! - Floating [`DebugToolbarView`]
//! - Complete [`DebugSidebarView`] (Variables with lazy expand & inline `setVariable`,
//!   Watch expressions, Multi-session / Multi-thread Call Stack with per-thread pause/continue
//!   & `restartFrame`, Complete Breakpoints incl. conditional/hit-count/logpoint/column/function/
//!   exception/data breakpoints, Multi-root & Compound Launch Config dropdown, and DAP reverse-request
//!   + `stderr` bridge)
//! - Scrollable interactive [`DebugConsoleView`] (REPL `TextInputState`, history, DAP `completions`,
//!   expandable structured objects, ANSI/stderr coloring, filter)
//! - [`DebugHoverModel`], [`InlineDebugValue`], [`DisassemblyView`], and [`MemoryHexView`]

pub mod breakpoints;
pub mod console;
pub mod debugger_pick;
pub mod views;
pub mod watch;

pub use breakpoints::{
    BreakpointConditionEditor, BreakpointEditField, BreakpointEditTarget, BreakpointsSectionState,
    ManagedDataBreakpoint, ManagedExceptionFilter, ManagedFunctionBreakpoint,
    ManagedSourceBreakpoint,
};
pub use console::{parse_ansi_segments, DebugConsoleEntry, DebugConsoleView};
pub use views::{
    base64_decode, base64_encode, compute_inline_debug_values, DebugHoverModel, DisassemblyAction,
    DisassemblyView, InlineDebugValue, MemoryHexView, MemoryViewAction,
};
pub use watch::{WatchExpression, WatchSectionState};

use crate::text_input::{TextInputRenderStyle, TextInputState};
use parking_lot::{Mutex, RwLock};
use rustcode_ext_host::debug::{ExtDebugBreakpoint, ExtDebugSessionState};
use rustcode_ext_host::manifest::DebuggerContribution;
use rustcode_platform::os_ux::ClipboardBackend;
use rustcode_platform::render::{
    Edges, EventResult, FontMetrics, GlyphRun,
    InputEvent, KeyCode, MouseButton, Point, Quad, Rect, Rgba, Scene, Shadow, View,
    WorkbenchThemeStyles,
};
use rustcode_platform::Localizer;
use rustcode_protocols::dap::{
    discover_workspace_launch_configs, load_launch_json, Capabilities, CompoundConfiguration,
    ContinuedEventBody, DapClient, DapError, DapEvent, DapMessage, FolderLaunchConfigs,
    LaunchConfigError, LaunchConfiguration, OutputEventBody, RunInTerminalRequestArguments,
    RunInTerminalResponseBody, Scope, Source, SourceBreakpoint, StackFrame,
    StartDebuggingRequestArguments, StderrEventBody, StoppedEventBody, Thread, Variable,
};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DebugToolbarAction {
    Continue,
    Pause,
    StepOver,
    StepInto,
    StepOut,
    Restart,
    Stop,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DebugViewAction {
    Toolbar(DebugToolbarAction),
    SelectFrame {
        frame_id: u32,
        path: Option<String>,
        line: u32,
    },
    JumpToBreakpoint {
        path: String,
        line: u32,
    },
    ToggleBreakpoint {
        path: String,
        line: u32,
    },
    EvaluateExpression {
        expression: String,
    },
    StartDebugging {
        config_index: Option<usize>,
    },
    SelectLaunchConfig(usize),
    ToggleVariables,
    ToggleCallStack,
    ToggleBreakpoints,
}

/// Extended M6.2 Debug UI actions queued separately to preserve exhaustive `DebugViewAction` matches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DebugExtendedAction {
    ExpandVariables {
        variables_reference: u32,
    },
    SetVariable {
        variables_reference: u32,
        name: String,
        value: String,
    },
    CopyVariableValue(String),
    CopyVariableExpression(String),
    EvaluateWatch {
        id: u64,
        expression: String,
    },
    EvaluateAllWatches,
    SyncSourceBreakpoints {
        path: Option<String>,
    },
    SyncFunctionBreakpoints,
    SyncExceptionBreakpoints,
    SyncDataBreakpoints,
    PauseThread {
        session_id: Option<String>,
        thread_id: i64,
    },
    ContinueThread {
        session_id: Option<String>,
        thread_id: i64,
    },
    RestartFrame {
        frame_id: u32,
    },
    SelectSubSession(String),
    StartCompound {
        name: String,
    },
    AddLaunchConfiguration,
    RequestCompletions {
        text: String,
        column: u32,
    },
    OpenDisassembly {
        memory_reference: String,
    },
    OpenMemoryView {
        memory_reference: String,
    },
}

/// Host-level DAP reverse-request, adapter `stderr`, and typed event payloads captured by
/// [`DebugSidebarView::attach_dap_client`] so Wave 3 can wire them directly to live Terminal/Window.
#[derive(Debug, Clone)]
pub enum DapBridgeEvent {
    RunInTerminal(RunInTerminalRequestArguments),
    StartDebugging(StartDebuggingRequestArguments),
    AdapterStderr(StderrEventBody),
    TypedEvent(DapEvent),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DebugOutputEntry {
    pub category: String, // "stdout", "stderr", "console"
    pub text: String,
}

/// Per-session state inside multi-session / compound Call Stack debugging.
#[derive(Debug, Clone, Default)]
pub struct DebugSubSession {
    pub id: String,
    pub name: String,
    pub session_type: String,
    pub is_paused: bool,
    pub active_thread_id: Option<i64>,
    pub active_frame_id: Option<u32>,
    pub threads: Vec<Thread>,
    pub thread_paused: HashMap<i64, bool>,
    pub thread_frames: HashMap<i64, Vec<StackFrame>>,
    pub expanded: bool,
}

/// Active debug session state shared across workbench views.
#[derive(Debug, Clone, Default)]
pub struct DebugSessionState {
    pub is_active: bool,
    pub is_paused: bool,
    pub active_thread_id: Option<i64>,
    pub active_frame_id: Option<u32>,
    pub threads: Vec<Thread>,
    pub call_stack: Vec<StackFrame>,
    pub scopes: Vec<Scope>,
    pub variables: HashMap<u32, Vec<Variable>>, // keyed by variables_reference
    pub breakpoints: HashMap<String, Vec<SourceBreakpoint>>, // keyed by file path
    pub console_output: Vec<DebugOutputEntry>,
    /// Multi-session compound debug sessions for Call Stack tree.
    pub sessions: Vec<DebugSubSession>,
    pub active_session_id: Option<String>,
    /// Per-thread pause states & cached stack frames for the active session.
    pub thread_paused: HashMap<i64, bool>,
    pub thread_frames: HashMap<i64, Vec<StackFrame>>,
    pub capabilities: Option<Capabilities>,
    pub loaded_sources: Vec<Source>,
}

impl DebugSessionState {
    pub fn sample_session() -> Self {
        let frames = vec![
            StackFrame {
                id: 10,
                name: "calculate_sum(a: 10, b: 20)".to_string(),
                source: Some(Source {
                    name: Some("main.rs".to_string()),
                    path: Some("src/main.rs".to_string()),
                    source_reference: None,
                }),
                line: 14,
                column: 5,
            },
            StackFrame {
                id: 11,
                name: "main()".to_string(),
                source: Some(Source {
                    name: Some("main.rs".to_string()),
                    path: Some("src/main.rs".to_string()),
                    source_reference: None,
                }),
                line: 22,
                column: 1,
            },
        ];
        let mut thread_paused = HashMap::new();
        thread_paused.insert(1, true);
        let mut thread_frames = HashMap::new();
        thread_frames.insert(1, frames.clone());

        let mut session = Self {
            is_active: true,
            is_paused: true,
            active_thread_id: Some(1),
            active_frame_id: Some(10),
            threads: vec![Thread {
                id: 1,
                name: "main thread".to_string(),
            }],
            call_stack: frames,
            scopes: vec![
                Scope {
                    name: "Locals".to_string(),
                    variables_reference: 100,
                    expensive: false,
                    named_variables: Some(2),
                    indexed_variables: None,
                },
                Scope {
                    name: "Globals".to_string(),
                    variables_reference: 200,
                    expensive: true,
                    named_variables: Some(1),
                    indexed_variables: None,
                },
            ],
            variables: HashMap::new(),
            breakpoints: HashMap::new(),
            console_output: vec![
                DebugOutputEntry {
                    category: "stdout".to_string(),
                    text: "[lldb] Launching target process...\n".to_string(),
                },
                DebugOutputEntry {
                    category: "console".to_string(),
                    text: "Process 1234 stopped at breakpoint 1: src/main.rs:14\n".to_string(),
                },
            ],
            sessions: Vec::new(),
            active_session_id: None,
            thread_paused,
            thread_frames,
            capabilities: None,
            loaded_sources: Vec::new(),
        };

        session.variables.insert(
            100,
            vec![
                Variable {
                    name: "a".to_string(),
                    value: "10".to_string(),
                    type_name: Some("i32".to_string()),
                    variables_reference: 0,
                    evaluate_name: Some("a".to_string()),
                },
                Variable {
                    name: "b".to_string(),
                    value: "20".to_string(),
                    type_name: Some("i32".to_string()),
                    variables_reference: 0,
                    evaluate_name: Some("b".to_string()),
                },
            ],
        );

        let bp_list = vec![SourceBreakpoint::new(14)];
        session.breakpoints.insert("src/main.rs".to_string(), bp_list);

        session
    }

    pub fn toggle_breakpoint(&mut self, path: &str, line: u32) -> bool {
        let list = self.breakpoints.entry(path.to_string()).or_default();
        if let Some(pos) = list.iter().position(|b| b.line == line) {
            list.remove(pos);
            false
        } else {
            list.push(SourceBreakpoint::new(line));
            true
        }
    }

    /// Register or update a sub-session in compound / multi-session debugging.
    pub fn upsert_sub_session(&mut self, sub: DebugSubSession) {
        self.is_active = true;
        if let Some(existing) = self.sessions.iter_mut().find(|s| s.id == sub.id) {
            *existing = sub;
        } else {
            if self.active_session_id.is_none() {
                self.active_session_id = Some(sub.id.clone());
            }
            self.sessions.push(sub);
        }
    }

    pub fn remove_sub_session(&mut self, id: &str) {
        self.sessions.retain(|s| s.id != id);
        if self.active_session_id.as_deref() == Some(id) {
            self.active_session_id = self.sessions.first().map(|s| s.id.clone());
        }
        if self.sessions.is_empty() && self.threads.is_empty() {
            self.is_active = false;
            self.is_paused = false;
        }
    }
}

/// Floating Debug Toolbar positioned at top-center of editor.
pub struct DebugToolbarView {
    pub is_visible: bool,
    pub is_paused: bool,
    pub last_action: Option<DebugToolbarAction>,
    button_bounds: RwLock<Vec<(Rect, DebugToolbarAction)>>,
}

impl Default for DebugToolbarView {
    fn default() -> Self {
        Self::new()
    }
}

impl DebugToolbarView {
    pub fn new() -> Self {
        Self {
            is_visible: false,
            is_paused: false,
            last_action: None,
            button_bounds: RwLock::new(Vec::new()),
        }
    }

    pub fn is_running(&self) -> bool {
        self.is_visible
    }

    pub fn on_session_started(&mut self, paused: bool) {
        self.is_visible = true;
        self.is_paused = paused;
    }

    pub fn on_session_stopped(&mut self) {
        self.is_visible = false;
        self.is_paused = false;
        self.last_action = None;
    }

    pub fn set_paused(&mut self, paused: bool) {
        self.is_paused = paused;
    }

    pub fn toolbar_bounds(&self, container_bounds: Rect) -> Rect {
        let width = 230.0;
        let height = 32.0;
        let x = container_bounds.min_x() + (container_bounds.width() - width) / 2.0;
        let y = container_bounds.min_y() + 8.0;
        Rect::from_xywh(x, y, width, height)
    }
}

impl View for DebugToolbarView {
    fn render(
        &self,
        bounds: Rect,
        theme: &WorkbenchThemeStyles,
        font: &FontMetrics,
        scene: &mut Scene,
    ) {
        if !self.is_visible {
            return;
        }

        scene.push_shadow(Shadow {
            bounds,
            offset: Point::new(0.0, 3.0),
            blur: 8.0,
            spread: 0.0,
            color: Rgba::new(0.0, 0.0, 0.0, 0.35),
        });

        scene.push_quad(
            Quad::new(bounds)
                .with_background(theme.chrome.debug_toolbar_bg)
                .with_border_edges(theme.panel_border, Edges::all(1.0))
                .with_corner_radius(4.0),
        );

        let buttons = [
            (
                if self.is_paused { "$(debug-continue)" } else { "$(debug-pause)" },
                if self.is_paused {
                    DebugToolbarAction::Continue
                } else {
                    DebugToolbarAction::Pause
                },
                theme.editor_info_foreground,
            ),
            ("$(debug-step-over)", DebugToolbarAction::StepOver, theme.editor_info_foreground),
            ("$(debug-step-into)", DebugToolbarAction::StepInto, theme.editor_info_foreground),
            ("$(debug-step-out)", DebugToolbarAction::StepOut, theme.editor_info_foreground),
            ("$(debug-restart)", DebugToolbarAction::Restart, theme.git.added),
            ("$(debug-stop)", DebugToolbarAction::Stop, theme.editor_error_foreground),
        ];

        let slot_w = bounds.width() / buttons.len() as f32;
        let mut targets = Vec::with_capacity(buttons.len());

        for (idx, (label, action, color)) in buttons.iter().enumerate() {
            let slot_x = bounds.min_x() + idx as f32 * slot_w;
            let slot_rect = Rect::from_xywh(slot_x, bounds.min_y(), slot_w, bounds.height());
            targets.push((slot_rect, action.clone()));

            crate::hover::push_centered_codicon(scene, label, slot_rect, 16.0, *color, font);
        }

        *self.button_bounds.write() = targets;
    }

    fn handle_event(&mut self, event: &InputEvent, bounds: Rect) -> EventResult {
        if !self.is_visible {
            return EventResult::Ignored;
        }

        match event {
            InputEvent::MouseDown(mouse) => {
                if !bounds.contains(mouse.position) {
                    return EventResult::Ignored;
                }
                let targets = self.button_bounds.read().clone();
                for (rect, action) in targets {
                    if rect.contains(mouse.position) {
                        self.last_action = Some(action);
                        return EventResult::Consumed;
                    }
                }
                EventResult::Ignored
            }
            InputEvent::KeyDown(key) => {
                let action = match key.key {
                    KeyCode::F5 => {
                        if key.modifiers.ctrl {
                            Some(DebugToolbarAction::Restart)
                        } else if key.modifiers.shift {
                            Some(DebugToolbarAction::Stop)
                        } else {
                            Some(if self.is_paused {
                                DebugToolbarAction::Continue
                            } else {
                                DebugToolbarAction::Pause
                            })
                        }
                    }
                    KeyCode::F10 => Some(DebugToolbarAction::StepOver),
                    KeyCode::F11 => {
                        if key.modifiers.shift {
                            Some(DebugToolbarAction::StepOut)
                        } else {
                            Some(DebugToolbarAction::StepInto)
                        }
                    }
                    _ => None,
                };

                if let Some(act) = action {
                    self.last_action = Some(act);
                    EventResult::Consumed
                } else {
                    EventResult::Ignored
                }
            }
            _ => EventResult::Ignored,
        }
    }
}

#[derive(Debug, Clone)]
enum SidebarUiTarget {
    ToggleLaunchDropdown,
    SelectLaunchConfigItem(usize),
    SelectCompoundItem(String),
    AddLaunchConfigItem,
    ToggleWatchSection,
    AddWatchButton,
    RemoveWatchItem(u64),
    ToggleWatchExpand(u64),
    EditWatchItem(u64),
    ToggleVarExpand(u32),
    StartEditVariable {
        parent_ref: u32,
        name: String,
        current_value: String,
    },
    CopyVariableValue(String),
    ToggleSubSession(String),
    PauseThread {
        session_id: Option<String>,
        thread_id: i64,
    },
    ContinueThread {
        session_id: Option<String>,
        thread_id: i64,
    },
    RestartFrame(u32),
    ToggleGlobalBreakpoints,
    RemoveAllBreakpoints,
    AddFunctionBreakpointButton,
    ToggleSourceBpEnabled(u64),
    EditSourceBpCondition(u64),
    RemoveSourceBp(u64),
    ToggleFunctionBpEnabled(u64),
    RemoveFunctionBp(u64),
    ToggleExceptionFilter(String),
    ToggleDataBpEnabled(u64),
    RemoveDataBp(u64),
}

/// Debug Sidebar view (Launch selector, Variables, Watch, Call Stack, Breakpoints).
pub struct DebugSidebarView {
    pub session: DebugSessionState,
    pub launch_configurations: Vec<LaunchConfiguration>,
    pub launch_compounds: Vec<CompoundConfiguration>,
    pub multi_root_configs: Vec<FolderLaunchConfigs>,
    pub contributed_debuggers: Vec<DebuggerContribution>,
    pub ext_sessions: Vec<ExtDebugSessionState>,
    pub active_launch_config_index: Option<usize>,
    pub active_compound_name: Option<String>,
    pub launch_dropdown_open: bool,
    pub variables_collapsed: bool,
    pub callstack_collapsed: bool,
    pub breakpoints_collapsed: bool,
    pub watch: WatchSectionState,
    pub breakpoints_state: BreakpointsSectionState,
    /// Variable references currently expanded in the Variables tree.
    pub expanded_variables: HashSet<u32>,
    /// Active inline `Set Value` editor state: `(parent_variables_reference, variable_name)`.
    pub editing_variable: Option<(u32, String)>,
    pub variable_edit_text: String,
    pub variable_edit_input: TextInputState,
    pub scroll_top: f32,
    pub clipboard: Option<Arc<dyn ClipboardBackend>>,
    pub last_action: Option<DebugViewAction>,
    pub pending_extended_actions: Vec<DebugExtendedAction>,
    pub pending_bridge_events: Arc<Mutex<Vec<DapBridgeEvent>>>,
    pub localizer: Localizer,
    pub click_targets: RwLock<Vec<(Rect, DebugViewAction)>>,
    ui_targets: RwLock<Vec<(Rect, SidebarUiTarget)>>,
    last_content_height: RwLock<f32>,
}

impl Default for DebugSidebarView {
    fn default() -> Self {
        Self::new(DebugSessionState::default())
    }
}

impl DebugSidebarView {
    pub fn empty() -> Self {
        Self::default()
    }

    pub fn new(session: DebugSessionState) -> Self {
        let mut breakpoints_state = BreakpointsSectionState::new();
        breakpoints_state.sync_from_legacy_map(&session.breakpoints);
        Self {
            session,
            launch_configurations: Vec::new(),
            launch_compounds: Vec::new(),
            multi_root_configs: Vec::new(),
            contributed_debuggers: Vec::new(),
            ext_sessions: Vec::new(),
            active_launch_config_index: None,
            active_compound_name: None,
            launch_dropdown_open: false,
            variables_collapsed: false,
            callstack_collapsed: false,
            breakpoints_collapsed: false,
            watch: WatchSectionState::new(),
            breakpoints_state,
            expanded_variables: HashSet::new(),
            editing_variable: None,
            variable_edit_text: String::new(),
            variable_edit_input: TextInputState::new(),
            scroll_top: 0.0,
            clipboard: None,
            last_action: None,
            pending_extended_actions: Vec::new(),
            pending_bridge_events: Arc::new(Mutex::new(Vec::new())),
            localizer: Localizer::default(),
            click_targets: RwLock::new(Vec::new()),
            ui_targets: RwLock::new(Vec::new()),
            last_content_height: RwLock::new(0.0),
        }
    }

    pub fn set_clipboard_backend(&mut self, clipboard: Arc<dyn ClipboardBackend>) {
        self.clipboard = Some(clipboard);
    }

    pub fn take_extended_actions(&mut self) -> Vec<DebugExtendedAction> {
        std::mem::take(&mut self.pending_extended_actions)
    }

    /// Connect cleanly to a [`DapClient`]'s reverse requests (`runInTerminal`, `startDebugging`),
    /// adapter `stderr`, and typed event stream so Wave 3 wires them directly to live Terminal/Window.
    pub fn attach_dap_client(&mut self, client: &DapClient) {
        let queue_term = Arc::clone(&self.pending_bridge_events);
        client.on_run_in_terminal(move |args| {
            queue_term
                .lock()
                .push(DapBridgeEvent::RunInTerminal(args.clone()));
            Ok(RunInTerminalResponseBody::default())
        });

        let queue_start = Arc::clone(&self.pending_bridge_events);
        client.on_start_debugging(move |args| {
            queue_start
                .lock()
                .push(DapBridgeEvent::StartDebugging(args.clone()));
            Ok(())
        });

        let queue_stderr = Arc::clone(&self.pending_bridge_events);
        client.on_stderr(move |err| {
            queue_stderr
                .lock()
                .push(DapBridgeEvent::AdapterStderr(err.clone()));
        });

        let queue_events = Arc::clone(&self.pending_bridge_events);
        client.add_typed_event_listener(move |ev| {
            queue_events
                .lock()
                .push(DapBridgeEvent::TypedEvent(ev.clone()));
        });
    }

    /// Process queued `stderr` and typed DAP events into sidebar/console state, returning
    /// host-level reverse-request events (`RunInTerminal`, `StartDebugging`) for Window/Terminal.
    pub fn drain_bridge_events(
        &mut self,
        mut console: Option<&mut DebugConsoleView>,
    ) -> Vec<DapBridgeEvent> {
        let events = {
            let mut guard = self.pending_bridge_events.lock();
            std::mem::take(&mut *guard)
        };
        let mut unhandled = Vec::new();
        for ev in events {
            match ev {
                DapBridgeEvent::AdapterStderr(stderr) => {
                    self.append_console_output("stderr", &stderr.output);
                    if let Some(ref mut c) = console {
                        c.append_output("stderr", &stderr.output);
                    }
                }
                DapBridgeEvent::TypedEvent(dap_ev) => {
                    self.apply_typed_dap_event(&dap_ev, console.as_deref_mut());
                }
                host_req @ (DapBridgeEvent::RunInTerminal(_)
                | DapBridgeEvent::StartDebugging(_)) => {
                    unhandled.push(host_req);
                }
            }
        }
        unhandled
    }

    pub fn apply_typed_dap_event(
        &mut self,
        ev: &DapEvent,
        mut console: Option<&mut DebugConsoleView>,
    ) {
        match ev {
            DapEvent::Stopped(b) => {
                self.session.is_active = true;
                self.session.is_paused = true;
                if let Some(tid) = b.thread_id {
                    self.session.active_thread_id = Some(tid);
                    self.session.thread_paused.insert(tid, true);
                }
                if b.all_threads_stopped.unwrap_or(false) {
                    let tids: Vec<i64> = self.session.threads.iter().map(|t| t.id).collect();
                    for tid in tids {
                        self.session.thread_paused.insert(tid, true);
                    }
                }
                if let Some(desc) = b.description.as_ref().or(b.text.as_ref()) {
                    let line = format!("{desc}\n");
                    self.append_console_output("console", &line);
                    if let Some(ref mut c) = console {
                        c.append_output("console", &line);
                    }
                }
                if !self.watch.expressions.is_empty() {
                    self.pending_extended_actions
                        .push(DebugExtendedAction::EvaluateAllWatches);
                }
            }
            DapEvent::Continued(b) => {
                if b.all_threads_continued.unwrap_or(true) {
                    self.session.is_paused = false;
                    for paused in self.session.thread_paused.values_mut() {
                        *paused = false;
                    }
                } else {
                    self.session.thread_paused.insert(b.thread_id, false);
                    if self.session.active_thread_id == Some(b.thread_id) {
                        self.session.is_paused = false;
                    }
                }
            }
            DapEvent::Terminated(_) | DapEvent::Exited(_) => {
                self.on_session_terminated();
            }
            DapEvent::Output(b) => {
                let cat = b.category.as_deref().unwrap_or("stdout");
                self.append_console_output(cat, &b.output);
                if let Some(ref mut c) = console {
                    c.append_output(cat, &b.output);
                }
            }
            DapEvent::Stderr(b) => {
                self.append_console_output("stderr", &b.output);
                if let Some(ref mut c) = console {
                    c.append_output("stderr", &b.output);
                }
            }
            DapEvent::Capabilities(b) => {
                self.session.capabilities = Some(b.capabilities.clone());
                self.breakpoints_state
                    .update_exception_filters_from_capabilities(&b.capabilities);
            }
            DapEvent::LoadedSource(b) => {
                if b.reason == "removed" {
                    self.session
                        .loaded_sources
                        .retain(|s| s.path != b.source.path || s.name != b.source.name);
                } else if !self
                    .session
                    .loaded_sources
                    .iter()
                    .any(|s| s.path == b.source.path && s.name == b.source.name)
                {
                    self.session.loaded_sources.push(b.source.clone());
                }
            }
            DapEvent::Breakpoint(b) => {
                if let (Some(src), Some(line)) = (
                    b.breakpoint.source.as_ref().and_then(|s| s.path.as_deref()),
                    b.breakpoint.line,
                ) {
                    if let Some(bp) = self
                        .breakpoints_state
                        .source_breakpoints
                        .iter_mut()
                        .find(|m| m.path == src && m.line == line)
                    {
                        bp.verified = b.breakpoint.verified;
                        bp.message = b.breakpoint.message.clone();
                    }
                }
            }
            DapEvent::Thread(b) if b.reason == "exited" => {
                self.session.threads.retain(|t| t.id != b.thread_id);
                self.session.thread_paused.remove(&b.thread_id);
                self.session.thread_frames.remove(&b.thread_id);
            }
            _ => {}
        }
    }

    /// Register extension-contributed `contributes.debuggers` metadata and seed any
    /// `initialConfigurations` into `launch_configurations` when not already present.
    pub fn register_contributed_debuggers(&mut self, debuggers: &[DebuggerContribution]) {
        for dbg in debuggers {
            if let Some(existing) = self
                .contributed_debuggers
                .iter_mut()
                .find(|d| d.debugger_type == dbg.debugger_type)
            {
                *existing = dbg.clone();
            } else {
                self.contributed_debuggers.push(dbg.clone());
            }
            if let Some(init_val) = &dbg.initial_configurations {
                let items: Vec<&serde_json::Value> = match init_val {
                    serde_json::Value::Array(arr) => arr.iter().collect(),
                    obj @ serde_json::Value::Object(_) => vec![obj],
                    _ => Vec::new(),
                };
                for item in items {
                    if let Ok(cfg) = serde_json::from_value::<LaunchConfiguration>(item.clone()) {
                        if !self
                            .launch_configurations
                            .iter()
                            .any(|c| c.name == cfg.name && c.adapter_type == cfg.adapter_type)
                        {
                            self.launch_configurations.push(cfg);
                        }
                    }
                }
            }
        }
        if self.active_launch_config_index.is_none() && !self.launch_configurations.is_empty() {
            self.active_launch_config_index = Some(0);
        }
    }

    /// Sync active extension debug sessions and breakpoints from `ExtHostDebugManager`.
    pub fn sync_ext_debug_state(
        &mut self,
        sessions: Vec<ExtDebugSessionState>,
        breakpoints: &[ExtDebugBreakpoint],
    ) {
        let has_active_ext = sessions.iter().any(|s| s.is_active && !s.is_terminated);
        self.ext_sessions = sessions;
        if has_active_ext {
            self.session.is_active = true;
        }
        for bp in breakpoints {
            if let (Some(uri), Some(line)) = (bp.uri.as_deref(), bp.line) {
                let path = rustcode_platform::file_uri_to_path(uri)
                    .to_string_lossy()
                    .to_string();
                let entry = self.session.breakpoints.entry(path.clone()).or_default();
                let dap_line = line + 1;
                if !entry.iter().any(|existing| existing.line == dap_line) {
                    entry.push(SourceBreakpoint {
                        line: dap_line,
                        column: bp.character.map(|c| c + 1),
                        condition: bp.condition.clone(),
                        hit_condition: bp.hit_condition.clone(),
                        log_message: bp.log_message.clone(),
                    });
                }
                let bp_id = self.breakpoints_state.add_source_breakpoint(
                    path,
                    dap_line,
                    bp.character.map(|c| c + 1),
                );
                if let Some(m) = self
                    .breakpoints_state
                    .source_breakpoints
                    .iter_mut()
                    .find(|m| m.id == bp_id)
                {
                    m.enabled = bp.enabled;
                    if bp.condition.is_some() {
                        m.condition = bp.condition.clone();
                    }
                    if bp.hit_condition.is_some() {
                        m.hit_condition = bp.hit_condition.clone();
                    }
                    if bp.log_message.is_some() {
                        m.log_message = bp.log_message.clone();
                    }
                }
            }
        }
    }

    pub fn set_launch_configurations(&mut self, configs: Vec<LaunchConfiguration>) {
        self.launch_configurations = configs;
        self.active_compound_name = None;
        self.active_launch_config_index = if self.launch_configurations.is_empty() {
            None
        } else {
            Some(0)
        };
    }

    pub fn active_launch_configuration(&self) -> Option<&LaunchConfiguration> {
        self.active_launch_config_index
            .and_then(|idx| self.launch_configurations.get(idx))
    }

    pub fn select_launch_configuration(&mut self, index: usize) -> bool {
        if index < self.launch_configurations.len() {
            self.active_launch_config_index = Some(index);
            self.active_compound_name = None;
            true
        } else {
            false
        }
    }

    pub fn select_compound(&mut self, name: &str) -> bool {
        if self.launch_compounds.iter().any(|c| c.name == name) {
            self.active_compound_name = Some(name.to_string());
            true
        } else {
            false
        }
    }

    pub fn load_launch_json(&mut self, workspace_root: &Path) -> Result<usize, LaunchConfigError> {
        let parsed = load_launch_json(workspace_root)?;
        let count = parsed.configurations.len();
        self.launch_compounds = parsed.compounds;
        self.set_launch_configurations(parsed.configurations);
        Ok(count)
    }

    /// Populate the launch selector dropdown from multi-root workspace folders using
    /// `rustcode_protocols::dap::launch::discover_workspace_launch_configs`.
    pub fn load_workspace_launch_configs(&mut self, folders: &[(&str, &Path)]) -> usize {
        let folder_paths: Vec<PathBuf> = folders.iter().map(|(_, p)| p.to_path_buf()).collect();
        let mut discovered = discover_workspace_launch_configs(&folder_paths);
        for fc in &mut discovered {
            if let Some((custom_name, _)) = folders.iter().find(|(n, p)| !n.is_empty() && *p == fc.folder_path.as_path()) {
                fc.folder_name = (*custom_name).to_string();
            }
        }
        let mut all_configs = Vec::new();
        let mut all_compounds = Vec::new();
        for fc in &discovered {
            for cfg in &fc.config_file.configurations {
                let mut cloned = cfg.clone();
                if discovered.len() > 1 {
                    cloned.name = format!("{} ({})", cfg.name, fc.folder_name);
                }
                all_configs.push(cloned);
            }
            all_compounds.extend(fc.config_file.compounds.clone());
        }
        self.multi_root_configs = discovered;
        self.launch_compounds = all_compounds;
        let total = all_configs.len() + self.launch_compounds.len();
        self.set_launch_configurations(all_configs);
        total
    }

    pub fn on_session_started(&mut self) {
        self.session.is_active = true;
        self.session.is_paused = false;
    }

    pub fn on_session_terminated(&mut self) {
        self.session.is_active = false;
        self.session.is_paused = false;
        self.session.active_thread_id = None;
        self.session.active_frame_id = None;
        self.session.threads.clear();
        self.session.call_stack.clear();
        self.session.scopes.clear();
        self.session.variables.clear();
        self.session.sessions.clear();
        self.session.active_session_id = None;
        self.session.thread_paused.clear();
        self.session.thread_frames.clear();
        self.expanded_variables.clear();
        self.editing_variable = None;
        self.watch.clear_cached_values();
    }

    pub fn apply_threads(&mut self, threads: Vec<Thread>) {
        self.session.threads = threads;
        let still_valid = self
            .session
            .active_thread_id
            .is_some_and(|tid| self.session.threads.iter().any(|t| t.id == tid));
        if !still_valid {
            self.session.active_thread_id = self.session.threads.first().map(|t| t.id);
        }
    }

    pub fn apply_stack_frames(&mut self, frames: Vec<StackFrame>) {
        if let Some(tid) = self.session.active_thread_id {
            self.session.thread_frames.insert(tid, frames.clone());
        }
        self.session.call_stack = frames;
        let still_valid = self
            .session
            .active_frame_id
            .is_some_and(|fid| self.session.call_stack.iter().any(|f| f.id == fid));
        if !still_valid {
            self.session.active_frame_id = self.session.call_stack.first().map(|f| f.id);
        }
    }

    pub fn apply_scopes(&mut self, scopes: Vec<Scope>) {
        self.session.scopes = scopes;
    }

    pub fn apply_variables(&mut self, variables_reference: u32, vars: Vec<Variable>) {
        self.session.variables.insert(variables_reference, vars);
    }

    /// Lazy-expand or collapse a structured variable (`variablesReference > 0`).
    /// Returns `Some(variables_reference)` when child variables must be fetched from DAP.
    pub fn toggle_variable_expanded(&mut self, variables_reference: u32) -> Option<u32> {
        if variables_reference == 0 {
            return None;
        }
        if self.expanded_variables.contains(&variables_reference) {
            self.expanded_variables.remove(&variables_reference);
            None
        } else {
            self.expanded_variables.insert(variables_reference);
            if !self.session.variables.contains_key(&variables_reference) {
                self.pending_extended_actions
                    .push(DebugExtendedAction::ExpandVariables {
                        variables_reference,
                    });
                Some(variables_reference)
            } else {
                None
            }
        }
    }

    /// Begin inline `Set Value` editing for a variable under `parent_ref`.
    pub fn start_edit_variable(
        &mut self,
        parent_ref: u32,
        name: impl Into<String>,
        current_value: &str,
    ) {
        self.editing_variable = Some((parent_ref, name.into()));
        self.variable_edit_text = current_value.to_string();
        self.variable_edit_input
            .select_all(&self.variable_edit_text);
    }

    /// Commit inline variable edit and enqueue `DebugExtendedAction::SetVariable`.
    pub fn commit_edit_variable(&mut self) -> Option<DebugExtendedAction> {
        let (parent_ref, name) = self.editing_variable.take()?;
        let new_val = std::mem::take(&mut self.variable_edit_text);
        self.variable_edit_input.reset_to_end("");
        let action = DebugExtendedAction::SetVariable {
            variables_reference: parent_ref,
            name,
            value: new_val,
        };
        self.pending_extended_actions.push(action.clone());
        Some(action)
    }

    pub fn cancel_edit_variable(&mut self) {
        self.editing_variable = None;
        self.variable_edit_text.clear();
        self.variable_edit_input.reset_to_end("");
    }

    pub fn copy_variable_value(&mut self, var: &Variable) -> String {
        if let Some(cb) = &self.clipboard {
            let _ = cb.write_text(&var.value);
        }
        self.pending_extended_actions
            .push(DebugExtendedAction::CopyVariableValue(var.value.clone()));
        var.value.clone()
    }

    pub fn copy_variable_as_expression(&mut self, var: &Variable) -> String {
        let expr = var
            .evaluate_name
            .clone()
            .unwrap_or_else(|| var.name.clone());
        if let Some(cb) = &self.clipboard {
            let _ = cb.write_text(&expr);
        }
        self.pending_extended_actions
            .push(DebugExtendedAction::CopyVariableExpression(expr.clone()));
        expr
    }

    pub fn append_console_output(&mut self, category: &str, text: &str) {
        self.session.console_output.push(DebugOutputEntry {
            category: category.to_string(),
            text: text.to_string(),
        });
    }

    pub fn apply_dap_event(&mut self, msg: &DapMessage) {
        if let Some(typed) = DapEvent::from_message(msg) {
            self.apply_typed_dap_event(&typed, None);
            return;
        }
        let DapMessage::Event { event, body, .. } = msg else {
            return;
        };
        match event.as_str() {
            "stopped" => {
                self.session.is_active = true;
                self.session.is_paused = true;
                if let Some(b) = body
                    .as_ref()
                    .and_then(|v| serde_json::from_value::<StoppedEventBody>(v.clone()).ok())
                {
                    if let Some(tid) = b.thread_id {
                        self.session.active_thread_id = Some(tid);
                    }
                    if let Some(desc) = b.description.or(b.text) {
                        self.append_console_output("console", &format!("{}\n", desc));
                    }
                }
            }
            "continued" => {
                if let Some(b) = body
                    .as_ref()
                    .and_then(|v| serde_json::from_value::<ContinuedEventBody>(v.clone()).ok())
                {
                    if b.all_threads_continued.unwrap_or(true)
                        || self.session.active_thread_id == Some(b.thread_id)
                    {
                        self.session.is_paused = false;
                    }
                } else {
                    self.session.is_paused = false;
                }
            }
            "terminated" | "exited" => {
                self.on_session_terminated();
            }
            "output" => {
                if let Some(b) = body
                    .as_ref()
                    .and_then(|v| serde_json::from_value::<OutputEventBody>(v.clone()).ok())
                {
                    let cat = b.category.as_deref().unwrap_or("stdout");
                    self.append_console_output(cat, &b.output);
                }
            }
            _ => {}
        }
    }

    pub async fn sync_from_dap_client(
        &mut self,
        client: &DapClient,
        stopped_thread_id: Option<i64>,
    ) -> Result<(), DapError> {
        let threads = client.threads().await?;
        self.apply_threads(threads);
        self.session.is_active = true;
        self.session.is_paused = true;

        let target_thread = stopped_thread_id
            .or(self.session.active_thread_id)
            .or_else(|| self.session.threads.first().map(|t| t.id));
        self.session.active_thread_id = target_thread;

        if let Some(tid) = target_thread {
            self.session.thread_paused.insert(tid, true);
            let frames = client.stack_trace(tid).await?;
            self.apply_stack_frames(frames);

            if let Some(frame_id) = self.session.active_frame_id {
                let scopes = client.scopes(frame_id).await?;
                self.apply_scopes(scopes.clone());
                self.session.variables.clear();
                for scope in &scopes {
                    if scope.variables_reference > 0 && !scope.expensive {
                        if let Ok(vars) = client.variables(scope.variables_reference).await {
                            self.apply_variables(scope.variables_reference, vars);
                        }
                    }
                }
            } else {
                self.session.scopes.clear();
                self.session.variables.clear();
            }
        }

        // Automatically re-evaluate watch expressions on stop/step
        if !self.watch.expressions.is_empty() {
            let _ = self
                .watch
                .evaluate_all(client, self.session.active_frame_id)
                .await;
        }

        Ok(())
    }

    pub async fn dispatch_toolbar_action(
        &mut self,
        action: &DebugToolbarAction,
        client: &DapClient,
    ) -> Result<(), DapError> {
        let tid = self
            .session
            .active_thread_id
            .or_else(|| self.session.threads.first().map(|t| t.id));
        match action {
            DebugToolbarAction::Continue => {
                if let Some(thread_id) = tid {
                    client.continue_execution(thread_id).await?;
                    self.session.is_paused = false;
                    self.session.thread_paused.insert(thread_id, false);
                }
            }
            DebugToolbarAction::Pause => {
                if let Some(thread_id) = tid {
                    client
                        .send_request("pause", Some(serde_json::json!({ "threadId": thread_id })))
                        .await?;
                    self.session.is_paused = true;
                    self.session.thread_paused.insert(thread_id, true);
                }
            }
            DebugToolbarAction::StepOver => {
                if let Some(thread_id) = tid {
                    client.next(thread_id).await?;
                }
            }
            DebugToolbarAction::StepInto => {
                if let Some(thread_id) = tid {
                    client.step_in(thread_id).await?;
                }
            }
            DebugToolbarAction::StepOut => {
                if let Some(thread_id) = tid {
                    client.step_out(thread_id).await?;
                }
            }
            DebugToolbarAction::Restart => {
                client.restart().await?;
            }
            DebugToolbarAction::Stop => {
                client.disconnect(false).await?;
                self.on_session_terminated();
            }
        }
        Ok(())
    }

    pub async fn dispatch_view_action(
        &mut self,
        action: &DebugViewAction,
        client: &DapClient,
    ) -> Result<Option<String>, DapError> {
        match action {
            DebugViewAction::Toolbar(tb) => {
                self.dispatch_toolbar_action(tb, client).await?;
                Ok(None)
            }
            DebugViewAction::SelectFrame { frame_id, .. } => {
                self.session.active_frame_id = Some(*frame_id);
                let scopes = client.scopes(*frame_id).await?;
                self.apply_scopes(scopes.clone());
                self.session.variables.clear();
                for scope in &scopes {
                    if scope.variables_reference > 0 && !scope.expensive {
                        if let Ok(vars) = client.variables(scope.variables_reference).await {
                            self.apply_variables(scope.variables_reference, vars);
                        }
                    }
                }
                if !self.watch.expressions.is_empty() {
                    let _ = self.watch.evaluate_all(client, Some(*frame_id)).await;
                }
                Ok(None)
            }
            DebugViewAction::ToggleBreakpoint { path, .. } => {
                self.breakpoints_state
                    .sync_path_from_legacy_map(path, &self.session.breakpoints);
                let bps = self.breakpoints_state.active_source_breakpoints_for(path);
                let sent_empty = bps.is_empty();
                let _ = client.set_breakpoints(path, &bps).await?;
                self.breakpoints_state
                    .mark_source_path_synced(path, sent_empty);
                Ok(None)
            }
            DebugViewAction::EvaluateExpression { expression } => {
                let body = client
                    .evaluate(expression, self.session.active_frame_id)
                    .await?;
                self.append_console_output("console", &format!("{}\n", body.result));
                Ok(Some(body.result))
            }
            DebugViewAction::SelectLaunchConfig(idx) => {
                self.select_launch_configuration(*idx);
                Ok(None)
            }
            DebugViewAction::JumpToBreakpoint { .. }
            | DebugViewAction::StartDebugging { .. }
            | DebugViewAction::ToggleVariables
            | DebugViewAction::ToggleCallStack
            | DebugViewAction::ToggleBreakpoints => Ok(None),
        }
    }

    /// Dispatch any M6.2 [`DebugExtendedAction`] against a live [`DapClient`].
    pub async fn dispatch_extended_action(
        &mut self,
        action: &DebugExtendedAction,
        client: &DapClient,
    ) -> Result<(), DapError> {
        match action {
            DebugExtendedAction::ExpandVariables {
                variables_reference,
            } => {
                let vars = client.variables(*variables_reference).await?;
                self.apply_variables(*variables_reference, vars.clone());
                self.watch.apply_children(*variables_reference, vars);
            }
            DebugExtendedAction::SetVariable {
                variables_reference,
                name,
                value,
            } => {
                let resp = client.set_variable(*variables_reference, name, value).await?;
                if let Some(vars) = self.session.variables.get_mut(variables_reference) {
                    if let Some(var) = vars.iter_mut().find(|v| v.name == *name) {
                        var.value = resp.value;
                        if let Some(ty) = resp.type_name {
                            var.type_name = Some(ty);
                        }
                        if let Some(vref) = resp.variables_reference {
                            var.variables_reference = vref;
                        }
                    }
                }
            }
            DebugExtendedAction::EvaluateWatch { id, expression } => {
                match client
                    .evaluate(expression, self.session.active_frame_id)
                    .await
                {
                    Ok(body) => self.watch.apply_evaluation(*id, body),
                    Err(e) => self.watch.apply_error(*id, e.to_string()),
                }
            }
            DebugExtendedAction::EvaluateAllWatches => {
                self.watch
                    .evaluate_all(client, self.session.active_frame_id)
                    .await?;
            }
            DebugExtendedAction::SyncSourceBreakpoints { path } => {
                if let Some(p) = path {
                    let bps = self.breakpoints_state.active_source_breakpoints_for(p);
                    let sent_empty = bps.is_empty();
                    let _ = client.set_breakpoints(p, &bps).await?;
                    self.breakpoints_state
                        .mark_source_path_synced(p, sent_empty);
                } else {
                    self.breakpoints_state.sync_all_to_client(client).await?;
                }
            }
            DebugExtendedAction::SyncFunctionBreakpoints => {
                let bps = self.breakpoints_state.active_function_breakpoints();
                let sent_empty = bps.is_empty();
                let _ = client.set_function_breakpoints(&bps).await?;
                self.breakpoints_state
                    .mark_function_breakpoints_synced(sent_empty);
            }
            DebugExtendedAction::SyncExceptionBreakpoints => {
                let (ids, opts) = self.breakpoints_state.active_exception_filter_args();
                let _ = client.set_exception_breakpoints(&ids, opts, None).await?;
            }
            DebugExtendedAction::SyncDataBreakpoints => {
                let bps = self.breakpoints_state.active_data_breakpoints();
                let sent_empty = bps.is_empty();
                let _ = client.set_data_breakpoints(&bps).await?;
                self.breakpoints_state
                    .mark_data_breakpoints_synced(sent_empty);
            }
            DebugExtendedAction::PauseThread { thread_id, .. } => {
                client
                    .send_request("pause", Some(serde_json::json!({ "threadId": thread_id })))
                    .await?;
                self.session.thread_paused.insert(*thread_id, true);
                if self.session.active_thread_id == Some(*thread_id) {
                    self.session.is_paused = true;
                }
            }
            DebugExtendedAction::ContinueThread { thread_id, .. } => {
                client.continue_execution(*thread_id).await?;
                self.session.thread_paused.insert(*thread_id, false);
                if self.session.active_thread_id == Some(*thread_id) {
                    self.session.is_paused = false;
                }
            }
            DebugExtendedAction::RestartFrame { frame_id } => {
                client.restart_frame(*frame_id).await?;
            }
            DebugExtendedAction::SelectSubSession(sid) => {
                self.session.active_session_id = Some(sid.clone());
            }
            DebugExtendedAction::CopyVariableValue(_)
            | DebugExtendedAction::CopyVariableExpression(_)
            | DebugExtendedAction::StartCompound { .. }
            | DebugExtendedAction::AddLaunchConfiguration
            | DebugExtendedAction::RequestCompletions { .. }
            | DebugExtendedAction::OpenDisassembly { .. }
            | DebugExtendedAction::OpenMemoryView { .. } => {}
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn render_variable_tree(
        &self,
        parent_ref: u32,
        depth: usize,
        bounds: Rect,
        cur_y: &mut f32,
        theme: &WorkbenchThemeStyles,
        font: &FontMetrics,
        scene: &mut Scene,
        ui_targets: &mut Vec<(Rect, SidebarUiTarget)>,
        visited: &mut HashSet<u32>,
    ) {
        if depth > 12 {
            return;
        }
        let Some(vars) = self.session.variables.get(&parent_ref) else {
            return;
        };
        for var in vars {
            let row_rect = Rect::from_xywh(bounds.min_x(), *cur_y, bounds.width(), 20.0);
            let indent = 28.0 + (depth as f32) * 12.0;

            if self
                .editing_variable
                .as_ref()
                .is_some_and(|(pref, n)| *pref == parent_ref && n == &var.name)
            {
                let edit_rect = Rect::from_xywh(
                    bounds.min_x() + indent,
                    *cur_y + 1.0,
                    (bounds.width() - indent - 12.0).max(40.0),
                    18.0,
                );
                scene.push_finite_quad(
                    Quad::new(edit_rect)
                        .with_background(theme.widgets.input_bg)
                        .with_border_edges(theme.focus_border, Edges::all(1.0)),
                );
                let style = TextInputRenderStyle {
                    placeholder: "New value...",
                    font_size: font.font_size * 0.8,
                    text_color: theme.widgets.input_fg,
                    placeholder_color: theme.chrome.placeholder_fg,
                    selection_bg: theme.editor_selection,
                    selection_fg: theme.widgets.input_fg,
                    caret_color: theme.editor_cursor,
                    focused: true,
                    caret_visible: true,
                };
                self.variable_edit_input
                    .render(&self.variable_edit_text, edit_rect, font, &style, scene);
            } else {
                let expandable = var.variables_reference > 0;
                let expanded = expandable && self.expanded_variables.contains(&var.variables_reference);
                if expandable {
                    let arrow_rect =
                        Rect::from_xywh(bounds.min_x() + indent - 14.0, *cur_y, 16.0, 20.0);
                    ui_targets.push((arrow_rect, SidebarUiTarget::ToggleVarExpand(var.variables_reference)));
                    crate::section::push_twistie(
                        scene,
                        arrow_rect,
                        expanded,
                        theme.sidebar_header_fg,
                        font,
                    );
                }

                // Inline edit & copy buttons at right side of variable row
                let edit_btn = Rect::from_xywh(bounds.max_x() - 40.0, *cur_y + 2.0, 16.0, 16.0);
                ui_targets.push((
                    edit_btn,
                    SidebarUiTarget::StartEditVariable {
                        parent_ref,
                        name: var.name.clone(),
                        current_value: var.value.clone(),
                    },
                ));
                push_debug_centered_glyph(scene, "✎", edit_btn, theme.sidebar_header_fg, font, font.font_size * 0.78);

                let copy_btn = Rect::from_xywh(bounds.max_x() - 22.0, *cur_y + 2.0, 16.0, 16.0);
                ui_targets.push((copy_btn, SidebarUiTarget::CopyVariableValue(var.value.clone())));
                push_debug_centered_glyph(scene, "⎘", copy_btn, theme.sidebar_header_fg, font, font.font_size * 0.78);

                let var_display = format!(
                    "{}: {} ({})",
                    var.name,
                    var.value,
                    var.type_name.as_deref().unwrap_or("")
                );
                let row_text_y = *cur_y + ((20.0 - font.line_height) * 0.5).max(0.0);
                scene.push_finite_text(
                    GlyphRun::new(
                        var_display,
                        Point::new(bounds.min_x() + indent, row_text_y),
                        Rect::from_xywh(
                            bounds.min_x() + indent,
                            *cur_y,
                            (bounds.width() - indent - 44.0).max(20.0),
                            20.0,
                        ),
                        theme.editor_foreground,
                        font.font_size * 0.88,
                    )
                    .with_font_metrics(font),
                );
                let _ = row_rect;
            }
            *cur_y += 20.0;

            if var.variables_reference > 0
                && self.expanded_variables.contains(&var.variables_reference)
                && visited.insert(var.variables_reference)
            {
                self.render_variable_tree(
                    var.variables_reference,
                    depth + 1,
                    bounds,
                    cur_y,
                    theme,
                    font,
                    scene,
                    ui_targets,
                    visited,
                );
                visited.remove(&var.variables_reference);
            }
        }
    }
}


/// Draw the check box at the start of a Breakpoints row (`cur_y`, 20px tall); returns the x
/// where the row's next element starts.
fn push_breakpoint_checkbox(
    scene: &mut Scene,
    bounds: Rect,
    cur_y: f32,
    checked: bool,
    theme: &WorkbenchThemeStyles,
    font: &FontMetrics,
) -> f32 {
    let size = crate::checkbox::checkbox_size(font).min(16.0);
    let rect = Rect::from_xywh(bounds.min_x() + 12.0, cur_y + (20.0 - size) * 0.5, size, size);
    crate::checkbox::push_checkbox(scene, rect, checked, theme, font);
    rect.max_x() + 6.0
}

fn push_debug_centered_glyph(
    scene: &mut Scene,
    glyph: &str,
    rect: Rect,
    color: Rgba,
    font: &FontMetrics,
    font_size: f32,
) {
    if !rect.is_finite_positive() {
        return;
    }
    // Run and Debug draws VS Code's codicons, not text stand-ins.
    if let Some(icon) = debug_glyph_codicon(glyph) {
        crate::hover::push_centered_codicon(scene, icon, rect, 16.0, color, font);
        return;
    }
    let w = font.text_width_sized(glyph, font_size);
    let x = rect.min_x() + ((rect.width() - w) * 0.5).max(0.0);
    scene.push_finite_text(
        GlyphRun::new(glyph.to_string(), Point::new(x, rect.min_y()), rect, color, font_size)
            .with_font_metrics(font)
            .with_line_height(rect.height()),
    );
}

/// Codicon for a Run and Debug action glyph (`$(name)` labels pass through).
fn debug_glyph_codicon(glyph: &str) -> Option<&str> {
    Some(match glyph {
        g if g.starts_with("$(") => g,
        "×" => "$(close)",
        "✎" => "$(edit)",
        "+" => "$(add)",
        "↻" => "$(debug-restart-frame)",
        "▶" => "$(debug-continue)",
        "⏸" => "$(debug-pause)",
        "◉" | "○" => "$(activate-breakpoints)",
        _ => return None,
    })
}

fn render_debug_section_header(
    scene: &mut Scene,
    rect: Rect,
    collapsed: bool,
    title: &str,
    theme: &WorkbenchThemeStyles,
    font: &FontMetrics,
) {
    crate::section::push_section_header(scene, rect, collapsed, false, title, None, theme, font);
}

impl DebugSidebarView {
    /// VS Code's Run and Debug welcome content shows while nothing is configured or running.
    pub fn shows_start_view(&self) -> bool {
        !self.session.is_active
            && self.ext_sessions.is_empty()
            && self.launch_configurations.is_empty()
            && self.launch_compounds.is_empty()
    }

    /// Draws the "Run and Debug" button and the "create a launch.json file" link, returning the
    /// y where the sections below start.
    #[allow(clippy::too_many_arguments)]
    fn render_start_view(
        &self,
        bounds: Rect,
        top: f32,
        theme: &WorkbenchThemeStyles,
        font: &FontMetrics,
        scene: &mut Scene,
        targets: &mut Vec<(Rect, DebugViewAction)>,
        ui_targets: &mut Vec<(Rect, SidebarUiTarget)>,
    ) -> f32 {
        let pad = 20.0;
        let width = (bounds.width() - pad * 2.0).max(60.0);
        let text_size = font.font_size * 0.85;
        let mut y = top + 12.0;

        let button = Rect::from_xywh(bounds.min_x() + pad, y, width, 26.0);
        scene.push_finite_quad(
            Quad::new(button)
                .with_background(theme.widgets.button_bg)
                .with_corner_radius(2.0),
        );
        let label = "Run and Debug";
        let label_w = font.text_width_sized(label, text_size);
        scene.push_text(
            GlyphRun::new(
                label.to_string(),
                Point::new(
                    button.min_x() + ((button.width() - label_w) * 0.5).max(0.0),
                    button.min_y() + ((button.height() - font.line_height) * 0.5).max(0.0),
                ),
                button,
                theme.chrome.button_fg,
                text_size,
            )
            .with_font_metrics(font),
        );
        targets.push((button, DebugViewAction::StartDebugging { config_index: None }));
        y += button.height() + 12.0;

        let line_h = font.line_height.max(16.0);
        let intro = "To customize Run and Debug";
        scene.push_text(
            GlyphRun::new(
                intro.to_string(),
                Point::new(bounds.min_x() + pad, y),
                Rect::from_xywh(bounds.min_x() + pad, y, width, line_h),
                theme.sidebar_header_fg,
                text_size,
            )
            .with_font_metrics(font),
        );
        y += line_h;
        let link = "create a launch.json file.";
        let link_rect = Rect::from_xywh(
            bounds.min_x() + pad,
            y,
            font.text_width_sized(link, text_size).min(width),
            line_h,
        );
        scene.push_text(
            GlyphRun::new(
                link.to_string(),
                Point::new(link_rect.min_x(), y),
                link_rect,
                theme.chrome.link_fg,
                text_size,
            )
            .with_font_metrics(font),
        );
        ui_targets.push((link_rect, SidebarUiTarget::AddLaunchConfigItem));
        y + line_h + 12.0
    }
}

impl View for DebugSidebarView {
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
        let mut targets = Vec::new();
        let mut ui_targets = Vec::new();

        // 1. Sidebar Background
        scene.push_quad(
            Quad::new(bounds)
                .with_background(theme.sidebar_bg)
                .with_border_edges(theme.sidebar_border, Edges::new(0.0, 1.0, 0.0, 0.0)),
        );

        // 2. Header (height 28.0, matching Explorer / Search / Source Control / Extensions)
        let header_h = 28.0;

        let header_title = if let Some(ref cname) = self.active_compound_name {
            format!("Run and Debug: [Compound] {cname} ▾")
        } else {
            match self.active_launch_configuration() {
                // The ▾ shows the title is the launch configuration dropdown.
                Some(cfg) => format!(
                    "{} ▾",
                    self.localizer.localize(
                        "debug.titleConfig",
                        "Run and Debug: {0}",
                        &[cfg.name.as_str()],
                    )
                ),
                None => self.localizer.t("debug.title", "Run and Debug"),
            }
        };
        let dropdown_btn = Rect::from_xywh(
            bounds.min_x() + 6.0,
            bounds.min_y() + 2.0,
            (bounds.width() - 42.0).max(40.0),
            24.0,
        );
        ui_targets.push((dropdown_btn, SidebarUiTarget::ToggleLaunchDropdown));
        let title_y = bounds.min_y() + ((header_h - font.line_height) * 0.5).max(0.0);
        scene.push_text(
            GlyphRun::new(
                header_title,
                Point::new(bounds.min_x() + 12.0, title_y),
                Rect::from_xywh(
                    bounds.min_x() + 12.0,
                    title_y,
                    (bounds.width() - 48.0).max(40.0),
                    font.line_height.min(header_h),
                ),
                theme.sidebar_header_fg,
                theme.modern.title_size(font.font_size),
            )
            .with_font_metrics(font)
            .with_style(theme.modern.enabled, false, false),
        );

        let start_btn_rect = Rect::from_xywh(
            bounds.max_x() - 28.0,
            bounds.min_y() + ((header_h - 20.0) * 0.5).max(0.0),
            20.0,
            20.0,
        );
        targets.push((
            start_btn_rect,
            DebugViewAction::StartDebugging {
                config_index: self.active_launch_config_index,
            },
        ));
        // VS Code's green debug-start icon (debugIcon.startForeground).
        crate::hover::push_centered_codicon(
            scene,
            "$(debug-start)",
            start_btn_rect,
            16.0,
            theme.git.added,
            font,
        );

        let body_top = bounds.min_y() + header_h;
        let body_rect = Rect::from_xywh(
            bounds.min_x(),
            body_top,
            bounds.width(),
            (bounds.height() - header_h).max(0.0),
        );
        let safe_scroll = if self.scroll_top.is_finite() {
            self.scroll_top.max(0.0)
        } else {
            0.0
        };
        let start_y = body_top - safe_scroll;
        let mut cur_y = start_y;
        let section_h = 24.0;

        if body_rect.is_finite_positive() {
            scene.push_clip(body_rect);
        }
        let body_targets_start = targets.len();
        let body_ui_targets_start = ui_targets.len();

        let start_view = self.shows_start_view();
        if start_view {
            cur_y = self.render_start_view(bounds, cur_y, theme, font, scene, &mut targets, &mut ui_targets);
        }
        // Before anything is configured VS Code shows only the start view, plus the breakpoints
        // once there are some.
        let show_data_sections = !start_view || self.watch.has_content();
        let show_breakpoints = !start_view || self.breakpoints_state.has_content();

        if show_data_sections {
            // 3. Section: VARIABLES
            let var_hdr_rect = Rect::from_xywh(bounds.min_x(), cur_y, bounds.width(), section_h);
            targets.push((var_hdr_rect, DebugViewAction::ToggleVariables));
            render_debug_section_header(
                scene,
                var_hdr_rect,
                self.variables_collapsed,
                "Variables",
                theme,
                font,
            );
            cur_y += section_h;

            if !self.variables_collapsed {
                for scope in &self.session.scopes {
                    let row_y = cur_y + ((20.0 - font.line_height) * 0.5).max(0.0);
                    scene.push_text(
                        GlyphRun::new(
                            scope.name.clone(),
                            Point::new(bounds.min_x() + 16.0, row_y),
                            Rect::from_xywh(
                                bounds.min_x() + 16.0,
                                cur_y,
                                (bounds.width() - 24.0).max(20.0),
                                20.0,
                            ),
                            theme.sidebar_header_fg,
                            font.font_size * 0.85,
                        )
                        .with_font_metrics(font)
                        .with_style(true, false, false),
                    );
                    cur_y += 20.0;

                    let mut visited = HashSet::new();
                    visited.insert(scope.variables_reference);
                    self.render_variable_tree(
                        scope.variables_reference,
                        0,
                        bounds,
                        &mut cur_y,
                        theme,
                        font,
                        scene,
                        &mut ui_targets,
                        &mut visited,
                    );
                }
            }

            // 4. Section: WATCH
            let watch_hdr_rect = Rect::from_xywh(bounds.min_x(), cur_y, bounds.width(), section_h);
            ui_targets.push((watch_hdr_rect, SidebarUiTarget::ToggleWatchSection));
            render_debug_section_header(
                scene,
                watch_hdr_rect,
                self.watch.collapsed,
                "Watch",
                theme,
                font,
            );
            let add_watch_btn = Rect::from_xywh(bounds.max_x() - 24.0, cur_y + 3.0, 18.0, 18.0);
            ui_targets.push((add_watch_btn, SidebarUiTarget::AddWatchButton));
            push_debug_centered_glyph(
                scene,
                "+",
                add_watch_btn,
                theme.sidebar_header_fg,
                font,
                font.font_size * 0.9,
            );
            cur_y += section_h;

            if !self.watch.collapsed {
                if self.watch.add_input_active {
                    let in_rect = Rect::from_xywh(
                        bounds.min_x() + 12.0,
                        cur_y + 2.0,
                        (bounds.width() - 24.0).max(40.0),
                        20.0,
                    );
                    scene.push_finite_quad(
                        Quad::new(in_rect)
                            .with_background(theme.widgets.input_bg)
                            .with_border_edges(theme.focus_border, Edges::all(1.0)),
                    );
                    let style = TextInputRenderStyle {
                        placeholder: "Expression to watch...",
                        font_size: font.font_size * 0.8,
                        text_color: theme.widgets.input_fg,
                        placeholder_color: theme.chrome.placeholder_fg,
                        selection_bg: theme.editor_selection,
                        selection_fg: theme.widgets.input_fg,
                        caret_color: theme.editor_cursor,
                        focused: true,
                        caret_visible: true,
                    };
                    self.watch
                        .add_input_state
                        .render(&self.watch.add_input_text, in_rect, font, &style, scene);
                    cur_y += 24.0;
                }
                for w in &self.watch.expressions {
                    if self.watch.editing_id == Some(w.id) {
                        let edit_r = Rect::from_xywh(
                            bounds.min_x() + 14.0,
                            cur_y + 1.0,
                            (bounds.width() - 28.0).max(40.0),
                            18.0,
                        );
                        scene.push_finite_quad(
                            Quad::new(edit_r)
                                .with_background(theme.widgets.input_bg)
                                .with_border_edges(theme.focus_border, Edges::all(1.0)),
                        );
                        let style = TextInputRenderStyle {
                            placeholder: "Edit watch...",
                            font_size: font.font_size * 0.8,
                            text_color: theme.widgets.input_fg,
                            placeholder_color: theme.chrome.placeholder_fg,
                            selection_bg: theme.editor_selection,
                            selection_fg: theme.widgets.input_fg,
                            caret_color: theme.editor_cursor,
                            focused: true,
                            caret_visible: true,
                        };
                        self.watch
                            .edit_input_state
                            .render(&self.watch.edit_input_text, edit_r, font, &style, scene);
                    } else {
                        if w.variables_reference > 0 {
                            let exp_r = Rect::from_xywh(bounds.min_x() + 8.0, cur_y, 16.0, 20.0);
                            ui_targets.push((exp_r, SidebarUiTarget::ToggleWatchExpand(w.id)));
                            crate::section::push_twistie(
                                scene,
                                exp_r,
                                w.expanded,
                                theme.sidebar_header_fg,
                                font,
                            );
                        }
                        let edit_btn = Rect::from_xywh(bounds.max_x() - 40.0, cur_y + 2.0, 16.0, 16.0);
                        ui_targets.push((edit_btn, SidebarUiTarget::EditWatchItem(w.id)));
                        push_debug_centered_glyph(scene, "✎", edit_btn, theme.sidebar_header_fg, font, font.font_size * 0.78);
                        let del_btn = Rect::from_xywh(bounds.max_x() - 22.0, cur_y + 2.0, 16.0, 16.0);
                        ui_targets.push((del_btn, SidebarUiTarget::RemoveWatchItem(w.id)));
                        push_debug_centered_glyph(scene, "×", del_btn, theme.sidebar_header_fg, font, font.font_size * 0.82);

                        let line = format!("{}: {}", w.expression, w.display_value());
                        let color = if w.error.is_some() {
                            theme.editor_error_foreground
                        } else {
                            theme.editor_foreground
                        };
                        let row_y = cur_y + ((20.0 - font.line_height) * 0.5).max(0.0);
                        scene.push_text(
                            GlyphRun::new(
                                line,
                                Point::new(bounds.min_x() + 24.0, row_y),
                                Rect::from_xywh(
                                    bounds.min_x() + 24.0,
                                    cur_y,
                                    (bounds.width() - 68.0).max(20.0),
                                    20.0,
                                ),
                                color,
                                font.font_size * 0.88,
                            )
                            .with_font_metrics(font),
                        );
                    }
                    cur_y += 20.0;

                    if w.expanded && w.variables_reference > 0 {
                        if let Some(children) = self.watch.children_cache.get(&w.variables_reference) {
                            for child in children {
                                let child_y = cur_y + ((18.0 - font.line_height) * 0.5).max(0.0);
                                scene.push_text(
                                    GlyphRun::new(
                                        format!("{}: {}", child.name, child.value),
                                        Point::new(bounds.min_x() + 36.0, child_y),
                                        Rect::from_xywh(
                                            bounds.min_x() + 36.0,
                                            cur_y,
                                            (bounds.width() - 44.0).max(20.0),
                                            18.0,
                                        ),
                                        theme.editor_foreground,
                                        font.font_size * 0.85,
                                    )
                                    .with_font_metrics(font),
                                );
                                cur_y += 18.0;
                            }
                        }
                    }
                }
            }

            // 5. Section: CALL STACK (Multi-session & Multi-thread)
            let cs_hdr_rect = Rect::from_xywh(bounds.min_x(), cur_y, bounds.width(), section_h);
            targets.push((cs_hdr_rect, DebugViewAction::ToggleCallStack));
            render_debug_section_header(
                scene,
                cs_hdr_rect,
                self.callstack_collapsed,
                "Call Stack",
                theme,
                font,
            );
            cur_y += section_h;

            if !self.callstack_collapsed {
                if !self.session.sessions.is_empty() {
                    // Multi-session / compound tree
                    for sub in &self.session.sessions {
                        let srect = Rect::from_xywh(bounds.min_x(), cur_y, bounds.width(), 20.0);
                        ui_targets.push((srect, SidebarUiTarget::ToggleSubSession(sub.id.clone())));
                        let status = if sub.is_paused { "Paused" } else { "Running" };
                        let s_arrow = if sub.expanded { "▾" } else { "▸" };
                        let row_y = cur_y + ((20.0 - font.line_height) * 0.5).max(0.0);
                        scene.push_text(
                            GlyphRun::new(
                                format!("{} {} [{}]", s_arrow, sub.name, status),
                                Point::new(bounds.min_x() + 10.0, row_y),
                                srect,
                                theme.sidebar_header_fg,
                                font.font_size * 0.88,
                            )
                            .with_font_metrics(font),
                        );
                        cur_y += 20.0;
                        if sub.expanded {
                            for th in &sub.threads {
                                let paused = sub
                                    .thread_paused
                                    .get(&th.id)
                                    .copied()
                                    .unwrap_or(sub.is_paused);
                                let act_btn =
                                    Rect::from_xywh(bounds.max_x() - 24.0, cur_y + 2.0, 18.0, 16.0);
                                ui_targets.push((
                                    act_btn,
                                    if paused {
                                        SidebarUiTarget::ContinueThread {
                                            session_id: Some(sub.id.clone()),
                                            thread_id: th.id,
                                        }
                                    } else {
                                        SidebarUiTarget::PauseThread {
                                            session_id: Some(sub.id.clone()),
                                            thread_id: th.id,
                                        }
                                    },
                                ));
                                let th_y = cur_y + ((20.0 - font.line_height) * 0.5).max(0.0);
                                scene.push_text(
                                    GlyphRun::new(
                                        format!(
                                            "Thread {}: {} ({})",
                                            th.id,
                                            th.name,
                                            if paused { "Paused" } else { "Running" }
                                        ),
                                        Point::new(bounds.min_x() + 20.0, th_y),
                                        Rect::from_xywh(
                                            bounds.min_x() + 20.0,
                                            cur_y,
                                            (bounds.width() - 48.0).max(20.0),
                                            20.0,
                                        ),
                                        theme.editor_foreground,
                                        font.font_size * 0.85,
                                    )
                                    .with_font_metrics(font),
                                );
                                push_debug_centered_glyph(
                                    scene,
                                    if paused { "▶" } else { "⏸" },
                                    act_btn,
                                    theme.editor_info_foreground,
                                    font,
                                    font.font_size * 0.78,
                                );
                                cur_y += 20.0;

                                if let Some(frames) = sub.thread_frames.get(&th.id) {
                                    for frame in frames {
                                        let frame_rect =
                                            Rect::from_xywh(bounds.min_x(), cur_y, bounds.width(), 22.0);
                                        let is_active = self.session.active_frame_id == Some(frame.id);
                                        if is_active {
                                            scene.push_quad(Quad::new(frame_rect).with_background(
                                                theme.command_palette_selected_bg,
                                            ));
                                        }
                                        let restart_btn = Rect::from_xywh(
                                            bounds.max_x() - 24.0,
                                            cur_y + 3.0,
                                            18.0,
                                            16.0,
                                        );
                                        ui_targets.push((
                                            restart_btn,
                                            SidebarUiTarget::RestartFrame(frame.id),
                                        ));
                                        let src_path =
                                            frame.source.as_ref().and_then(|s| s.path.clone());
                                        targets.push((
                                            frame_rect,
                                            DebugViewAction::SelectFrame {
                                                frame_id: frame.id,
                                                path: src_path,
                                                line: frame.line,
                                            },
                                        ));
                                        let frame_text = format!(
                                            "{} {}:{}",
                                            frame.name,
                                            frame
                                                .source
                                                .as_ref()
                                                .and_then(|s| s.name.clone())
                                                .unwrap_or_default(),
                                            frame.line
                                        );
                                        let fr_y = cur_y + ((22.0 - font.line_height) * 0.5).max(0.0);
                                        scene.push_text(
                                            GlyphRun::new(
                                                frame_text,
                                                Point::new(bounds.min_x() + 30.0, fr_y),
                                                Rect::from_xywh(
                                                    bounds.min_x() + 30.0,
                                                    cur_y,
                                                    (bounds.width() - 56.0).max(20.0),
                                                    22.0,
                                                ),
                                                theme.editor_foreground,
                                                font.font_size * 0.85,
                                            )
                                            .with_font_metrics(font),
                                        );
                                        push_debug_centered_glyph(
                                            scene,
                                            "↻",
                                            restart_btn,
                                            theme.editor_warning_foreground,
                                            font,
                                            font.font_size * 0.78,
                                        );
                                        cur_y += 22.0;
                                    }
                                }
                            }
                        }
                    }
                } else {
                    // Single-session multi-thread header rows (when >1 thread) + frames
                    if self.session.threads.len() > 1 {
                        for th in &self.session.threads {
                            let paused = self
                                .session
                                .thread_paused
                                .get(&th.id)
                                .copied()
                                .unwrap_or(self.session.is_paused);
                            let act_btn =
                                Rect::from_xywh(bounds.max_x() - 24.0, cur_y + 2.0, 18.0, 16.0);
                            ui_targets.push((
                                act_btn,
                                if paused {
                                    SidebarUiTarget::ContinueThread {
                                        session_id: None,
                                        thread_id: th.id,
                                    }
                                } else {
                                    SidebarUiTarget::PauseThread {
                                        session_id: None,
                                        thread_id: th.id,
                                    }
                                },
                            ));
                            let th_y = cur_y + ((20.0 - font.line_height) * 0.5).max(0.0);
                            scene.push_text(
                                GlyphRun::new(
                                    format!(
                                        "Thread {}: {} ({})",
                                        th.id,
                                        th.name,
                                        if paused { "Paused" } else { "Running" }
                                    ),
                                    Point::new(bounds.min_x() + 12.0, th_y),
                                    Rect::from_xywh(
                                        bounds.min_x() + 12.0,
                                        cur_y,
                                        (bounds.width() - 40.0).max(20.0),
                                        20.0,
                                    ),
                                    theme.sidebar_header_fg,
                                    font.font_size * 0.85,
                                )
                                .with_font_metrics(font),
                            );
                            push_debug_centered_glyph(
                                scene,
                                if paused { "▶" } else { "⏸" },
                                act_btn,
                                theme.editor_info_foreground,
                                font,
                                font.font_size * 0.78,
                            );
                            cur_y += 20.0;
                        }
                    }

                    for frame in &self.session.call_stack {
                        let frame_rect = Rect::from_xywh(bounds.min_x(), cur_y, bounds.width(), 22.0);
                        let is_active = self.session.active_frame_id == Some(frame.id);

                        if is_active {
                            scene.push_quad(
                                Quad::new(frame_rect).with_background(theme.command_palette_selected_bg),
                            );
                        }

                        let restart_btn =
                            Rect::from_xywh(bounds.max_x() - 24.0, cur_y + 3.0, 18.0, 16.0);
                        ui_targets.push((restart_btn, SidebarUiTarget::RestartFrame(frame.id)));

                        let src_path = frame.source.as_ref().and_then(|s| s.path.clone());
                        targets.push((
                            frame_rect,
                            DebugViewAction::SelectFrame {
                                frame_id: frame.id,
                                path: src_path,
                                line: frame.line,
                            },
                        ));

                        let frame_text = format!(
                            "{} {}:{}",
                            frame.name,
                            frame
                                .source
                                .as_ref()
                                .and_then(|s| s.name.clone())
                                .unwrap_or_default(),
                            frame.line
                        );
                        let fr_y = cur_y + ((22.0 - font.line_height) * 0.5).max(0.0);
                        scene.push_text(
                            GlyphRun::new(
                                frame_text,
                                Point::new(bounds.min_x() + 16.0, fr_y),
                                Rect::from_xywh(
                                    bounds.min_x() + 16.0,
                                    cur_y,
                                    (bounds.width() - 44.0).max(20.0),
                                    22.0,
                                ),
                                theme.editor_foreground,
                                font.font_size * 0.88,
                            )
                            .with_font_metrics(font),
                        );
                        push_debug_centered_glyph(
                            scene,
                            "↻",
                            restart_btn,
                            theme.editor_warning_foreground,
                            font,
                            font.font_size * 0.78,
                        );
                        cur_y += 22.0;
                    }
                }
            }
        }

        if show_breakpoints {
            // 6. Section: BREAKPOINTS (Global toggle, Remove all, Exception, Function, Data, Source/Logpoint/Column)
            let bp_hdr_rect = Rect::from_xywh(bounds.min_x(), cur_y, bounds.width(), section_h);
            targets.push((bp_hdr_rect, DebugViewAction::ToggleBreakpoints));
            let bp_title = if self.breakpoints_state.global_enabled {
                "Breakpoints"
            } else {
                "Breakpoints (muted)"
            };
            render_debug_section_header(
                scene,
                bp_hdr_rect,
                self.breakpoints_collapsed,
                bp_title,
                theme,
                font,
            );
            let add_fn_btn = Rect::from_xywh(bounds.max_x() - 62.0, cur_y + 3.0, 18.0, 18.0);
            ui_targets.push((add_fn_btn, SidebarUiTarget::AddFunctionBreakpointButton));
            push_debug_centered_glyph(scene, "+", add_fn_btn, theme.sidebar_header_fg, font, font.font_size * 0.88);
            let mute_btn = Rect::from_xywh(bounds.max_x() - 42.0, cur_y + 3.0, 18.0, 18.0);
            ui_targets.push((mute_btn, SidebarUiTarget::ToggleGlobalBreakpoints));
            push_debug_centered_glyph(
                scene,
                if self.breakpoints_state.global_enabled { "◉" } else { "○" },
                mute_btn,
                theme.sidebar_header_fg,
                font,
                font.font_size * 0.85,
            );
            let clear_bp_btn = Rect::from_xywh(bounds.max_x() - 22.0, cur_y + 3.0, 18.0, 18.0);
            ui_targets.push((clear_bp_btn, SidebarUiTarget::RemoveAllBreakpoints));
            push_debug_centered_glyph(scene, "$(close-all)", clear_bp_btn, theme.sidebar_header_fg, font, font.font_size * 0.88);
            cur_y += section_h;

            if !self.breakpoints_collapsed {
                // Optional inline function breakpoint input
                if self.breakpoints_state.adding_function_bp {
                    let fn_rect = Rect::from_xywh(
                        bounds.min_x() + 12.0,
                        cur_y + 2.0,
                        (bounds.width() - 24.0).max(40.0),
                        20.0,
                    );
                    scene.push_finite_quad(
                        Quad::new(fn_rect)
                            .with_background(theme.widgets.input_bg)
                            .with_border_edges(theme.focus_border, Edges::all(1.0)),
                    );
                    let style = TextInputRenderStyle {
                        placeholder: "Function name...",
                        font_size: font.font_size * 0.8,
                        text_color: theme.widgets.input_fg,
                        placeholder_color: theme.chrome.placeholder_fg,
                        selection_bg: theme.editor_selection,
                        selection_fg: theme.widgets.input_fg,
                        caret_color: theme.editor_cursor,
                        focused: true,
                        caret_visible: true,
                    };
                    self.breakpoints_state.function_bp_input_state.render(
                        &self.breakpoints_state.function_bp_input,
                        fn_rect,
                        font,
                        &style,
                        scene,
                    );
                    cur_y += 24.0;
                }

                // Optional inline condition editor
                if let Some(ref editor) = self.breakpoints_state.condition_editor {
                    let ed_rect = Rect::from_xywh(
                        bounds.min_x() + 12.0,
                        cur_y + 2.0,
                        (bounds.width() - 24.0).max(40.0),
                        20.0,
                    );
                    scene.push_finite_quad(
                        Quad::new(ed_rect)
                            .with_background(theme.widgets.input_bg)
                            .with_border_edges(theme.focus_border, Edges::all(1.0)),
                    );
                    let placeholder = match editor.field {
                        BreakpointEditField::Condition => "Condition expression...",
                        BreakpointEditField::HitCondition => "Hit count (e.g. >= 5)...",
                        BreakpointEditField::LogMessage => "Log message (use {expr})...",
                    };
                    let style = TextInputRenderStyle {
                        placeholder,
                        font_size: font.font_size * 0.8,
                        text_color: theme.widgets.input_fg,
                        placeholder_color: theme.chrome.placeholder_fg,
                        selection_bg: theme.editor_selection,
                        selection_fg: theme.widgets.input_fg,
                        caret_color: theme.editor_cursor,
                        focused: true,
                        caret_visible: true,
                    };
                    editor
                        .input_state
                        .render(&editor.text, ed_rect, font, &style, scene);
                    cur_y += 24.0;
                }

                // Exception breakpoint filters
                for ef in &self.breakpoints_state.exception_filters {
                    let check_r = Rect::from_xywh(bounds.min_x() + 10.0, cur_y, 24.0, 20.0);
                    ui_targets.push((check_r, SidebarUiTarget::ToggleExceptionFilter(ef.filter.clone())));
                    let checked = ef.enabled && self.breakpoints_state.global_enabled;
                    let label_x = push_breakpoint_checkbox(scene, bounds, cur_y, checked, theme, font);
                    let label = match &ef.condition {
                        Some(c) => format!("{} [if {}]", ef.label, c),
                        None => ef.label.clone(),
                    };
                    let row_y = cur_y + ((20.0 - font.line_height) * 0.5).max(0.0);
                    scene.push_text(
                        GlyphRun::new(
                            label,
                            Point::new(label_x, row_y),
                            Rect::from_xywh(
                                label_x,
                                cur_y,
                                (bounds.width() - 24.0).max(20.0),
                                20.0,
                            ),
                            theme.editor_foreground,
                            font.font_size * 0.85,
                        )
                        .with_font_metrics(font),
                    );
                    cur_y += 20.0;
                }

                // Function breakpoints
                for fbp in &self.breakpoints_state.function_breakpoints {
                    let check_r = Rect::from_xywh(bounds.min_x() + 10.0, cur_y, 24.0, 20.0);
                    ui_targets.push((check_r, SidebarUiTarget::ToggleFunctionBpEnabled(fbp.id)));
                    let del_r = Rect::from_xywh(bounds.max_x() - 22.0, cur_y + 2.0, 16.0, 16.0);
                    ui_targets.push((del_r, SidebarUiTarget::RemoveFunctionBp(fbp.id)));
                    let checked = fbp.enabled && self.breakpoints_state.global_enabled;
                    let label_x = push_breakpoint_checkbox(scene, bounds, cur_y, checked, theme, font);
                    let row_y = cur_y + ((20.0 - font.line_height) * 0.5).max(0.0);
                    scene.push_text(
                        GlyphRun::new(
                            format!("fn {}", fbp.name),
                            Point::new(label_x, row_y),
                            Rect::from_xywh(
                                label_x,
                                cur_y,
                                (bounds.width() - 40.0).max(20.0),
                                20.0,
                            ),
                            theme.editor_foreground,
                            font.font_size * 0.85,
                        )
                        .with_font_metrics(font),
                    );
                    push_debug_centered_glyph(scene, "×", del_r, theme.sidebar_header_fg, font, font.font_size * 0.82);
                    cur_y += 20.0;
                }

                // Data breakpoints
                for dbp in &self.breakpoints_state.data_breakpoints {
                    let check_r = Rect::from_xywh(bounds.min_x() + 10.0, cur_y, 24.0, 20.0);
                    ui_targets.push((check_r, SidebarUiTarget::ToggleDataBpEnabled(dbp.id)));
                    let del_r = Rect::from_xywh(bounds.max_x() - 22.0, cur_y + 2.0, 16.0, 16.0);
                    ui_targets.push((del_r, SidebarUiTarget::RemoveDataBp(dbp.id)));
                    let checked = dbp.enabled && self.breakpoints_state.global_enabled;
                    let label_x = push_breakpoint_checkbox(scene, bounds, cur_y, checked, theme, font);
                    let row_y = cur_y + ((20.0 - font.line_height) * 0.5).max(0.0);
                    scene.push_text(
                        GlyphRun::new(
                            format!("data {} ({})", dbp.label, dbp.access_label()),
                            Point::new(label_x, row_y),
                            Rect::from_xywh(
                                label_x,
                                cur_y,
                                (bounds.width() - 40.0).max(20.0),
                                20.0,
                            ),
                            theme.editor_foreground,
                            font.font_size * 0.85,
                        )
                        .with_font_metrics(font),
                    );
                    push_debug_centered_glyph(scene, "×", del_r, theme.sidebar_header_fg, font, font.font_size * 0.82);
                    cur_y += 20.0;
                }

                // Source / inline column / conditional / hit-count / logpoint breakpoints
                if !self.breakpoints_state.source_breakpoints.is_empty() {
                    for bp in &self.breakpoints_state.source_breakpoints {
                        let bp_rect = Rect::from_xywh(bounds.min_x(), cur_y, bounds.width(), 20.0);
                        let check_r = Rect::from_xywh(bounds.min_x() + 10.0, cur_y, 20.0, 20.0);
                        ui_targets.push((check_r, SidebarUiTarget::ToggleSourceBpEnabled(bp.id)));
                        let edit_r = Rect::from_xywh(bounds.max_x() - 40.0, cur_y + 2.0, 16.0, 16.0);
                        ui_targets.push((edit_r, SidebarUiTarget::EditSourceBpCondition(bp.id)));
                        let del_r = Rect::from_xywh(bounds.max_x() - 22.0, cur_y + 2.0, 16.0, 16.0);
                        ui_targets.push((del_r, SidebarUiTarget::RemoveSourceBp(bp.id)));
                        targets.push((
                            bp_rect,
                            DebugViewAction::JumpToBreakpoint {
                                path: bp.path.clone(),
                                line: bp.line,
                            },
                        ));

                        let active = bp.enabled && self.breakpoints_state.global_enabled;
                        let dot_x = push_breakpoint_checkbox(scene, bounds, cur_y, active, theme, font);
                        let dot_color = if !active {
                            Rgba::new(0.45, 0.45, 0.45, 1.0)
                        } else if bp.is_logpoint() {
                            Rgba::new(0.95, 0.65, 0.15, 1.0)
                        } else {
                            Rgba::new(0.9, 0.15, 0.15, 1.0)
                        };
                        scene.push_quad(
                            Quad::new(Rect::from_xywh(dot_x, cur_y + 6.0, 8.0, 8.0))
                                .with_background(dot_color)
                                .with_corner_radius(if bp.is_logpoint() { 1.0 } else { 4.0 }),
                        );
                        let label_x = dot_x + 14.0;

                        let fname = PathBuf::from(&bp.path)
                            .file_name()
                            .and_then(|n| n.to_str())
                            .map(ToString::to_string)
                            .unwrap_or_else(|| bp.path.clone());
                        let label = format!("{}:{}{}", fname, bp.line, bp.badge_suffix());
                        let row_y = cur_y + ((20.0 - font.line_height) * 0.5).max(0.0);
                        scene.push_text(
                            GlyphRun::new(
                                label,
                                Point::new(label_x, row_y),
                                Rect::from_xywh(
                                    label_x,
                                    cur_y,
                                    (bounds.max_x() - 44.0 - label_x).max(20.0),
                                    20.0,
                                ),
                                if active {
                                    theme.editor_foreground
                                } else {
                                    theme.editor_line_number
                                },
                                font.font_size * 0.88,
                            )
                            .with_font_metrics(font),
                        );
                        push_debug_centered_glyph(scene, "✎", edit_r, theme.sidebar_header_fg, font, font.font_size * 0.78);
                        push_debug_centered_glyph(scene, "×", del_r, theme.sidebar_header_fg, font, font.font_size * 0.82);
                        cur_y += 20.0;
                    }
                } else {
                    // Fallback to legacy `session.breakpoints` map if populated directly
                    for (path, bps) in &self.session.breakpoints {
                        for bp in bps {
                            let bp_rect = Rect::from_xywh(bounds.min_x(), cur_y, bounds.width(), 20.0);
                            targets.push((
                                bp_rect,
                                DebugViewAction::JumpToBreakpoint {
                                    path: path.clone(),
                                    line: bp.line,
                                },
                            ));
                            scene.push_quad(
                                Quad::new(Rect::from_xywh(bounds.min_x() + 16.0, cur_y + 6.0, 8.0, 8.0))
                                    .with_background(Rgba::new(0.9, 0.15, 0.15, 1.0))
                                    .with_corner_radius(4.0),
                            );
                            let label = format!(
                                "{}:{}",
                                PathBuf::from(path)
                                    .file_name()
                                    .map_or(path.as_str(), |n| n.to_str().unwrap_or("")),
                                bp.line
                            );
                            let row_y = cur_y + ((20.0 - font.line_height) * 0.5).max(0.0);
                            scene.push_text(
                                GlyphRun::new(
                                    label,
                                    Point::new(bounds.min_x() + 30.0, row_y),
                                    Rect::from_xywh(
                                        bounds.min_x() + 30.0,
                                        cur_y,
                                        (bounds.width() - 40.0).max(20.0),
                                        20.0,
                                    ),
                                    theme.editor_foreground,
                                    font.font_size * 0.88,
                                )
                                .with_font_metrics(font),
                            );
                            cur_y += 20.0;
                        }
                    }
                }
            }
        }

        let content_h = (cur_y - start_y).max(0.0);
        *self.last_content_height.write() = content_h;

        // Clip all scrollable body hit targets strictly against `body_rect` so scrolled-away
        // rows can never overlap header controls (launch dropdown / start button).
        let clip_rect = |r: Rect| -> Option<Rect> {
            if !body_rect.is_finite_positive() || !r.is_finite_positive() {
                return None;
            }
            let x0 = r.min_x().max(body_rect.min_x());
            let y0 = r.min_y().max(body_rect.min_y());
            let x1 = r.max_x().min(body_rect.max_x());
            let y1 = r.max_y().min(body_rect.max_y());
            if x1 > x0 && y1 > y0 {
                Some(Rect::from_xywh(x0, y0, x1 - x0, y1 - y0))
            } else {
                None
            }
        };
        let mut kept_body_targets = Vec::with_capacity(targets.len() - body_targets_start);
        for (r, act) in targets.drain(body_targets_start..) {
            if let Some(cr) = clip_rect(r) {
                kept_body_targets.push((cr, act));
            }
        }
        targets.extend(kept_body_targets);
        let mut kept_body_ui_targets = Vec::with_capacity(ui_targets.len() - body_ui_targets_start);
        for (r, t) in ui_targets.drain(body_ui_targets_start..) {
            if let Some(cr) = clip_rect(r) {
                kept_body_ui_targets.push((cr, t));
            }
        }
        ui_targets.extend(kept_body_ui_targets);

        if body_rect.is_finite_positive() {
            scene.pop_clip();
            theme.push_scrollbar(scene, body_rect, content_h, safe_scroll);
        }

        // 7. Launch Configuration Dropdown Popup overlay (configs + compounds + "Add Configuration...")
        if self.launch_dropdown_open {
            let item_h = 22.0;
            let total_items = self.launch_configurations.len() + self.launch_compounds.len() + 1;
            let popup_h = (total_items as f32 * item_h + 6.0).min((bounds.height() - header_h).max(40.0));
            let popup_rect = Rect::from_xywh(
                bounds.min_x() + 6.0,
                bounds.min_y() + header_h,
                (bounds.width() - 12.0).max(120.0),
                popup_h,
            );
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
                    .with_corner_radius(3.0),
            );
            let mut iy = popup_rect.min_y() + 3.0;
            for (idx, cfg) in self.launch_configurations.iter().enumerate() {
                if iy + item_h > popup_rect.max_y() {
                    break;
                }
                let irect = Rect::from_xywh(popup_rect.min_x() + 2.0, iy, popup_rect.width() - 4.0, item_h);
                if self.active_compound_name.is_none() && self.active_launch_config_index == Some(idx)
                {
                    scene.push_finite_quad(
                        Quad::new(irect).with_background(theme.command_palette_selected_bg),
                    );
                }
                ui_targets.push((irect, SidebarUiTarget::SelectLaunchConfigItem(idx)));
                let item_y = iy + ((item_h - font.line_height) * 0.5).max(0.0);
                scene.push_finite_text(
                    GlyphRun::new(
                        format!("{} ({})", cfg.name, cfg.adapter_type),
                        Point::new(irect.min_x() + 8.0, item_y),
                        irect,
                        theme.editor_foreground,
                        font.font_size * 0.88,
                    )
                    .with_font_metrics(font),
                );
                iy += item_h;
            }
            for comp in &self.launch_compounds {
                if iy + item_h > popup_rect.max_y() {
                    break;
                }
                let irect = Rect::from_xywh(popup_rect.min_x() + 2.0, iy, popup_rect.width() - 4.0, item_h);
                if self.active_compound_name.as_deref() == Some(comp.name.as_str()) {
                    scene.push_finite_quad(
                        Quad::new(irect).with_background(theme.command_palette_selected_bg),
                    );
                }
                ui_targets.push((irect, SidebarUiTarget::SelectCompoundItem(comp.name.clone())));
                let item_y = iy + ((item_h - font.line_height) * 0.5).max(0.0);
                scene.push_finite_text(
                    GlyphRun::new(
                        format!("[Compound] {}", comp.name),
                        Point::new(irect.min_x() + 8.0, item_y),
                        irect,
                        theme.editor_info_foreground,
                        font.font_size * 0.88,
                    )
                    .with_font_metrics(font),
                );
                iy += item_h;
            }
            if iy + item_h <= popup_rect.max_y() {
                let add_r = Rect::from_xywh(popup_rect.min_x() + 2.0, iy, popup_rect.width() - 4.0, item_h);
                ui_targets.push((add_r, SidebarUiTarget::AddLaunchConfigItem));
                let item_y = iy + ((item_h - font.line_height) * 0.5).max(0.0);
                scene.push_finite_text(
                    GlyphRun::new(
                        "Add Configuration...".to_string(),
                        Point::new(add_r.min_x() + 8.0, item_y),
                        add_r,
                        theme.sidebar_header_fg,
                        font.font_size * 0.88,
                    )
                    .with_font_metrics(font),
                );
            }
        }

        *self.click_targets.write() = targets;
        *self.ui_targets.write() = ui_targets;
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
                let content_h = *self.last_content_height.read();
                let view_h = (bounds.height() - 28.0).max(0.0);
                let max_scroll = (content_h - view_h).max(0.0);
                let safe = if self.scroll_top.is_finite() {
                    self.scroll_top.clamp(0.0, max_scroll)
                } else {
                    0.0
                };
                let next = safe - scroll.delta_y;
                if next.is_finite() {
                    self.scroll_top = next.clamp(0.0, max_scroll);
                }
                EventResult::Consumed
            }
            InputEvent::KeyDown(key) => {
                // Route keyboard input to active inline TextInputState editors first
                if self.editing_variable.is_some() {
                    if key.key == KeyCode::Enter {
                        self.commit_edit_variable();
                        return EventResult::Consumed;
                    }
                    if key.key == KeyCode::Escape {
                        self.cancel_edit_variable();
                        return EventResult::Consumed;
                    }
                    let outcome = self.variable_edit_input.handle_key_down(
                        &mut self.variable_edit_text,
                        key,
                        self.clipboard.as_deref(),
                    );
                    return if outcome.consumed {
                        EventResult::Consumed
                    } else {
                        EventResult::Ignored
                    };
                }
                if self.watch.add_input_active {
                    if key.key == KeyCode::Enter {
                        if let Some(id) = self.watch.commit_add() {
                            if let Some(expr) = self
                                .watch
                                .expressions
                                .iter()
                                .find(|w| w.id == id)
                                .map(|w| w.expression.clone())
                            {
                                self.pending_extended_actions.push(
                                    DebugExtendedAction::EvaluateWatch {
                                        id,
                                        expression: expr,
                                    },
                                );
                            }
                        }
                        return EventResult::Consumed;
                    }
                    if key.key == KeyCode::Escape {
                        self.watch.cancel_add();
                        return EventResult::Consumed;
                    }
                    let outcome = self.watch.add_input_state.handle_key_down(
                        &mut self.watch.add_input_text,
                        key,
                        self.clipboard.as_deref(),
                    );
                    return if outcome.consumed {
                        EventResult::Consumed
                    } else {
                        EventResult::Ignored
                    };
                }
                if self.watch.editing_id.is_some() {
                    if key.key == KeyCode::Enter {
                        if let Some(id) = self.watch.commit_edit() {
                            if let Some(expr) = self
                                .watch
                                .expressions
                                .iter()
                                .find(|w| w.id == id)
                                .map(|w| w.expression.clone())
                            {
                                self.pending_extended_actions.push(
                                    DebugExtendedAction::EvaluateWatch {
                                        id,
                                        expression: expr,
                                    },
                                );
                            }
                        }
                        return EventResult::Consumed;
                    }
                    if key.key == KeyCode::Escape {
                        self.watch.cancel_edit();
                        return EventResult::Consumed;
                    }
                    let outcome = self.watch.edit_input_state.handle_key_down(
                        &mut self.watch.edit_input_text,
                        key,
                        self.clipboard.as_deref(),
                    );
                    return if outcome.consumed {
                        EventResult::Consumed
                    } else {
                        EventResult::Ignored
                    };
                }
                if self.breakpoints_state.adding_function_bp {
                    if key.key == KeyCode::Enter {
                        self.breakpoints_state.adding_function_bp = false;
                        let name = std::mem::take(&mut self.breakpoints_state.function_bp_input);
                        self.breakpoints_state.function_bp_input_state.reset_to_end("");
                        if self.breakpoints_state.add_function_breakpoint(name).is_some() {
                            self.pending_extended_actions
                                .push(DebugExtendedAction::SyncFunctionBreakpoints);
                        }
                        return EventResult::Consumed;
                    }
                    if key.key == KeyCode::Escape {
                        self.breakpoints_state.adding_function_bp = false;
                        self.breakpoints_state.function_bp_input.clear();
                        return EventResult::Consumed;
                    }
                    let outcome = self
                        .breakpoints_state
                        .function_bp_input_state
                        .handle_key_down(
                            &mut self.breakpoints_state.function_bp_input,
                            key,
                            self.clipboard.as_deref(),
                        );
                    return if outcome.consumed {
                        EventResult::Consumed
                    } else {
                        EventResult::Ignored
                    };
                }
                if let Some(ref mut editor) = self.breakpoints_state.condition_editor {
                    if key.key == KeyCode::Enter {
                        if let Some(target) = self.breakpoints_state.commit_condition_edit() {
                            let act = match target {
                                BreakpointEditTarget::Source(_) => {
                                    DebugExtendedAction::SyncSourceBreakpoints { path: None }
                                }
                                BreakpointEditTarget::Function(_) => {
                                    DebugExtendedAction::SyncFunctionBreakpoints
                                }
                                BreakpointEditTarget::Exception(_) => {
                                    DebugExtendedAction::SyncExceptionBreakpoints
                                }
                                BreakpointEditTarget::Data(_) => {
                                    DebugExtendedAction::SyncDataBreakpoints
                                }
                            };
                            self.pending_extended_actions.push(act);
                        }
                        return EventResult::Consumed;
                    }
                    if key.key == KeyCode::Escape {
                        self.breakpoints_state.cancel_condition_edit();
                        return EventResult::Consumed;
                    }
                    let outcome = editor.input_state.handle_key_down(
                        &mut editor.text,
                        key,
                        self.clipboard.as_deref(),
                    );
                    return if outcome.consumed {
                        EventResult::Consumed
                    } else {
                        EventResult::Ignored
                    };
                }
                if self.launch_dropdown_open && key.key == KeyCode::Escape {
                    self.launch_dropdown_open = false;
                    return EventResult::Consumed;
                }
                EventResult::Ignored
            }
            InputEvent::MouseDown(mouse) if mouse.button == MouseButton::Left => {
                if !bounds.contains(mouse.position) {
                    self.launch_dropdown_open = false;
                    return EventResult::Ignored;
                }

                // 1. Check extended UI targets first (reverse order so popup overlays & row buttons win)
                let ui_hit = self
                    .ui_targets
                    .read()
                    .iter()
                    .rev()
                    .find(|(r, _)| r.contains(mouse.position))
                    .map(|(_, t)| t.clone());

                // Preserve priority for StartDebugging button in header even though ToggleLaunchDropdown sits beside it
                let primary_hit = self
                    .click_targets
                    .read()
                    .iter()
                    .find(|(r, a)| {
                        r.contains(mouse.position)
                            && matches!(a, DebugViewAction::StartDebugging { .. })
                    })
                    .map(|(_, a)| a.clone());
                if let Some(start_act) = primary_hit {
                    self.launch_dropdown_open = false;
                    if let Some(ref cname) = self.active_compound_name {
                        self.pending_extended_actions.push(DebugExtendedAction::StartCompound {
                            name: cname.clone(),
                        });
                    }
                    self.last_action = Some(start_act);
                    return EventResult::Consumed;
                }

                if let Some(target) = ui_hit {
                    match target {
                        SidebarUiTarget::ToggleLaunchDropdown => {
                            self.launch_dropdown_open = !self.launch_dropdown_open;
                            return EventResult::Consumed;
                        }
                        SidebarUiTarget::SelectLaunchConfigItem(idx) => {
                            self.launch_dropdown_open = false;
                            self.select_launch_configuration(idx);
                            self.last_action = Some(DebugViewAction::SelectLaunchConfig(idx));
                            return EventResult::Consumed;
                        }
                        SidebarUiTarget::SelectCompoundItem(name) => {
                            self.launch_dropdown_open = false;
                            self.select_compound(&name);
                            self.pending_extended_actions
                                .push(DebugExtendedAction::StartCompound { name });
                            return EventResult::Consumed;
                        }
                        SidebarUiTarget::AddLaunchConfigItem => {
                            self.launch_dropdown_open = false;
                            self.pending_extended_actions
                                .push(DebugExtendedAction::AddLaunchConfiguration);
                            return EventResult::Consumed;
                        }
                        SidebarUiTarget::ToggleWatchSection => {
                            self.watch.collapsed = !self.watch.collapsed;
                            return EventResult::Consumed;
                        }
                        SidebarUiTarget::AddWatchButton => {
                            self.watch.start_add();
                            return EventResult::Consumed;
                        }
                        SidebarUiTarget::RemoveWatchItem(id) => {
                            self.watch.remove_expression(id);
                            return EventResult::Consumed;
                        }
                        SidebarUiTarget::ToggleWatchExpand(id) => {
                            if let Some(vref) = self.watch.toggle_watch_expand(id) {
                                self.pending_extended_actions.push(
                                    DebugExtendedAction::ExpandVariables {
                                        variables_reference: vref,
                                    },
                                );
                            }
                            return EventResult::Consumed;
                        }
                        SidebarUiTarget::EditWatchItem(id) => {
                            self.watch.start_edit(id);
                            return EventResult::Consumed;
                        }
                        SidebarUiTarget::ToggleVarExpand(vref) => {
                            self.toggle_variable_expanded(vref);
                            return EventResult::Consumed;
                        }
                        SidebarUiTarget::StartEditVariable {
                            parent_ref,
                            name,
                            current_value,
                        } => {
                            self.start_edit_variable(parent_ref, name, &current_value);
                            return EventResult::Consumed;
                        }
                        SidebarUiTarget::CopyVariableValue(val) => {
                            if let Some(cb) = &self.clipboard {
                                let _ = cb.write_text(&val);
                            }
                            self.pending_extended_actions
                                .push(DebugExtendedAction::CopyVariableValue(val));
                            return EventResult::Consumed;
                        }
                        SidebarUiTarget::ToggleSubSession(sid) => {
                            if let Some(sub) =
                                self.session.sessions.iter_mut().find(|s| s.id == sid)
                            {
                                sub.expanded = !sub.expanded;
                            }
                            self.session.active_session_id = Some(sid.clone());
                            self.pending_extended_actions
                                .push(DebugExtendedAction::SelectSubSession(sid));
                            return EventResult::Consumed;
                        }
                        SidebarUiTarget::PauseThread {
                            session_id,
                            thread_id,
                        } => {
                            self.pending_extended_actions.push(
                                DebugExtendedAction::PauseThread {
                                    session_id,
                                    thread_id,
                                },
                            );
                            return EventResult::Consumed;
                        }
                        SidebarUiTarget::ContinueThread {
                            session_id,
                            thread_id,
                        } => {
                            self.pending_extended_actions.push(
                                DebugExtendedAction::ContinueThread {
                                    session_id,
                                    thread_id,
                                },
                            );
                            return EventResult::Consumed;
                        }
                        SidebarUiTarget::RestartFrame(frame_id) => {
                            self.pending_extended_actions
                                .push(DebugExtendedAction::RestartFrame { frame_id });
                            return EventResult::Consumed;
                        }
                        SidebarUiTarget::ToggleGlobalBreakpoints => {
                            self.breakpoints_state.toggle_global_enabled();
                            self.pending_extended_actions
                                .push(DebugExtendedAction::SyncSourceBreakpoints { path: None });
                            self.pending_extended_actions
                                .push(DebugExtendedAction::SyncFunctionBreakpoints);
                            self.pending_extended_actions
                                .push(DebugExtendedAction::SyncExceptionBreakpoints);
                            self.pending_extended_actions
                                .push(DebugExtendedAction::SyncDataBreakpoints);
                            return EventResult::Consumed;
                        }
                        SidebarUiTarget::RemoveAllBreakpoints => {
                            self.breakpoints_state.remove_all();
                            self.session.breakpoints.clear();
                            self.pending_extended_actions
                                .push(DebugExtendedAction::SyncSourceBreakpoints { path: None });
                            self.pending_extended_actions
                                .push(DebugExtendedAction::SyncFunctionBreakpoints);
                            self.pending_extended_actions
                                .push(DebugExtendedAction::SyncExceptionBreakpoints);
                            self.pending_extended_actions
                                .push(DebugExtendedAction::SyncDataBreakpoints);
                            return EventResult::Consumed;
                        }
                        SidebarUiTarget::AddFunctionBreakpointButton => {
                            self.breakpoints_collapsed = false;
                            self.breakpoints_state.adding_function_bp = true;
                            self.breakpoints_state.function_bp_input.clear();
                            self.breakpoints_state
                                .function_bp_input_state
                                .reset_to_end("");
                            return EventResult::Consumed;
                        }
                        SidebarUiTarget::ToggleSourceBpEnabled(id) => {
                            self.breakpoints_state.toggle_source_enabled(id);
                            let path = self
                                .breakpoints_state
                                .source_breakpoints
                                .iter()
                                .find(|b| b.id == id)
                                .map(|b| b.path.clone());
                            self.pending_extended_actions
                                .push(DebugExtendedAction::SyncSourceBreakpoints { path });
                            return EventResult::Consumed;
                        }
                        SidebarUiTarget::EditSourceBpCondition(id) => {
                            self.breakpoints_state.start_condition_edit(
                                BreakpointEditTarget::Source(id),
                                BreakpointEditField::Condition,
                            );
                            return EventResult::Consumed;
                        }
                        SidebarUiTarget::RemoveSourceBp(id) => {
                            let removed = self
                                .breakpoints_state
                                .remove_source_breakpoint_entry(id);
                            let path = if let Some(bp) = removed {
                                if let Some(list) = self.session.breakpoints.get_mut(&bp.path) {
                                    list.retain(|s| !(s.line == bp.line && s.column == bp.column));
                                    if list.is_empty() {
                                        self.session.breakpoints.remove(&bp.path);
                                    }
                                }
                                Some(bp.path)
                            } else {
                                None
                            };
                            self.pending_extended_actions
                                .push(DebugExtendedAction::SyncSourceBreakpoints { path });
                            return EventResult::Consumed;
                        }
                        SidebarUiTarget::ToggleFunctionBpEnabled(id) => {
                            self.breakpoints_state.toggle_function_enabled(id);
                            self.pending_extended_actions
                                .push(DebugExtendedAction::SyncFunctionBreakpoints);
                            return EventResult::Consumed;
                        }
                        SidebarUiTarget::RemoveFunctionBp(id) => {
                            self.breakpoints_state.remove_function_breakpoint(id);
                            self.pending_extended_actions
                                .push(DebugExtendedAction::SyncFunctionBreakpoints);
                            return EventResult::Consumed;
                        }
                        SidebarUiTarget::ToggleExceptionFilter(fid) => {
                            self.breakpoints_state.toggle_exception_filter(&fid);
                            self.pending_extended_actions
                                .push(DebugExtendedAction::SyncExceptionBreakpoints);
                            return EventResult::Consumed;
                        }
                        SidebarUiTarget::ToggleDataBpEnabled(id) => {
                            self.breakpoints_state.toggle_data_enabled(id);
                            self.pending_extended_actions
                                .push(DebugExtendedAction::SyncDataBreakpoints);
                            return EventResult::Consumed;
                        }
                        SidebarUiTarget::RemoveDataBp(id) => {
                            self.breakpoints_state.remove_data_breakpoint(id);
                            self.pending_extended_actions
                                .push(DebugExtendedAction::SyncDataBreakpoints);
                            return EventResult::Consumed;
                        }
                    }
                }

                // 2. Existing primary click targets
                let targets = self.click_targets.read().clone();
                for (rect, action) in targets {
                    if rect.contains(mouse.position) {
                        match &action {
                            DebugViewAction::ToggleVariables => {
                                self.variables_collapsed = !self.variables_collapsed;
                            }
                            DebugViewAction::ToggleCallStack => {
                                self.callstack_collapsed = !self.callstack_collapsed;
                            }
                            DebugViewAction::ToggleBreakpoints => {
                                self.breakpoints_collapsed = !self.breakpoints_collapsed;
                            }
                            DebugViewAction::SelectFrame { frame_id, .. } => {
                                self.session.active_frame_id = Some(*frame_id);
                            }
                            DebugViewAction::SelectLaunchConfig(idx) => {
                                self.select_launch_configuration(*idx);
                            }
                            _ => {}
                        }
                        self.last_action = Some(action);
                        return EventResult::Consumed;
                    }
                }
                EventResult::Ignored
            }
            _ => EventResult::Ignored,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustcode_platform::keybindings::Modifiers;
    use rustcode_platform::os_ux::InMemoryClipboardBackend;
    use rustcode_platform::render::{KeyEvent, MouseEvent, ScrollEvent};
    use rustcode_protocols::dap::{
        DapCompletionItem, DataBreakpointAccessType, DisassembledInstruction,
        EvaluateResponseBody, ReadMemoryResponseBody,
    };

    #[test]
    fn run_view_shows_start_content_until_something_is_configured() {
        let mut sidebar = DebugSidebarView::empty();
        let bounds = Rect::from_xywh(0.0, 0.0, 300.0, 600.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();
        let mut scene = Scene::new();
        sidebar.render(bounds, &theme, &font, &mut scene);
        assert!(scene.contains_text("Run and Debug"));
        assert!(scene.contains_text("create a launch.json file."));

        let start_rect = sidebar
            .click_targets
            .read()
            .iter()
            .find(|(r, a)| {
                r.min_y() > 28.0 && *a == DebugViewAction::StartDebugging { config_index: None }
            })
            .map(|(r, _)| *r)
            .expect("Run and Debug button");
        sidebar.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(Point::new(start_rect.min_x() + 4.0, start_rect.min_y() + 4.0), MouseButton::Left)),
            bounds,
        );
        assert_eq!(
            sidebar.last_action,
            Some(DebugViewAction::StartDebugging { config_index: None })
        );

        let link_rect = sidebar
            .ui_targets
            .read()
            .iter()
            .find(|(_, t)| matches!(t, SidebarUiTarget::AddLaunchConfigItem))
            .map(|(r, _)| *r)
            .expect("create a launch.json file link");
        sidebar.handle_event(
            &InputEvent::MouseDown(MouseEvent::new(Point::new(link_rect.min_x() + 4.0, link_rect.min_y() + 4.0), MouseButton::Left)),
            bounds,
        );
        assert_eq!(
            sidebar.pending_extended_actions.last(),
            Some(&DebugExtendedAction::AddLaunchConfiguration)
        );

        sidebar.launch_configurations.push(LaunchConfiguration {
            name: "Launch".to_string(),
            adapter_type: "lldb".to_string(),
            request: "launch".to_string(),
            program: None,
            args: Vec::new(),
            cwd: None,
            env: HashMap::new(),
            stop_on_entry: None,
            pre_launch_task: None,
            extra: serde_json::Map::new(),
        });
        sidebar.active_launch_config_index = Some(0);
        let mut scene = Scene::new();
        sidebar.render(bounds, &theme, &font, &mut scene);
        assert!(!scene.contains_text("create a launch.json file."));
        // The title doubles as the launch configuration dropdown.
        assert!(scene.contains_text("Run and Debug: Launch ▾"));
    }

    #[test]
    fn test_debug_toolbar_clicks_and_keybindings() {
        let mut toolbar = DebugToolbarView::new();
        assert!(!toolbar.is_visible);
        assert!(!toolbar.is_running());

        let bounds = Rect::from_xywh(200.0, 10.0, 230.0, 32.0);
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();

        let mut idle_scene = Scene::new();
        toolbar.render(bounds, &theme, &font, &mut idle_scene);
        assert!(idle_scene.quads().is_empty());
        let idle_click = InputEvent::MouseDown(MouseEvent::new(
            Point::new(bounds.min_x() + 10.0, bounds.min_y() + 10.0),
            MouseButton::Left,
        ));
        assert_eq!(toolbar.handle_event(&idle_click, bounds), EventResult::Ignored);

        toolbar.on_session_started(true);
        assert!(toolbar.is_visible);
        assert!(toolbar.is_running());

        let mut scene = Scene::new();
        toolbar.render(bounds, &theme, &font, &mut scene);
        assert!(!scene.quads().is_empty());

        let click = InputEvent::MouseDown(MouseEvent::new(
            Point::new(bounds.min_x() + 10.0, bounds.min_y() + 10.0),
            MouseButton::Left,
        ));
        assert_eq!(toolbar.handle_event(&click, bounds), EventResult::Consumed);
        assert_eq!(toolbar.last_action, Some(DebugToolbarAction::Continue));

        let key_f10 = InputEvent::KeyDown(KeyEvent::new(KeyCode::F10, Modifiers::default()));
        assert_eq!(toolbar.handle_event(&key_f10, bounds), EventResult::Consumed);
        assert_eq!(toolbar.last_action, Some(DebugToolbarAction::StepOver));

        let key_shift_f11 = InputEvent::KeyDown(KeyEvent::new(
            KeyCode::F11,
            Modifiers {
                shift: true,
                ..Default::default()
            },
        ));
        assert_eq!(toolbar.handle_event(&key_shift_f11, bounds), EventResult::Consumed);
        assert_eq!(toolbar.last_action, Some(DebugToolbarAction::StepOut));

        let key_ctrl_shift_f5 = InputEvent::KeyDown(KeyEvent::new(
            KeyCode::F5,
            Modifiers {
                ctrl: true,
                shift: true,
                ..Default::default()
            },
        ));
        assert_eq!(
            toolbar.handle_event(&key_ctrl_shift_f5, bounds),
            EventResult::Consumed
        );
        assert_eq!(toolbar.last_action, Some(DebugToolbarAction::Restart));

        let key_shift_f5 = InputEvent::KeyDown(KeyEvent::new(
            KeyCode::F5,
            Modifiers {
                shift: true,
                ..Default::default()
            },
        ));
        assert_eq!(toolbar.handle_event(&key_shift_f5, bounds), EventResult::Consumed);
        assert_eq!(toolbar.last_action, Some(DebugToolbarAction::Stop));

        toolbar.on_session_stopped();
        assert!(!toolbar.is_visible);
    }

    #[test]
    fn test_debug_sidebar_sections_and_jump() {
        let mut sidebar = DebugSidebarView::default();
        assert!(!sidebar.session.is_active);
        assert!(sidebar.session.threads.is_empty());
        assert!(sidebar.session.call_stack.is_empty());
        assert!(sidebar.session.scopes.is_empty());
        assert!(sidebar.session.variables.is_empty());
        assert!(sidebar.session.breakpoints.is_empty());

        sidebar.on_session_started();
        sidebar.apply_threads(vec![Thread {
            id: 1,
            name: "main thread".to_string(),
        }]);
        sidebar.apply_stack_frames(vec![StackFrame {
            id: 10,
            name: "main()".to_string(),
            source: Some(Source {
                name: Some("main.rs".to_string()),
                path: Some("src/main.rs".to_string()),
                source_reference: None,
            }),
            line: 14,
            column: 5,
        }]);
        sidebar.apply_scopes(vec![Scope {
            name: "Locals".to_string(),
            variables_reference: 100,
            expensive: false,
            named_variables: Some(1),
            indexed_variables: None,
        }]);
        sidebar.apply_variables(
            100,
            vec![Variable {
                name: "x".to_string(),
                value: "42".to_string(),
                type_name: Some("i32".to_string()),
                variables_reference: 0,
                evaluate_name: Some("x".to_string()),
            }],
        );

        let bounds = Rect::from_xywh(0.0, 0.0, 300.0, 600.0);
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();

        let mut scene = Scene::new();
        sidebar.render(bounds, &theme, &font, &mut scene);
        assert!(!scene.quads().is_empty());
        assert!(scene.contains_text("x: 42 (i32)"));

        let targets = sidebar.click_targets.read().clone();
        let var_hdr = targets
            .iter()
            .find(|(_, a)| matches!(a, DebugViewAction::ToggleVariables))
            .unwrap();
        let click_var = InputEvent::MouseDown(MouseEvent::new(
            Point::new(var_hdr.0.min_x() + 5.0, var_hdr.0.min_y() + 5.0),
            MouseButton::Left,
        ));
        assert!(!sidebar.variables_collapsed);
        sidebar.handle_event(&click_var, bounds);
        assert!(sidebar.variables_collapsed);

        let targets = sidebar.click_targets.read().clone();
        let frame_target = targets
            .iter()
            .find(|(_, a)| matches!(a, DebugViewAction::SelectFrame { .. }))
            .unwrap();
        let click = InputEvent::MouseDown(MouseEvent::new(
            Point::new(frame_target.0.min_x() + 5.0, frame_target.0.min_y() + 5.0),
            MouseButton::Left,
        ));
        assert_eq!(sidebar.handle_event(&click, bounds), EventResult::Consumed);
        assert!(matches!(
            sidebar.last_action,
            Some(DebugViewAction::SelectFrame { frame_id: 10, .. })
        ));
    }

    #[test]
    fn breakpoints_view_draws_real_check_boxes() {
        let mut sidebar = DebugSidebarView::default();
        sidebar.breakpoints_state.add_source_breakpoint("src/main.rs", 12, None);
        sidebar.breakpoints_state.exception_filters[1].enabled = true;
        let bounds = Rect::from_xywh(0.0, 0.0, 300.0, 900.0);
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();
        let mut scene = Scene::new();
        sidebar.render(bounds, &theme, &font, &mut scene);

        assert!(scene.contains_text("Caught Exceptions"));
        assert!(scene.contains_text("main.rs:12"));
        assert!(!scene.contains_text("[ ]") && !scene.contains_text("[x]"));
        let check = rustcode_platform::render::codicon("check").unwrap().to_string();
        let checks = scene.glyph_runs().iter().filter(|r| r.text.contains(&check)).count();
        assert_eq!(checks, 2, "the enabled line breakpoint and Uncaught Exceptions");
    }

    #[test]
    fn test_debug_watch_breakpoints_variables_and_launch_dropdown() {
        let mut sidebar = DebugSidebarView::default();
        let clipboard = Arc::new(InMemoryClipboardBackend::new());
        sidebar.set_clipboard_backend(clipboard.clone());

        // 1. Watch expressions: add, edit, evaluate, expand, copy, remove
        let wid = sidebar.watch.add_expression("items.len()").unwrap();
        sidebar.watch.apply_evaluation(
            wid,
            EvaluateResponseBody {
                result: "Vec(3)".to_string(),
                type_name: Some("Vec<i32>".to_string()),
                variables_reference: 500,
            },
        );
        assert_eq!(sidebar.watch.toggle_watch_expand(wid), Some(500));
        sidebar.watch.apply_children(
            500,
            vec![Variable {
                name: "[0]".to_string(),
                value: "10".to_string(),
                type_name: Some("i32".to_string()),
                variables_reference: 0,
                evaluate_name: Some("items[0]".to_string()),
            }],
        );
        let copied = sidebar
            .watch
            .copy_value(wid, Some(clipboard.as_ref()))
            .unwrap();
        assert_eq!(copied, "Vec(3)");
        assert_eq!(clipboard.read_text().unwrap(), "Vec(3)");

        assert!(sidebar.watch.start_edit(wid));
        sidebar.watch.edit_input_text = "items[0]".to_string();
        assert_eq!(sidebar.watch.commit_edit(), Some(wid));
        assert_eq!(sidebar.watch.expressions[0].expression, "items[0]");

        // 2. Breakpoints: line, inline column, conditional, hit-count, logpoint, function, exception, data
        let bp_line = sidebar
            .breakpoints_state
            .add_conditional_breakpoint(
                "src/main.rs",
                12,
                Some("x > 5".to_string()),
                Some(">= 2".to_string()),
            );
        let bp_col = sidebar
            .breakpoints_state
            .add_source_breakpoint("src/main.rs", 15, Some(18));
        let bp_log = sidebar
            .breakpoints_state
            .add_logpoint("src/main.rs", 20, "x is {x}");
        let fn_bp = sidebar
            .breakpoints_state
            .add_function_breakpoint("calculate_sum")
            .unwrap();
        let data_bp = sidebar.breakpoints_state.add_data_breakpoint(
            "0x1000",
            "counter",
            DataBreakpointAccessType::ReadWrite,
        );
        sidebar.breakpoints_state.toggle_exception_filter("uncaught");

        assert_eq!(
            sidebar
                .breakpoints_state
                .active_source_breakpoints_for("src/main.rs")
                .len(),
            3
        );
        assert_eq!(
            sidebar.breakpoints_state.active_function_breakpoints().len(),
            1
        );
        assert_eq!(
            sidebar.breakpoints_state.active_exception_filter_args().0,
            vec!["uncaught".to_string()]
        );
        assert_eq!(sidebar.breakpoints_state.active_data_breakpoints().len(), 1);

        // Disable one breakpoint and inline edit condition on column breakpoint
        sidebar.breakpoints_state.toggle_source_enabled(bp_log);
        assert_eq!(
            sidebar
                .breakpoints_state
                .active_source_breakpoints_for("src/main.rs")
                .len(),
            2
        );
        sidebar.breakpoints_state.start_condition_edit(
            BreakpointEditTarget::Source(bp_col),
            BreakpointEditField::Condition,
        );
        sidebar.breakpoints_state.condition_editor.as_mut().unwrap().text = "ready == true".to_string();
        sidebar.breakpoints_state.commit_condition_edit();
        assert_eq!(
            sidebar
                .breakpoints_state
                .source_breakpoints
                .iter()
                .find(|b| b.id == bp_col)
                .unwrap()
                .condition
                .as_deref(),
            Some("ready == true")
        );

        // Global mute suppresses all active payloads without deleting breakpoints
        assert!(!sidebar.breakpoints_state.toggle_global_enabled());
        assert!(sidebar
            .breakpoints_state
            .active_source_breakpoints_for("src/main.rs")
            .is_empty());
        assert!(sidebar
            .breakpoints_state
            .active_function_breakpoints()
            .is_empty());
        assert!(sidebar.breakpoints_state.active_data_breakpoints().is_empty());
        assert!(sidebar.breakpoints_state.toggle_global_enabled());

        // 3. Variables lazy expansion, inline Set Value, copy value/expression
        let structured_var = Variable {
            name: "user".to_string(),
            value: "User { ... }".to_string(),
            type_name: Some("User".to_string()),
            variables_reference: 900,
            evaluate_name: Some("ctx.user".to_string()),
        };
        assert_eq!(sidebar.toggle_variable_expanded(900), Some(900));
        assert_eq!(sidebar.copy_variable_value(&structured_var), "User { ... }");
        assert_eq!(
            sidebar.copy_variable_as_expression(&structured_var),
            "ctx.user"
        );
        sidebar.start_edit_variable(100, "x", "42");
        sidebar.variable_edit_text = "100".to_string();
        let set_act = sidebar.commit_edit_variable().unwrap();
        assert_eq!(
            set_act,
            DebugExtendedAction::SetVariable {
                variables_reference: 100,
                name: "x".to_string(),
                value: "100".to_string(),
            }
        );

        // Suppress unused warnings for ids
        assert!(bp_line > 0 && fn_bp > 0 && data_bp > 0);
        sidebar.breakpoints_state.remove_all();
        assert!(sidebar.breakpoints_state.source_breakpoints.is_empty());
    }

    #[test]
    fn test_debug_console_history_completions_ansi_filter_and_structured_expand() {
        let mut console = DebugConsoleView::new();
        console.append_output("stdout", "\x1b[32mPASS\x1b[0m all checks\n");
        console.append_output("stderr", "error: connection refused\n");
        console.append_structured_output("console", "Object { a: 1 }", 777, None);
        console.apply_variable_children(
            777,
            vec![Variable {
                name: "a".to_string(),
                value: "1".to_string(),
                type_name: Some("number".to_string()),
                variables_reference: 0,
                evaluate_name: Some("obj.a".to_string()),
            }],
        );

        let segs = parse_ansi_segments(
            "\x1b[31mERR\x1b[0m ok",
            Rgba::new(1.0, 1.0, 1.0, 1.0),
        );
        assert_eq!(segs.len(), 2);
        assert_eq!(segs[0].0, "ERR");
        assert_eq!(segs[1].0, " ok");

        // Expand structured entry
        console.toggle_entry_expand(2);
        assert!(console.entries[2].expanded);

        let bounds = Rect::from_xywh(0.0, 0.0, 700.0, 220.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();
        let mut scene = Scene::new();
        console.render(bounds, &theme, &font, &mut scene);
        assert!(scene.contains_text("PASS"));
        assert!(scene.contains_text("a: 1 (number)"));

        // History Up/Down & REPL submit
        console.input_focused = true;
        console.input_text = "x + 1".to_string();
        console.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Enter, Modifiers::none())),
            bounds,
        );
        console.input_text = "y * 2".to_string();
        console.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Enter, Modifiers::none())),
            bounds,
        );
        assert_eq!(console.history, vec!["x + 1", "y * 2"]);

        console.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::ArrowUp, Modifiers::none())),
            bounds,
        );
        assert_eq!(console.input_text, "y * 2");
        console.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::ArrowUp, Modifiers::none())),
            bounds,
        );
        assert_eq!(console.input_text, "x + 1");

        // Completions dropdown accept
        console.input_text = "con".to_string();
        console.set_completions(vec![DapCompletionItem {
            label: "console".to_string(),
            text: Some("console".to_string()),
            sort_text: None,
            detail: Some("global".to_string()),
            item_type: None,
            start: None,
            length: None,
            selection_start: None,
            selection_length: None,
        }]);
        console.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Tab, Modifiers::none())),
            bounds,
        );
        assert_eq!(console.input_text, "console");
        assert!(!console.completions_open);

        // Filter excludes stderr
        console.set_filter("!stderr");
        let mut filtered_scene = Scene::new();
        console.render(bounds, &theme, &font, &mut filtered_scene);
        assert!(!filtered_scene.contains_text("connection refused"));
        assert!(filtered_scene.contains_text("PASS"));
    }

    #[test]
    fn test_debug_hover_inline_values_disassembly_and_memory_hex_views() {
        // 1. Hover evaluation model
        let mut hover = DebugHoverModel::new();
        hover.show(
            "cfg",
            EvaluateResponseBody {
                result: "Config { port: 8080 }".to_string(),
                type_name: Some("Config".to_string()),
                variables_reference: 55,
            },
            Point::new(40.0, 60.0),
        );
        assert_eq!(hover.toggle_root_expand(), Some(55));
        hover.apply_children(
            55,
            vec![Variable {
                name: "port".to_string(),
                value: "8080".to_string(),
                type_name: Some("u16".to_string()),
                variables_reference: 0,
                evaluate_name: Some("cfg.port".to_string()),
            }],
        );
        let bounds = Rect::from_xywh(0.0, 0.0, 800.0, 500.0);
        let theme = WorkbenchThemeStyles::dark_default();
        let font = FontMetrics::default_monospace();
        let mut h_scene = Scene::new();
        hover.render(bounds, &theme, &font, &mut h_scene);
        assert!(h_scene.contains_text("port: 8080"));

        // 2. Inline debug values
        let src = vec!["fn f(a: i32) {", "    let b = a + 1;", "    println!(\"{b}\");", "}"];
        let scopes = vec![Scope {
            name: "Locals".to_string(),
            variables_reference: 1,
            expensive: false,
            named_variables: None,
            indexed_variables: None,
        }];
        let mut vars = HashMap::new();
        vars.insert(
            1,
            vec![
                Variable {
                    name: "a".to_string(),
                    value: "7".to_string(),
                    type_name: None,
                    variables_reference: 0,
                    evaluate_name: None,
                },
                Variable {
                    name: "b".to_string(),
                    value: "8".to_string(),
                    type_name: None,
                    variables_reference: 0,
                    evaluate_name: None,
                },
            ],
        );
        let inline_vals = compute_inline_debug_values(&src, 3, &scopes, &vars);
        assert!(inline_vals.iter().any(|v| v.line == 1 && v.display_text == "a = 7"));
        assert!(inline_vals.iter().any(|v| v.line == 1 && v.display_text == "b = 8"));

        // 3. Disassembly View
        let mut disasm = DisassemblyView::new();
        disasm.set_instructions(
            "0x1000",
            vec![
                DisassembledInstruction {
                    address: "0x1000".to_string(),
                    instruction_bytes: Some("55".to_string()),
                    instruction: "push rbp".to_string(),
                    symbol: Some("main".to_string()),
                    location: None,
                    line: Some(1),
                    column: None,
                    end_line: None,
                    end_column: None,
                },
                DisassembledInstruction {
                    address: "0x1001".to_string(),
                    instruction_bytes: Some("48 89 e5".to_string()),
                    instruction: "mov rbp, rsp".to_string(),
                    symbol: None,
                    location: None,
                    line: Some(1),
                    column: None,
                    end_line: None,
                    end_column: None,
                },
            ],
            Some("0x1001".to_string()),
        );
        assert_eq!(disasm.selected_index, 1);
        assert!(disasm.toggle_address_breakpoint("0x1001"));
        let mut d_scene = Scene::new();
        disasm.render(bounds, &theme, &font, &mut d_scene);
        assert!(d_scene.contains_text("mov rbp, rsp"));
        assert!(d_scene.contains_text("0x1001"));

        // 4. Memory Hex View (base64 roundtrip + nibble edit + writeMemory payload)
        let raw = b"Hello, RustCode!";
        let b64 = base64_encode(raw);
        assert_eq!(base64_decode(&b64).unwrap(), raw);

        let mut mem = MemoryHexView::new();
        let count = mem
            .load_from_response(
                "0x2000",
                &ReadMemoryResponseBody {
                    address: "0x2000".to_string(),
                    unreadable_bytes: None,
                    data: Some(b64),
                },
            )
            .unwrap();
        assert_eq!(count, raw.len());

        // Type hex nibbles '4' '1' ('A') at offset 0 and commit with Enter
        mem.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('4'), Modifiers::none())),
            bounds,
        );
        mem.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Char('1'), Modifiers::none())),
            bounds,
        );
        assert_eq!(mem.effective_byte(0), Some(0x41));
        mem.handle_event(
            &InputEvent::KeyDown(KeyEvent::new(KeyCode::Enter, Modifiers::none())),
            bounds,
        );
        match mem.last_action {
            Some(MemoryViewAction::WriteMemory {
                ref memory_reference,
                offset,
                ref bytes,
                ref base64_data,
            }) => {
                assert_eq!(memory_reference, "0x2000");
                assert_eq!(offset, 0);
                assert_eq!(bytes, &[0x41]);
                assert_eq!(base64_decode(base64_data).unwrap(), vec![0x41]);
            }
            ref other => panic!("expected WriteMemory, got {:?}", other),
        }

        let mut m_scene = Scene::new();
        mem.render(bounds, &theme, &font, &mut m_scene);
        assert!(m_scene.contains_text("0x0000000000002000"));
        assert!(m_scene.contains_text("Aello, RustCode!"));

        // NaN scroll safety
        let _ = disasm.handle_event(
            &InputEvent::ScrollWheel(ScrollEvent::new(Point::new(100.0, 100.0), 0.0, f32::NAN)),
            bounds,
        );
        let _ = mem.handle_event(
            &InputEvent::ScrollWheel(ScrollEvent::new(Point::new(100.0, 100.0), 0.0, f32::NAN)),
            bounds,
        );
    }

    #[tokio::test]
    async fn test_debug_sidebar_sync_from_dap_client_and_dispatch() {
        use rustcode_protocols::codec::{read_framed_message, write_framed_message};
        use tokio::io::duplex;

        let (client_io, server_io) = duplex(8192);
        let (c_reader, c_writer) = tokio::io::split(client_io);
        let client = DapClient::from_io(c_reader, c_writer);

        tokio::spawn(async move {
            let (mut s_reader, mut s_writer) = tokio::io::split(server_io);
            let mut buf = Vec::new();
            while let Ok(Some(bytes)) = read_framed_message(&mut s_reader, &mut buf).await {
                let msg: DapMessage = serde_json::from_slice(&bytes).unwrap();
                if let DapMessage::Request { seq, command, .. } = msg {
                    let body = match command.as_str() {
                        "threads" => Some(serde_json::json!({
                            "threads": [{ "id": 7, "name": "worker-7" }]
                        })),
                        "stackTrace" => Some(serde_json::json!({
                            "stackFrames": [{
                                "id": 21,
                                "name": "compute()",
                                "source": { "name": "lib.rs", "path": "src/lib.rs" },
                                "line": 9,
                                "column": 3
                            }]
                        })),
                        "scopes" => Some(serde_json::json!({
                            "scopes": [{
                                "name": "Locals",
                                "variablesReference": 300,
                                "expensive": false
                            }]
                        })),
                        "variables" => Some(serde_json::json!({
                            "variables": [{
                                "name": "total",
                                "value": "99",
                                "type": "usize",
                                "variablesReference": 0
                            }]
                        })),
                        "setVariable" => Some(serde_json::json!({
                            "value": "250",
                            "type": "usize"
                        })),
                        "evaluate" => Some(serde_json::json!({
                            "result": "198",
                            "variablesReference": 0
                        })),
                        "restartFrame" => None,
                        _ => None,
                    };
                    let resp = DapMessage::Response {
                        seq: seq + 100,
                        request_seq: seq,
                        success: true,
                        command: command.clone(),
                        message: None,
                        body,
                    };
                    let _ =
                        write_framed_message(&mut s_writer, &serde_json::to_vec(&resp).unwrap())
                            .await;
                    if command == "disconnect" {
                        break;
                    }
                }
            }
        });

        let mut sidebar = DebugSidebarView::default();
        sidebar.attach_dap_client(&client);
        let wid = sidebar.watch.add_expression("total * 2").unwrap();
        sidebar.sync_from_dap_client(&client, None).await.unwrap();
        assert!(sidebar.session.is_active);
        assert!(sidebar.session.is_paused);
        assert_eq!(sidebar.session.active_thread_id, Some(7));
        assert_eq!(sidebar.session.active_frame_id, Some(21));
        assert_eq!(sidebar.session.threads[0].name, "worker-7");
        assert_eq!(sidebar.session.call_stack[0].name, "compute()");
        assert_eq!(sidebar.session.scopes[0].name, "Locals");
        assert_eq!(sidebar.session.variables[&300][0].value, "99");
        // Watch expression automatically evaluated during sync_from_dap_client
        assert_eq!(
            sidebar
                .watch
                .expressions
                .iter()
                .find(|w| w.id == wid)
                .unwrap()
                .value
                .as_deref(),
            Some("198")
        );

        // Extended action: SetVariable updates cached variable
        sidebar
            .dispatch_extended_action(
                &DebugExtendedAction::SetVariable {
                    variables_reference: 300,
                    name: "total".to_string(),
                    value: "250".to_string(),
                },
                &client,
            )
            .await
            .unwrap();
        assert_eq!(sidebar.session.variables[&300][0].value, "250");

        // Extended action: RestartFrame
        sidebar
            .dispatch_extended_action(&DebugExtendedAction::RestartFrame { frame_id: 21 }, &client)
            .await
            .unwrap();

        let eval_res = sidebar
            .dispatch_view_action(
                &DebugViewAction::EvaluateExpression {
                    expression: "total * 2".to_string(),
                },
                &client,
            )
            .await
            .unwrap();
        assert_eq!(eval_res.as_deref(), Some("198"));
        assert!(sidebar
            .session
            .console_output
            .iter()
            .any(|e| e.text.contains("198")));

        sidebar
            .dispatch_toolbar_action(&DebugToolbarAction::StepOver, &client)
            .await
            .unwrap();
        sidebar
            .dispatch_toolbar_action(&DebugToolbarAction::Stop, &client)
            .await
            .unwrap();
        assert!(!sidebar.session.is_active);
        assert!(sidebar.session.threads.is_empty());
    }

    #[tokio::test]
    async fn test_dap_reverse_requests_bridge_run_in_terminal_and_start_debugging() {
        use rustcode_protocols::codec::{read_framed_message, write_framed_message};
        use tokio::io::duplex;

        let (client_io, server_io) = duplex(8192);
        let (c_reader, c_writer) = tokio::io::split(client_io);
        let client = DapClient::from_io(c_reader, c_writer);

        let mut sidebar = DebugSidebarView::default();
        sidebar.attach_dap_client(&client);

        let server_task = tokio::spawn(async move {
            let (mut s_reader, mut s_writer) = tokio::io::split(server_io);
            let req1 = DapMessage::Request {
                seq: 1,
                command: "runInTerminal".to_string(),
                arguments: Some(serde_json::json!({
                    "kind": "integrated",
                    "title": "Debug Target",
                    "cwd": "/workspace",
                    "args": ["node", "app.js"]
                })),
            };
            write_framed_message(&mut s_writer, &serde_json::to_vec(&req1).unwrap())
                .await
                .unwrap();

            let req2 = DapMessage::Request {
                seq: 2,
                command: "startDebugging".to_string(),
                arguments: Some(serde_json::json!({
                    "request": "launch",
                    "configuration": { "type": "pwa-node", "name": "Child" }
                })),
            };
            write_framed_message(&mut s_writer, &serde_json::to_vec(&req2).unwrap())
                .await
                .unwrap();

            let mut buf = Vec::new();
            let mut responses = 0usize;
            while responses < 2 {
                if let Ok(Some(bytes)) = read_framed_message(&mut s_reader, &mut buf).await {
                    let msg: DapMessage = serde_json::from_slice(&bytes).unwrap();
                    if let DapMessage::Response { success, .. } = msg {
                        assert!(success);
                        responses += 1;
                    }
                }
            }
        });

        server_task.await.unwrap();
        let mut console = DebugConsoleView::new();
        let host_events = sidebar.drain_bridge_events(Some(&mut console));
        assert!(host_events
            .iter()
            .any(|e| matches!(e, DapBridgeEvent::RunInTerminal(a) if a.args == vec!["node", "app.js"])));
        assert!(host_events
            .iter()
            .any(|e| matches!(e, DapBridgeEvent::StartDebugging(a) if a.request == "launch")));
    }

    #[tokio::test]
    async fn test_debug_multi_root_launch_configs_multi_session_and_dap_views() {
        use rustcode_protocols::codec::{read_framed_message, write_framed_message};
        use tokio::io::duplex;

        // 1. Multi-root launch config discovery + compounds + "Add Configuration..."
        let tmp = std::env::temp_dir().join(format!(
            "rc_debug_multi_root_{}",
            uuid::Uuid::new_v4().simple()
        ));
        let folder_a = tmp.join("backend");
        let folder_b = tmp.join("frontend");
        std::fs::create_dir_all(folder_a.join(".vscode")).unwrap();
        std::fs::create_dir_all(folder_b.join(".vscode")).unwrap();
        std::fs::write(
            folder_a.join(".vscode/launch.json"),
            r#"{
                "version": "0.2.0",
                "configurations": [
                    { "type": "lldb", "request": "launch", "name": "Run API", "program": "target/api" }
                ],
                "compounds": [
                    { "name": "Full Stack", "configurations": ["Run API", "Run Web"] }
                ]
            }"#,
        )
        .unwrap();
        std::fs::write(
            folder_b.join(".vscode/launch.json"),
            r#"{
                "version": "0.2.0",
                "configurations": [
                    { "type": "pwa-node", "request": "launch", "name": "Run Web", "program": "index.js" }
                ]
            }"#,
        )
        .unwrap();

        let mut sidebar = DebugSidebarView::default();
        let loaded = sidebar.load_workspace_launch_configs(&[
            ("backend", folder_a.as_path()),
            ("frontend", folder_b.as_path()),
        ]);
        assert_eq!(loaded, 3); // 2 configs + 1 compound
        assert_eq!(sidebar.launch_configurations.len(), 2);
        assert_eq!(sidebar.launch_compounds.len(), 1);
        assert!(sidebar.launch_configurations[0].name.contains("backend"));
        assert!(sidebar.launch_configurations[1].name.contains("frontend"));

        // 2. Multi-session Call Stack (compound sessions)
        sidebar.session.sessions.push(DebugSubSession {
            id: "sess-api".to_string(),
            name: "Run API".to_string(),
            session_type: "lldb".to_string(),
            is_paused: true,
            active_thread_id: Some(1),
            active_frame_id: Some(10),
            expanded: true,
            threads: vec![Thread { id: 1, name: "api-main".to_string() }],
            thread_paused: HashMap::from([(1, true)]),
            thread_frames: {
                let mut m = HashMap::new();
                m.insert(
                    1,
                    vec![StackFrame {
                        id: 10,
                        name: "handle_req".to_string(),
                        source: Some(Source {
                            name: Some("api.rs".to_string()),
                            path: Some("src/api.rs".to_string()),
                            source_reference: None,
                        }),
                        line: 42,
                        column: 1,
                    }],
                );
                m
            },
        });
        sidebar.session.sessions.push(DebugSubSession {
            id: "sess-web".to_string(),
            name: "Run Web".to_string(),
            session_type: "pwa-node".to_string(),
            is_paused: false,
            active_thread_id: Some(2),
            active_frame_id: None,
            expanded: true,
            threads: vec![Thread { id: 2, name: "web-worker".to_string() }],
            thread_paused: HashMap::from([(2, false)]),
            thread_frames: HashMap::new(),
        });
        sidebar.session.is_active = true;
        let bounds = Rect::from_xywh(0.0, 0.0, 320.0, 720.0);
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();
        let mut scene = Scene::new();
        sidebar.render(bounds, &theme, &font, &mut scene);
        assert!(scene.contains_text("Run API"));
        assert!(scene.contains_text("Run Web"));
        assert!(scene.contains_text("handle_req"));

        // 3. Async DAP completions, disassemble, readMemory, writeMemory
        let (client_io, server_io) = duplex(8192);
        let (c_reader, c_writer) = tokio::io::split(client_io);
        let client = DapClient::from_io(c_reader, c_writer);

        tokio::spawn(async move {
            let (mut s_reader, mut s_writer) = tokio::io::split(server_io);
            let mut buf = Vec::new();
            while let Ok(Some(bytes)) = read_framed_message(&mut s_reader, &mut buf).await {
                let msg: DapMessage = serde_json::from_slice(&bytes).unwrap();
                if let DapMessage::Request { seq, command, .. } = msg {
                    let body = match command.as_str() {
                        "completions" => Some(serde_json::json!({
                            "targets": [
                                { "label": "counter", "type": "variable" },
                                { "label": "count_items()", "type": "function" }
                            ]
                        })),
                        "disassemble" => Some(serde_json::json!({
                            "instructions": [
                                { "address": "0x4000", "instruction": "nop", "instructionBytes": "90" },
                                { "address": "0x4001", "instruction": "ret", "instructionBytes": "c3" }
                            ]
                        })),
                        "readMemory" => Some(serde_json::json!({
                            "address": "0x8000",
                            "data": base64_encode(b"ABCD")
                        })),
                        "writeMemory" => Some(serde_json::json!({
                            "bytesWritten": 1
                        })),
                        _ => None,
                    };
                    let resp = DapMessage::Response {
                        seq: seq + 50,
                        request_seq: seq,
                        success: true,
                        command,
                        message: None,
                        body,
                    };
                    let _ = write_framed_message(&mut s_writer, &serde_json::to_vec(&resp).unwrap()).await;
                }
            }
        });

        let mut console = DebugConsoleView::new();
        console.input_text = "cou".to_string();
        let comp_count = console.fetch_completions(&client, Some(10)).await.unwrap();
        assert_eq!(comp_count, 2);

        let mut disasm = DisassemblyView::new();
        let ins_count = disasm
            .load_from_client(&client, "0x4000", 0, 2, Some("0x4001".to_string()))
            .await
            .unwrap();
        assert_eq!(ins_count, 2);
        assert_eq!(disasm.selected_index, 1);

        let mut mem = MemoryHexView::new();
        let read_len = mem.read_from_client(&client, "0x8000", None, 4).await.unwrap();
        assert_eq!(read_len, 4);
        assert_eq!(mem.effective_byte(0), Some(b'A'));
        mem.dirty_bytes.insert(0, b'Z');
        let written = mem.commit_to_client(&client).await.unwrap();
        assert_eq!(written, 1);
        assert!(mem.dirty_bytes.is_empty());
        assert_eq!(mem.effective_byte(0), Some(b'Z'));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn test_regression_breakpoint_clearing_dap_sync_and_no_legacy_resurrection() {
        use rustcode_protocols::codec::{read_framed_message, write_framed_message};
        use tokio::io::duplex;

        let recorded: Arc<RwLock<Vec<(String, serde_json::Value)>>> =
            Arc::new(RwLock::new(Vec::new()));
        let recorded_srv = recorded.clone();

        let (client_io, server_io) = duplex(16384);
        let (c_reader, c_writer) = tokio::io::split(client_io);
        let client = DapClient::from_io(c_reader, c_writer);

        tokio::spawn(async move {
            let (mut s_reader, mut s_writer) = tokio::io::split(server_io);
            let mut buf = Vec::new();
            while let Ok(Some(bytes)) = read_framed_message(&mut s_reader, &mut buf).await {
                let msg: DapMessage = serde_json::from_slice(&bytes).unwrap();
                if let DapMessage::Request {
                    seq,
                    command,
                    arguments,
                } = msg
                {
                    recorded_srv
                        .write()
                        .push((command.clone(), arguments.unwrap_or(serde_json::Value::Null)));
                    let body = match command.as_str() {
                        "setBreakpoints"
                        | "setFunctionBreakpoints"
                        | "setDataBreakpoints" => Some(serde_json::json!({ "breakpoints": [] })),
                        _ => None,
                    };
                    let resp = DapMessage::Response {
                        seq: seq + 100,
                        request_seq: seq,
                        success: true,
                        command,
                        message: None,
                        body,
                    };
                    let _ =
                        write_framed_message(&mut s_writer, &serde_json::to_vec(&resp).unwrap())
                            .await;
                }
            }
        });

        let mut sidebar = DebugSidebarView::new(DebugSessionState::sample_session());
        let fn_id = sidebar.breakpoints_state.add_function_breakpoint("main").unwrap();
        let data_id = sidebar.breakpoints_state.add_data_breakpoint(
            "mem_0",
            "counter",
            DataBreakpointAccessType::Write,
        );

        // Initial sync sends non-empty source, function, and data breakpoints
        sidebar
            .breakpoints_state
            .sync_all_to_client(&client)
            .await
            .unwrap();
        recorded.write().clear();

        // Click RemoveSourceBp in the UI on the last source breakpoint (`src/main.rs:14`)
        let bounds = Rect::from_xywh(0.0, 0.0, 320.0, 720.0);
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();
        let mut scene = Scene::new();
        sidebar.render(bounds, &theme, &font, &mut scene);
        let del_rect = sidebar
            .ui_targets
            .read()
            .iter()
            .find(|(_, t)| matches!(t, SidebarUiTarget::RemoveSourceBp(_)))
            .map(|(r, _)| *r)
            .expect("RemoveSourceBp target should exist");
        let del_pt = Point::new(
            del_rect.min_x() + del_rect.width() * 0.5,
            del_rect.min_y() + del_rect.height() * 0.5,
        );
        assert_eq!(
            sidebar.handle_event(
                &InputEvent::MouseDown(MouseEvent::new(del_pt, MouseButton::Left)),
                bounds,
            ),
            EventResult::Consumed
        );

        // Legacy session.breakpoints must NOT keep deleted breakpoint or resurrect it on render
        assert!(sidebar.breakpoints_state.source_breakpoints.is_empty());
        assert!(sidebar.session.breakpoints.is_empty());
        sidebar.callstack_collapsed = true;
        let mut after_scene = Scene::new();
        sidebar.render(bounds, &theme, &font, &mut after_scene);
        assert!(!after_scene.contains_text("main.rs:14"));
        assert!(!sidebar
            .click_targets
            .read()
            .iter()
            .any(|(_, a)| matches!(a, DebugViewAction::JumpToBreakpoint { .. })));

        // Remove last function & data breakpoints and sync -> adapter receives empty [] for ALL THREE
        assert!(sidebar.breakpoints_state.remove_function_breakpoint(fn_id));
        assert!(sidebar.breakpoints_state.remove_data_breakpoint(data_id));
        sidebar
            .breakpoints_state
            .sync_all_to_client(&client)
            .await
            .unwrap();

        {
            let calls = recorded.read();
            assert!(calls.iter().any(|(cmd, args)| {
                cmd == "setBreakpoints"
                    && args["source"]["path"] == "src/main.rs"
                    && args["breakpoints"].as_array().is_some_and(Vec::is_empty)
            }));
            assert!(calls.iter().any(|(cmd, args)| {
                cmd == "setFunctionBreakpoints"
                    && args["breakpoints"].as_array().is_some_and(Vec::is_empty)
            }));
            assert!(calls.iter().any(|(cmd, args)| {
                cmd == "setDataBreakpoints"
                    && args["breakpoints"].as_array().is_some_and(Vec::is_empty)
            }));
        }

        // RemoveAllBreakpoints clears previously populated breakpoints on adapter too
        recorded.write().clear();
        sidebar.breakpoints_state.add_source_breakpoint("src/a.rs", 5, None);
        sidebar.breakpoints_state.add_function_breakpoint("helper");
        sidebar.breakpoints_state.add_data_breakpoint("d1", "x", DataBreakpointAccessType::Read);
        sidebar.breakpoints_state.remove_all();
        sidebar
            .breakpoints_state
            .sync_all_to_client(&client)
            .await
            .unwrap();
        {
            let calls = recorded.read();
            assert!(calls.iter().any(|(cmd, args)| {
                cmd == "setBreakpoints"
                    && args["source"]["path"] == "src/a.rs"
                    && args["breakpoints"].as_array().is_some_and(Vec::is_empty)
            }));
            assert!(calls.iter().any(|(cmd, args)| {
                cmd == "setFunctionBreakpoints"
                    && args["breakpoints"].as_array().is_some_and(Vec::is_empty)
            }));
            assert!(calls.iter().any(|(cmd, args)| {
                cmd == "setDataBreakpoints"
                    && args["breakpoints"].as_array().is_some_and(Vec::is_empty)
            }));
        }

        // Disabled / muted breakpoint must NOT fall back to legacy `session.breakpoints`
        recorded.write().clear();
        sidebar.session.toggle_breakpoint("src/lib.rs", 20);
        let lib_bp_id = sidebar
            .breakpoints_state
            .add_source_breakpoint("src/lib.rs", 20, None);
        sidebar.breakpoints_state.toggle_source_enabled(lib_bp_id);
        sidebar
            .dispatch_view_action(
                &DebugViewAction::ToggleBreakpoint {
                    path: "src/lib.rs".to_string(),
                    line: 20,
                },
                &client,
            )
            .await
            .unwrap();
        {
            let calls = recorded.read();
            assert!(calls.iter().any(|(cmd, args)| {
                cmd == "setBreakpoints"
                    && args["source"]["path"] == "src/lib.rs"
                    && args["breakpoints"].as_array().is_some_and(Vec::is_empty)
            }));
        }
    }

    #[test]
    fn test_regression_debug_sidebar_scrolled_body_targets_clipped_and_bp_glyphs_rendered() {
        let mut sidebar = DebugSidebarView::new(DebugSessionState::sample_session());
        sidebar.set_launch_configurations(vec![LaunchConfiguration {
            adapter_type: "lldb".to_string(),
            request: "launch".to_string(),
            name: "Launch Main".to_string(),
            program: Some("target/main".to_string()),
            cwd: None,
            args: Vec::new(),
            env: HashMap::new(),
            stop_on_entry: None,
            pre_launch_task: None,
            extra: serde_json::Map::new(),
        }]);
        sidebar.watch.add_expression("x + 1");

        let bounds = Rect::from_xywh(0.0, 0.0, 320.0, 600.0);
        let font = FontMetrics::default_monospace();
        let theme = WorkbenchThemeStyles::dark_default();

        // At scroll_top = 0, source breakpoint edit/delete glyphs are rendered
        let mut scene0 = Scene::new();
        sidebar.render(bounds, &theme, &font, &mut scene0);
        let has_icon = |scene: &Scene, name: &str| {
            let glyph = rustcode_platform::render::codicon(name).unwrap().to_string();
            scene.glyph_runs().iter().any(|r| r.text == glyph)
        };
        assert!(has_icon(&scene0, "edit"));
        assert!(has_icon(&scene0, "close"));
        // Breakpoints title actions use codicons, not a red text "x".
        assert!(has_icon(&scene0, "close-all"));
        assert!(has_icon(&scene0, "activate-breakpoints"));
        assert!(!scene0.contains_text("×"));

        // Compute where WATCH header originally sits and scroll it directly behind the header bar
        let watch_y = sidebar
            .ui_targets
            .read()
            .iter()
            .find(|(_, t)| matches!(t, SidebarUiTarget::ToggleWatchSection))
            .map(|(r, _)| r.min_y())
            .expect("ToggleWatchSection target should exist at scroll 0");
        sidebar.scroll_top = (watch_y - 12.0).max(40.0);

        let mut scrolled_scene = Scene::new();
        sidebar.render(bounds, &theme, &font, &mut scrolled_scene);

        // No body UI target may leak into the top 28px header region
        for (rect, target) in sidebar.ui_targets.read().iter() {
            if !matches!(target, SidebarUiTarget::ToggleLaunchDropdown) {
                assert!(
                    rect.min_y() >= bounds.min_y() + 28.0,
                    "body target {:?} leaked into header at y={}",
                    target,
                    rect.min_y()
                );
            }
        }

        // Clicking launch dropdown in header opens dropdown and does NOT toggle Watch section
        let dropdown_pt = Point::new(bounds.min_x() + 60.0, bounds.min_y() + 14.0);
        assert!(!sidebar.watch.collapsed);
        assert!(!sidebar.launch_dropdown_open);
        assert_eq!(
            sidebar.handle_event(
                &InputEvent::MouseDown(MouseEvent::new(dropdown_pt, MouseButton::Left)),
                bounds,
            ),
            EventResult::Consumed
        );
        assert!(sidebar.launch_dropdown_open);
        assert!(!sidebar.watch.collapsed);
    }

    #[tokio::test]
    async fn test_regression_memory_hex_view_retains_read_offset_and_empty_bytes_safe() {
        use rustcode_protocols::codec::{read_framed_message, write_framed_message};
        use tokio::io::duplex;

        let written_offsets: Arc<RwLock<Vec<Option<i64>>>> = Arc::new(RwLock::new(Vec::new()));
        let written_srv = written_offsets.clone();

        let (client_io, server_io) = duplex(8192);
        let (c_reader, c_writer) = tokio::io::split(client_io);
        let client = DapClient::from_io(c_reader, c_writer);

        tokio::spawn(async move {
            let (mut s_reader, mut s_writer) = tokio::io::split(server_io);
            let mut buf = Vec::new();
            while let Ok(Some(bytes)) = read_framed_message(&mut s_reader, &mut buf).await {
                let msg: DapMessage = serde_json::from_slice(&bytes).unwrap();
                if let DapMessage::Request {
                    seq,
                    command,
                    arguments,
                } = msg
                {
                    let body = match command.as_str() {
                        "readMemory" => Some(serde_json::json!({
                            "address": "0x1040",
                            "data": base64_encode(b"0123456789ABCDEF")
                        })),
                        "writeMemory" => {
                            let off = arguments
                                .as_ref()
                                .and_then(|a| a.get("offset"))
                                .and_then(|v| v.as_i64());
                            written_srv.write().push(off);
                            Some(serde_json::json!({ "bytesWritten": 1 }))
                        }
                        _ => None,
                    };
                    let resp = DapMessage::Response {
                        seq: seq + 50,
                        request_seq: seq,
                        success: true,
                        command,
                        message: None,
                        body,
                    };
                    let _ =
                        write_framed_message(&mut s_writer, &serde_json::to_vec(&resp).unwrap())
                            .await;
                }
            }
        });

        let mut mem = MemoryHexView::new();
        let len = mem
            .read_from_client(&client, "0x1000", Some(64), 16)
            .await
            .unwrap();
        assert_eq!(len, 16);
        assert_eq!(mem.read_offset, 64);

        // Editing byte at index 3 must write back at offset 64 + 3 = 67
        assert!(mem.edit_byte(3, 0xAB));
        let written = mem.commit_to_client(&client).await.unwrap();
        assert_eq!(written, 1);
        assert_eq!(*written_offsets.read(), vec![Some(67)]);

        // Empty `bytes` with stale `selected_offset` must never underflow on arrow keys
        let mut empty_mem = MemoryHexView::new();
        empty_mem.selected_offset = Some(0);
        let bounds = Rect::from_xywh(0.0, 0.0, 640.0, 320.0);
        for kc in [
            KeyCode::ArrowRight,
            KeyCode::ArrowDown,
            KeyCode::ArrowLeft,
            KeyCode::ArrowUp,
            KeyCode::Char('a'),
        ] {
            let res = empty_mem.handle_event(
                &InputEvent::KeyDown(KeyEvent::new(kc, Modifiers::none())),
                bounds,
            );
            assert_eq!(res, EventResult::Ignored);
        }
        assert_eq!(empty_mem.selected_offset, None);
    }
}
