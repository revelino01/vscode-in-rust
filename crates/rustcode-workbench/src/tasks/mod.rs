//! VS Code `.vscode/tasks.json` (version 2.0.0) JSONC parser, variable expander, auto-detected
//! providers, inputs resolver, DAG scheduler, and terminal-backed `TaskRunner`.

pub mod engine;
pub mod inputs;
pub mod providers;
pub mod task_engine_lifted;
pub mod terminal_host;

pub use engine::{
    collect_dynamic_var_refs, evaluate_problem_patterns, resolve_task_dag,
    substitute_variables_with, DagDependsOrder, DagError, DagNode, DagTaskSpec, DynamicVarRef,
    EnginePatternRule, MatchedProblem, MatchedSeverity, ResolvedTaskDag, TaskWave,
};
pub use inputs::{
    collect_task_dynamic_refs, resolve_inputs_for_task, CallbackTaskInputResolver,
    HeadlessTaskInputResolver, ResolvedTaskInputs, TaskInputDefinition, TaskInputResolver,
    TaskInputType, TaskPickOption,
};
pub use providers::{
    detect_cargo_tasks, detect_grunt_tasks, detect_gulp_tasks, detect_jake_tasks,
    detect_node_package_manager, detect_npm_tasks, detect_tsc_tasks, detect_workspace_tasks,
    is_pure_compound_task, synthesize_provider_command, DetectedTask, NodePackageManager,
};
pub use terminal_host::{
    HeadlessTaskLauncherState, HeadlessTaskTerminalLauncher, PtyTaskSession,
    PtyTaskTerminalLauncher, ResolvedTaskPresentation, TaskExecutionTarget, TaskTerminalEvent,
    TaskTerminalHost, TaskTerminalLaunchRequest, TaskTerminalLauncher, TaskTerminalSession,
};

use parking_lot::Mutex;
use regex::Regex;
use rustcode_ext_host::env::ExtHostEnvVarManager;
use rustcode_ext_host::manifest::TaskDefinitionContribution;
use rustcode_ext_host::provider::DiagnosticCollectionManager;
use rustcode_ext_host::tasks::{
    strip_ansi_sequences, ExtTaskExecutionState, ProblemMatcherContribution, ProblemMatcherRegistry,
};
use rustcode_platform::configuration::ConfigurationService;
use rustcode_protocols::dap::launch::strip_jsonc;
use rustcode_terminal::{TerminalSignal, DEFAULT_TERMINAL_COLS, DEFAULT_TERMINAL_ROWS};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};
use terminal_host::TaskTerminalPool;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskError {
    Io(String),
    InvalidJsonc(String),
    Json(String),
    InvalidConfiguration(String),
    UnknownTask(String),
    DependencyCycle(Vec<String>),
    ProcessSpawnFailed(String),
    Timeout(String),
}

impl std::fmt::Display for TaskError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(e) => write!(f, "I/O error: {e}"),
            Self::InvalidJsonc(e) => write!(f, "invalid JSONC syntax: {e}"),
            Self::Json(e) => write!(f, "invalid tasks.json JSON: {e}"),
            Self::InvalidConfiguration(e) => write!(f, "invalid task configuration: {e}"),
            Self::UnknownTask(label) => write!(f, "unknown task '{label}'"),
            Self::DependencyCycle(cycle) => {
                write!(f, "dependency cycle detected: {}", cycle.join(" -> "))
            }
            Self::ProcessSpawnFailed(e) => write!(f, "failed to spawn task process: {e}"),
            Self::Timeout(e) => write!(f, "task timed out: {e}"),
        }
    }
}

impl std::error::Error for TaskError {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TaskType {
    Shell,
    Process,
    #[serde(untagged)]
    Other(String),
}

impl TaskType {
    pub fn is_shell(&self) -> bool {
        matches!(self, Self::Shell)
    }

    pub fn as_str(&self) -> &str {
        match self {
            Self::Shell => "shell",
            Self::Process => "process",
            Self::Other(s) => s.as_str(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TaskArgQuoting {
    Escape,
    Strong,
    Weak,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskQuotedArg {
    pub value: String,
    #[serde(default)]
    pub quoting: Option<TaskArgQuoting>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum TaskArg {
    String(String),
    Quoted(TaskQuotedArg),
}

impl TaskArg {
    pub fn value(&self) -> &str {
        match self {
            Self::String(s) => s.as_str(),
            Self::Quoted(q) => q.value.as_str(),
        }
    }

    pub fn quoting(&self) -> Option<TaskArgQuoting> {
        match self {
            Self::String(_) => None,
            Self::Quoted(q) => q.quoting,
        }
    }

    pub fn expand(&self, ctx: &TaskVariableContext) -> Self {
        match self {
            Self::String(s) => Self::String(expand_task_variables(s, ctx)),
            Self::Quoted(q) => Self::Quoted(TaskQuotedArg {
                value: expand_task_variables(&q.value, ctx),
                quoting: q.quoting,
            }),
        }
    }

    pub fn expand_with_inputs(
        &self,
        ctx: &TaskVariableContext,
        inputs: &ResolvedTaskInputs,
    ) -> Self {
        match self {
            Self::String(s) => Self::String(expand_task_variables_with_inputs(s, ctx, inputs)),
            Self::Quoted(q) => Self::Quoted(TaskQuotedArg {
                value: expand_task_variables_with_inputs(&q.value, ctx, inputs),
                quoting: q.quoting,
            }),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShellOptions {
    #[serde(default)]
    pub executable: Option<String>,
    #[serde(default)]
    pub args: Option<Vec<String>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskOptions {
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub env: Option<HashMap<String, String>>,
    #[serde(default)]
    pub shell: Option<ShellOptions>,
}

impl TaskOptions {
    fn merge_with(&self, overlay: &Self) -> Self {
        let mut env = self.env.clone().unwrap_or_default();
        if let Some(overlay_env) = &overlay.env {
            for (k, v) in overlay_env {
                env.insert(k.clone(), v.clone());
            }
        }
        let merged_env = if self.env.is_none() && overlay.env.is_none() {
            None
        } else {
            Some(env)
        };

        let shell = match (&self.shell, &overlay.shell) {
            (Some(base), Some(over)) => Some(ShellOptions {
                executable: over.executable.clone().or_else(|| base.executable.clone()),
                args: over.args.clone().or_else(|| base.args.clone()),
            }),
            (None, Some(over)) => Some(over.clone()),
            (Some(base), None) => Some(base.clone()),
            (None, None) => None,
        };

        Self {
            cwd: overlay.cwd.clone().or_else(|| self.cwd.clone()),
            env: merged_env,
            shell,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TaskGroupKind {
    Build,
    Test,
    #[serde(untagged)]
    Other(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum TaskGroupSpec {
    Kind(TaskGroupKind),
    Detailed {
        kind: TaskGroupKind,
        #[serde(default, rename = "isDefault")]
        is_default: Option<bool>,
    },
}

impl TaskGroupSpec {
    pub fn kind(&self) -> &TaskGroupKind {
        match self {
            Self::Kind(k) | Self::Detailed { kind: k, .. } => k,
        }
    }

    pub fn is_default(&self) -> bool {
        match self {
            Self::Kind(_) => false,
            Self::Detailed { is_default, .. } => is_default.unwrap_or(false),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum DependsOnSpec {
    Single(String),
    Multiple(Vec<String>),
}

impl DependsOnSpec {
    pub fn labels(&self) -> Vec<&str> {
        match self {
            Self::Single(s) => vec![s.as_str()],
            Self::Multiple(list) => list.iter().map(String::as_str).collect(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DependsOrder {
    #[default]
    Parallel,
    Sequence,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ProblemMatcherEntry {
    Name(String),
    Inline(Box<ProblemMatcherContribution>),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ProblemMatcherField {
    Single(String),
    // `Multiple` must be tried before `Inline`: serde can deserialize a struct from a JSON
    // array positionally, which would turn `["$gcc", "$tsc"]` into one bogus inline matcher.
    Multiple(Vec<ProblemMatcherEntry>),
    Inline(Box<ProblemMatcherContribution>),
}

impl ProblemMatcherField {
    pub fn entries(&self) -> Vec<ProblemMatcherEntry> {
        match self {
            Self::Single(s) => vec![ProblemMatcherEntry::Name(s.clone())],
            Self::Inline(c) => vec![ProblemMatcherEntry::Inline(c.clone())],
            Self::Multiple(list) => list.clone(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TaskRevealKind {
    #[default]
    Always,
    Silent,
    Never,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TaskPanelKind {
    #[default]
    Shared,
    Dedicated,
    New,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskPresentation {
    #[serde(default)]
    pub reveal: Option<TaskRevealKind>,
    #[serde(default)]
    pub panel: Option<TaskPanelKind>,
    #[serde(default)]
    pub clear: Option<bool>,
    #[serde(default)]
    pub echo: Option<bool>,
    #[serde(default)]
    pub focus: Option<bool>,
    #[serde(default)]
    pub show_reuse_message: Option<bool>,
    #[serde(default)]
    pub close: Option<bool>,
    #[serde(default)]
    pub group: Option<String>,
}

impl TaskPresentation {
    fn merge_with(&self, overlay: &Self) -> Self {
        Self {
            reveal: overlay.reveal.or(self.reveal),
            panel: overlay.panel.or(self.panel),
            clear: overlay.clear.or(self.clear),
            echo: overlay.echo.or(self.echo),
            focus: overlay.focus.or(self.focus),
            show_reuse_message: overlay.show_reuse_message.or(self.show_reuse_message),
            close: overlay.close.or(self.close),
            group: overlay.group.clone().or_else(|| self.group.clone()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TaskInstancePolicy {
    #[default]
    Prompt,
    TerminateNewest,
    TerminateOldest,
    Warn,
    Silent,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskRunOptions {
    #[serde(default)]
    pub reevaluate_on_rerun: Option<bool>,
    #[serde(default)]
    pub run_on: Option<String>,
    #[serde(default)]
    pub instance_limit: Option<u32>,
    #[serde(default)]
    pub instance_policy: Option<TaskInstancePolicy>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskOsOverride {
    #[serde(default, rename = "type")]
    pub task_type: Option<TaskType>,
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub args: Option<Vec<TaskArg>>,
    #[serde(default)]
    pub options: Option<TaskOptions>,
    #[serde(default)]
    pub problem_matcher: Option<ProblemMatcherField>,
    #[serde(default)]
    pub is_background: Option<bool>,
    #[serde(default)]
    pub presentation: Option<TaskPresentation>,
    #[serde(default)]
    pub run_options: Option<TaskRunOptions>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskDefinition {
    #[serde(default, alias = "taskName")]
    pub label: String,
    #[serde(default, rename = "type")]
    pub task_type: Option<TaskType>,
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub args: Vec<TaskArg>,
    #[serde(default)]
    pub options: Option<TaskOptions>,
    #[serde(default)]
    pub group: Option<TaskGroupSpec>,
    #[serde(default)]
    pub depends_on: Option<DependsOnSpec>,
    #[serde(default)]
    pub depends_order: Option<DependsOrder>,
    #[serde(default)]
    pub problem_matcher: Option<ProblemMatcherField>,
    #[serde(default)]
    pub is_background: Option<bool>,
    #[serde(default)]
    pub presentation: Option<TaskPresentation>,
    #[serde(default)]
    pub run_options: Option<TaskRunOptions>,
    #[serde(default)]
    pub detail: Option<String>,
    #[serde(default)]
    pub windows: Option<Box<TaskOsOverride>>,
    #[serde(default)]
    pub linux: Option<Box<TaskOsOverride>>,
    #[serde(default)]
    pub osx: Option<Box<TaskOsOverride>>,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, Value>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TasksConfigFile {
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default, rename = "type")]
    pub task_type: Option<TaskType>,
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub args: Option<Vec<TaskArg>>,
    #[serde(default)]
    pub options: Option<TaskOptions>,
    #[serde(default)]
    pub problem_matcher: Option<ProblemMatcherField>,
    #[serde(default)]
    pub presentation: Option<TaskPresentation>,
    #[serde(default)]
    pub windows: Option<Box<TaskOsOverride>>,
    #[serde(default)]
    pub linux: Option<Box<TaskOsOverride>>,
    #[serde(default)]
    pub osx: Option<Box<TaskOsOverride>>,
    #[serde(default)]
    pub tasks: Vec<TaskDefinition>,
    #[serde(default)]
    pub inputs: Vec<TaskInputDefinition>,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, Value>,
}

impl TasksConfigFile {
    pub fn find_task(&self, label: &str) -> Option<&TaskDefinition> {
        self.tasks.iter().find(|t| t.label == label)
    }

    pub fn build_tasks(&self) -> Vec<&TaskDefinition> {
        self.tasks
            .iter()
            .filter(|t| {
                t.group
                    .as_ref()
                    .is_some_and(|g| matches!(g.kind(), TaskGroupKind::Build))
            })
            .collect()
    }

    pub fn default_build_task(&self) -> Option<&TaskDefinition> {
        let builds = self.build_tasks();
        builds
            .iter()
            .copied()
            .find(|t| t.group.as_ref().is_some_and(|g| g.is_default()))
            .or_else(|| if builds.len() == 1 { Some(builds[0]) } else { None })
    }

    pub fn test_tasks(&self) -> Vec<&TaskDefinition> {
        self.tasks
            .iter()
            .filter(|t| {
                t.group
                    .as_ref()
                    .is_some_and(|g| matches!(g.kind(), TaskGroupKind::Test))
            })
            .collect()
    }

    pub fn default_test_task(&self) -> Option<&TaskDefinition> {
        let tests = self.test_tasks();
        tests
            .iter()
            .copied()
            .find(|t| t.group.as_ref().is_some_and(|g| g.is_default()))
            .or_else(|| if tests.len() == 1 { Some(tests[0]) } else { None })
    }

    /// Resolves a task for the given target OS (`"windows"`, `"linux"`, `"osx"`/`"macos"`),
    /// applying top-level defaults + OS overrides and expanding VS Code variables.
    pub fn resolve_task_for_os(
        &self,
        task: &TaskDefinition,
        target_os: &str,
        ctx: &TaskVariableContext,
    ) -> TaskDefinition {
        self.resolve_task_for_os_with_inputs(task, target_os, ctx, &ResolvedTaskInputs::default())
    }

    /// Resolves a task for `target_os`, expanding all standard VS Code variables plus resolved
    /// `${input:...}` and `${command:...}` values from `inputs`.
    pub fn resolve_task_for_os_with_inputs(
        &self,
        task: &TaskDefinition,
        target_os: &str,
        ctx: &TaskVariableContext,
        inputs: &ResolvedTaskInputs,
    ) -> TaskDefinition {
        let mut resolved = task.clone();

        // Apply top-level fallbacks if task omitted them
        if resolved.task_type.is_none() {
            resolved.task_type = self.task_type.clone();
        }
        if resolved.command.is_none() {
            resolved.command = self.command.clone();
        }
        if resolved.args.is_empty() {
            if let Some(top_args) = &self.args {
                resolved.args = top_args.clone();
            }
        }
        if let Some(top_opts) = &self.options {
            resolved.options = Some(match &resolved.options {
                Some(task_opts) => top_opts.merge_with(task_opts),
                None => top_opts.clone(),
            });
        }
        if let Some(top_pres) = &self.presentation {
            resolved.presentation = Some(match &resolved.presentation {
                Some(task_pres) => top_pres.merge_with(task_pres),
                None => top_pres.clone(),
            });
        }
        if resolved.problem_matcher.is_none() {
            resolved.problem_matcher = self.problem_matcher.clone();
        }

        // Apply top-level OS override, then task-level OS override
        let pick_override = |win: &Option<Box<TaskOsOverride>>,
                             lin: &Option<Box<TaskOsOverride>>,
                             osx: &Option<Box<TaskOsOverride>>|
         -> Option<TaskOsOverride> {
            match target_os.to_ascii_lowercase().as_str() {
                "windows" => win.as_deref().cloned(),
                "linux" => lin.as_deref().cloned(),
                "osx" | "macos" => osx.as_deref().cloned(),
                _ => None,
            }
        };

        if let Some(ov) = pick_override(&self.windows, &self.linux, &self.osx) {
            apply_os_override(&mut resolved, &ov);
        }
        if let Some(ov) = pick_override(&task.windows, &task.linux, &task.osx) {
            apply_os_override(&mut resolved, &ov);
        }

        // Expand variables
        resolved.command = resolved
            .command
            .as_deref()
            .map(|c| expand_task_variables_with_inputs(c, ctx, inputs));
        resolved.args = resolved
            .args
            .iter()
            .map(|a| a.expand_with_inputs(ctx, inputs))
            .collect();
        if let Some(opts) = &mut resolved.options {
            opts.cwd = opts
                .cwd
                .as_deref()
                .map(|s| expand_task_variables_with_inputs(s, ctx, inputs));
            if let Some(env_map) = &mut opts.env {
                for v in env_map.values_mut() {
                    *v = expand_task_variables_with_inputs(v, ctx, inputs);
                }
            }
            if let Some(shell) = &mut opts.shell {
                shell.executable = shell
                    .executable
                    .as_deref()
                    .map(|s| expand_task_variables_with_inputs(s, ctx, inputs));
                if let Some(sargs) = &mut shell.args {
                    for a in sargs.iter_mut() {
                        *a = expand_task_variables_with_inputs(a, ctx, inputs);
                    }
                }
            }
        }
        if let Some(pm) = &mut resolved.problem_matcher {
            expand_problem_matcher_field_with_inputs(pm, ctx, inputs);
        }

        resolved
    }

    pub fn resolve_task(
        &self,
        task: &TaskDefinition,
        ctx: &TaskVariableContext,
    ) -> TaskDefinition {
        self.resolve_task_for_os(task, current_vscode_os(), ctx)
    }

    pub fn resolve_task_with_inputs(
        &self,
        task: &TaskDefinition,
        ctx: &TaskVariableContext,
        inputs: &ResolvedTaskInputs,
    ) -> TaskDefinition {
        self.resolve_task_for_os_with_inputs(task, current_vscode_os(), ctx, inputs)
    }
}

fn current_vscode_os() -> &'static str {
    if cfg!(target_os = "windows") {
        "windows"
    } else if cfg!(target_os = "macos") {
        "osx"
    } else {
        "linux"
    }
}

fn apply_os_override(task: &mut TaskDefinition, ov: &TaskOsOverride) {
    if let Some(t) = &ov.task_type {
        task.task_type = Some(t.clone());
    }
    if let Some(c) = &ov.command {
        task.command = Some(c.clone());
    }
    if let Some(a) = &ov.args {
        task.args = a.clone();
    }
    if let Some(ov_opts) = &ov.options {
        task.options = Some(match &task.options {
            Some(base) => base.merge_with(ov_opts),
            None => ov_opts.clone(),
        });
    }
    if let Some(pm) = &ov.problem_matcher {
        task.problem_matcher = Some(pm.clone());
    }
    if let Some(bg) = ov.is_background {
        task.is_background = Some(bg);
    }
    if let Some(ov_pres) = &ov.presentation {
        task.presentation = Some(match &task.presentation {
            Some(base) => base.merge_with(ov_pres),
            None => ov_pres.clone(),
        });
    }
    if let Some(ro) = &ov.run_options {
        task.run_options = Some(ro.clone());
    }
}

fn expand_problem_matcher_field_with_inputs(
    field: &mut ProblemMatcherField,
    ctx: &TaskVariableContext,
    inputs: &ResolvedTaskInputs,
) {
    match field {
        ProblemMatcherField::Single(_) => {}
        ProblemMatcherField::Inline(contrib) => {
            expand_problem_matcher_contrib_with_inputs(contrib, ctx, inputs)
        }
        ProblemMatcherField::Multiple(entries) => {
            for e in entries {
                if let ProblemMatcherEntry::Inline(contrib) = e {
                    expand_problem_matcher_contrib_with_inputs(contrib, ctx, inputs);
                }
            }
        }
    }
}

fn expand_problem_matcher_contrib_with_inputs(
    contrib: &mut ProblemMatcherContribution,
    ctx: &TaskVariableContext,
    inputs: &ResolvedTaskInputs,
) {
    if let Some(loc) = &mut contrib.file_location {
        *loc = expand_json_value_variables_with_inputs(loc, ctx, inputs);
    }
}

fn expand_json_value_variables_with_inputs(
    val: &Value,
    ctx: &TaskVariableContext,
    inputs: &ResolvedTaskInputs,
) -> Value {
    match val {
        Value::String(s) => Value::String(expand_task_variables_with_inputs(s, ctx, inputs)),
        Value::Array(arr) => Value::Array(
            arr.iter()
                .map(|v| expand_json_value_variables_with_inputs(v, ctx, inputs))
                .collect(),
        ),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, v)| {
                    (
                        k.clone(),
                        expand_json_value_variables_with_inputs(v, ctx, inputs),
                    )
                })
                .collect(),
        ),
        other => other.clone(),
    }
}

/// Parses JSONC `.vscode/tasks.json` text into a validated `TasksConfigFile`.
pub fn parse_tasks_json(content: &str) -> Result<TasksConfigFile, TaskError> {
    let cleaned = strip_jsonc(content).map_err(|e| TaskError::InvalidJsonc(e.to_string()))?;
    let mut parsed: TasksConfigFile =
        serde_json::from_str(&cleaned).map_err(|e| TaskError::Json(e.to_string()))?;

    if let Some(version) = &parsed.version {
        if version != "2.0.0" {
            return Err(TaskError::InvalidConfiguration(format!(
                "unsupported tasks.json version `{}` (expected `2.0.0`)",
                version
            )));
        }
    }

    let mut seen_labels = HashSet::new();
    for task in &mut parsed.tasks {
        if task.label.trim().is_empty() {
            if let Some(cmd) = task.command.as_deref().filter(|c| !c.trim().is_empty()) {
                task.label = cmd.to_string();
            } else if let Some(script) = task
                .extra
                .get("script")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
            {
                let prefix = task
                    .task_type
                    .as_ref()
                    .map(TaskType::as_str)
                    .unwrap_or("npm");
                task.label = format!("{prefix}: {script}");
            } else if let Some(target) = task
                .extra
                .get("task")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
            {
                let prefix = task
                    .task_type
                    .as_ref()
                    .map(TaskType::as_str)
                    .unwrap_or("task");
                task.label = format!("{prefix}: {target}");
            } else if let Some(tsconfig) = task
                .extra
                .get("tsconfig")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
            {
                let mode = task
                    .extra
                    .get("option")
                    .and_then(Value::as_str)
                    .unwrap_or("build");
                task.label = format!("tsc: {mode} - {tsconfig}");
            } else {
                return Err(TaskError::InvalidConfiguration(
                    "task entry missing non-empty `label` and `command`".to_string(),
                ));
            }
        }
        if !seen_labels.insert(task.label.clone()) {
            return Err(TaskError::InvalidConfiguration(format!(
                "duplicate task label `{}`",
                task.label
            )));
        }
    }

    Ok(parsed)
}

/// Loads and parses `<workspace_root>/.vscode/tasks.json`.
pub fn load_tasks_json(workspace_root: &Path) -> Result<TasksConfigFile, TaskError> {
    let path = workspace_root.join(".vscode").join("tasks.json");
    let content = std::fs::read_to_string(path).map_err(|e| TaskError::Io(e.to_string()))?;
    parse_tasks_json(&content)
}

/// Generates a default `.vscode/tasks.json` template (standard or default build task).
pub fn default_tasks_json_template(default_build: bool) -> String {
    if default_build {
        r#"{
    // See https://go.microsoft.com/fwlink/?LinkId=733558
    // for the documentation about the tasks.json format
    "version": "2.0.0",
    "tasks": [
        {
            "label": "build",
            "type": "shell",
            "command": "echo Building ${workspaceFolderBasename}...",
            "group": {
                "kind": "build",
                "isDefault": true
            },
            "problemMatcher": []
        }
    ]
}
"#
        .to_string()
    } else {
        r#"{
    // See https://go.microsoft.com/fwlink/?LinkId=733558
    // for the documentation about the tasks.json format
    "version": "2.0.0",
    "tasks": [
        {
            "label": "echo",
            "type": "shell",
            "command": "echo Hello",
            "problemMatcher": []
        }
    ]
}
"#
        .to_string()
    }
}

/// Context for VS Code task variable expansion.
#[derive(Clone, Default)]
pub struct TaskVariableContext {
    pub workspace_folder: PathBuf,
    pub active_file: Option<PathBuf>,
    pub line_number: Option<usize>,
    pub selected_text: Option<String>,
    pub cwd: Option<PathBuf>,
    pub env_overrides: HashMap<String, String>,
    pub config: Option<ConfigurationService>,
}

impl std::fmt::Debug for TaskVariableContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TaskVariableContext")
            .field("workspace_folder", &self.workspace_folder)
            .field("active_file", &self.active_file)
            .field("line_number", &self.line_number)
            .field("selected_text", &self.selected_text)
            .field("cwd", &self.cwd)
            .field("env_overrides", &self.env_overrides)
            .field("config", &self.config.as_ref().map(|_| "<ConfigurationService>"))
            .finish()
    }
}

impl TaskVariableContext {
    pub fn new(workspace_folder: impl Into<PathBuf>) -> Self {
        Self {
            workspace_folder: workspace_folder.into(),
            ..Self::default()
        }
    }

    pub fn with_active_file(mut self, file: impl Into<PathBuf>) -> Self {
        self.active_file = Some(file.into());
        self
    }

    pub fn with_line_number(mut self, line_1based: usize) -> Self {
        self.line_number = Some(line_1based);
        self
    }

    pub fn with_selected_text(mut self, text: impl Into<String>) -> Self {
        self.selected_text = Some(text.into());
        self
    }

    pub fn with_cwd(mut self, cwd: impl Into<PathBuf>) -> Self {
        self.cwd = Some(cwd.into());
        self
    }

    pub fn with_env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env_overrides.insert(key.into(), value.into());
        self
    }

    pub fn with_config(mut self, config: ConfigurationService) -> Self {
        self.config = Some(config);
        self
    }
}

/// Expands VS Code task variables (`${workspaceFolder}`, `${file}`, `${relativeFile}`,
/// `${relativeFileDirname}`, `${fileWorkspaceFolder}`, `${lineNumber}`, `${selectedText}`,
/// `${cwd}`, `${pathSeparator}`, `${/}`, `${env:NAME}`, `${config:key}`).
/// Escaped `$${...}` and `\${...}` unescape to `${...}`; unknown variables are preserved.
pub fn expand_task_variables(input: &str, ctx: &TaskVariableContext) -> String {
    let empty = ResolvedTaskInputs::default();
    expand_task_variables_with_inputs(input, ctx, &empty)
}

/// Expands all standard VS Code task variables plus resolved `${input:id}` and `${command:id}`
/// entries supplied in `inputs`.
pub fn expand_task_variables_with_inputs(
    input: &str,
    ctx: &TaskVariableContext,
    inputs: &ResolvedTaskInputs,
) -> String {
    substitute_variables_with(input, |var_name| {
        if let Some(id) = var_name.strip_prefix("input:") {
            return inputs.input_values.get(id).cloned();
        }
        if let Some(cmd_id) = var_name.strip_prefix("command:") {
            return inputs.command_values.get(cmd_id).cloned();
        }
        resolve_task_variable(var_name, ctx)
    })
}

fn resolve_task_variable(name: &str, ctx: &TaskVariableContext) -> Option<String> {
    match name {
        "workspaceFolder" => Some(ctx.workspace_folder.to_string_lossy().into_owned()),
        "workspaceFolderBasename" => Some(
            ctx.workspace_folder
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
        ),
        "file" => Some(
            ctx.active_file
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default(),
        ),
        "fileBasename" => Some(
            ctx.active_file
                .as_ref()
                .and_then(|p| p.file_name())
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
        ),
        "fileBasenameNoExtension" => Some(
            ctx.active_file
                .as_ref()
                .and_then(|p| p.file_stem())
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
        ),
        "fileDirname" => Some(
            ctx.active_file
                .as_ref()
                .and_then(|p| p.parent())
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
        ),
        "fileExtname" => Some(
            ctx.active_file
                .as_ref()
                .and_then(|p| p.extension())
                .map(|e| format!(".{}", e.to_string_lossy()))
                .unwrap_or_default(),
        ),
        "relativeFile" => {
            let Some(file) = ctx.active_file.as_ref() else {
                return Some(String::new());
            };
            if let Some(rel) = rustcode_platform::path_strip_prefix(file, &ctx.workspace_folder) {
                Some(rel.to_string_lossy().into_owned())
            } else if let Ok(rel) = file.strip_prefix(&ctx.workspace_folder) {
                Some(rel.to_string_lossy().into_owned())
            } else {
                Some(file.to_string_lossy().into_owned())
            }
        }
        "fileWorkspaceFolder" => Some(ctx.workspace_folder.to_string_lossy().into_owned()),
        "relativeFileDirname" => {
            let Some(file) = ctx.active_file.as_ref() else {
                return Some(String::new());
            };
            let rel = rustcode_platform::path_strip_prefix(file, &ctx.workspace_folder)
                .or_else(|| file.strip_prefix(&ctx.workspace_folder).ok().map(Path::to_path_buf))
                .unwrap_or_else(|| file.clone());
            Some(
                rel.parent()
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_default(),
            )
        }
        "lineNumber" => Some(
            ctx.line_number
                .map(|l| l.max(1).to_string())
                .unwrap_or_default(),
        ),
        "selectedText" => Some(ctx.selected_text.clone().unwrap_or_default()),
        "cwd" => Some(
            ctx.cwd
                .as_ref()
                .unwrap_or(&ctx.workspace_folder)
                .to_string_lossy()
                .into_owned(),
        ),
        "pathSeparator" | "/" => Some(std::path::MAIN_SEPARATOR_STR.to_string()),
        _ if name.starts_with("env:") => {
            let env_key = &name[4..];
            let val = ctx
                .env_overrides
                .get(env_key)
                .cloned()
                .or_else(|| std::env::var(env_key).ok())
                .unwrap_or_default();
            Some(val)
        }
        _ if name.starts_with("config:") => {
            let cfg_key = &name[7..];
            let cfg = ctx.config.as_ref()?;
            let val = cfg.get_value(cfg_key)?;
            Some(match val {
                Value::String(s) => s,
                Value::Bool(b) => b.to_string(),
                Value::Number(n) => n.to_string(),
                Value::Null => String::new(),
                other => other.to_string(),
            })
        }
        _ => None,
    }
}

/// Builds the full transitive `dependsOn` DAG (including wave groups, deduplication,
/// `dependsOrder`, pure compound flags, and explicit cycle detection).
pub fn resolve_dependency_dag(
    config: &TasksConfigFile,
    root_label: &str,
) -> Result<ResolvedTaskDag, TaskError> {
    let specs: Vec<DagTaskSpec> = config
        .tasks
        .iter()
        .map(|t| DagTaskSpec {
            label: t.label.clone(),
            depends_on: t
                .depends_on
                .as_ref()
                .map(|d| d.labels().into_iter().map(ToString::to_string).collect())
                .unwrap_or_default(),
            depends_order: match t.depends_order.unwrap_or_default() {
                DependsOrder::Parallel => DagDependsOrder::Parallel,
                DependsOrder::Sequence => DagDependsOrder::Sequence,
            },
            is_compound: is_pure_compound_task(t) && config.command.is_none(),
        })
        .collect();
    resolve_task_dag(&specs, root_label).map_err(|err| match err {
        DagError::UnknownTask(l) => TaskError::UnknownTask(l),
        DagError::Cycle(c) => TaskError::DependencyCycle(c),
    })
}

/// Validates the dependency graph for cycles and missing tasks, and returns a topological
/// execution order of task labels (dependencies before dependents).
pub fn resolve_dependency_order(
    config: &TasksConfigFile,
    root_label: &str,
) -> Result<Vec<String>, TaskError> {
    Ok(resolve_dependency_dag(config, root_label)?.topological_order)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskRunStatus {
    Running,
    BackgroundActive,
    BackgroundReady,
    Succeeded,
    Failed,
    Terminated,
}

impl TaskRunStatus {
    pub fn is_finished(&self) -> bool {
        matches!(self, Self::Succeeded | Self::Failed | Self::Terminated)
    }

    pub fn is_active(&self) -> bool {
        matches!(
            self,
            Self::Running | Self::BackgroundActive | Self::BackgroundReady
        )
    }
}

#[derive(Debug, Clone)]
pub enum TaskOutputEvent {
    TaskStarted {
        exec_id: String,
        label: String,
        channel_id: String,
        channel_name: String,
        clear: bool,
        reveal: TaskRevealKind,
        focus: bool,
        echo_line: Option<String>,
    },
    OutputChunk {
        exec_id: String,
        channel_id: String,
        text: String,
    },
    TaskEnded {
        exec_id: String,
        label: String,
        channel_id: String,
        status: TaskRunStatus,
        exit_code: Option<i32>,
    },
}

#[derive(Debug, Clone)]
pub struct TaskExecutionSnapshot {
    pub exec_id: String,
    pub label: String,
    pub channel_id: String,
    pub terminal_id: Option<String>,
    pub status: TaskRunStatus,
    pub process_id: Option<u32>,
    pub exit_code: Option<i32>,
    pub output: String,
    pub is_background: bool,
    pub is_compound: bool,
    pub background_active: bool,
    pub background_ready: bool,
    pub problem_count: usize,
}

struct CompiledBackgroundWatcher {
    owner_hint: Option<String>,
    begins: Option<Regex>,
    ends: Option<Regex>,
}

struct LiveBuffers {
    chunks: Vec<String>,
}

struct RunningTaskExecution {
    exec_id: String,
    label: String,
    channel_id: String,
    terminal_id: Option<String>,
    presentation: ResolvedTaskPresentation,
    _resolved: TaskDefinition,
    status: TaskRunStatus,
    process_id: Option<u32>,
    exit_code: Option<i32>,
    output: String,
    background_buffer: String,
    partial_line_scan_offset: usize,
    is_background: bool,
    is_compound: bool,
    background_active: bool,
    background_ready: bool,
    problem_count: usize,
    matcher_entries: Vec<ProblemMatcherContribution>,
    bg_watchers: Vec<CompiledBackgroundWatcher>,
    workspace_root: Option<PathBuf>,
    live_buffers: Arc<Mutex<LiveBuffers>>,
    child: Option<Child>,
    reader_handles: Vec<std::thread::JoinHandle<()>>,
    terminal_session: Option<Box<dyn TaskTerminalSession>>,
}

impl RunningTaskExecution {
    fn snapshot(&self) -> TaskExecutionSnapshot {
        TaskExecutionSnapshot {
            exec_id: self.exec_id.clone(),
            label: self.label.clone(),
            channel_id: self.channel_id.clone(),
            terminal_id: self.terminal_id.clone(),
            status: self.status,
            process_id: self.process_id,
            exit_code: self.exit_code,
            output: self.output.clone(),
            is_background: self.is_background,
            is_compound: self.is_compound,
            background_active: self.background_active,
            background_ready: self.background_ready,
            problem_count: self.problem_count,
        }
    }
}

#[derive(Debug, Clone)]
struct DagExecutionNodeState {
    started: bool,
    ready: bool,
    failed: bool,
    is_compound: bool,
    exec_id: Option<String>,
}

struct TaskGraphRun {
    run_id: String,
    root_label: String,
    topo_order: Vec<String>,
    prereqs: HashMap<String, Vec<String>>,
    states: HashMap<String, DagExecutionNodeState>,
    ctx: TaskVariableContext,
    is_rerun: bool,
    finished: bool,
    failed: bool,
}

pub struct TaskRunner {
    pub config: Option<TasksConfigFile>,
    pub workspace_root: Option<PathBuf>,
    pub configured_shell: Option<String>,
    pub problem_matchers: ProblemMatcherRegistry,
    pub diagnostics: Arc<DiagnosticCollectionManager>,
    pub contributed_task_definitions: Vec<TaskDefinitionContribution>,
    pub env_var_manager: Option<Arc<ExtHostEnvVarManager>>,
    pub workspace_scope: Option<String>,
    pub execution_target: TaskExecutionTarget,
    pub default_terminal_rows: u16,
    pub default_terminal_cols: u16,
    terminal_launcher: Option<Box<dyn TaskTerminalLauncher>>,
    terminal_pool: TaskTerminalPool,
    input_resolver: Option<Arc<dyn TaskInputResolver>>,
    preset_inputs: HashMap<String, String>,
    preset_commands: HashMap<String, String>,
    last_resolved_inputs: HashMap<String, ResolvedTaskInputs>,
    executions: HashMap<String, RunningTaskExecution>,
    execution_order: Vec<String>,
    graph_runs: Vec<TaskGraphRun>,
    pending_events: Vec<TaskOutputEvent>,
    pending_terminal_events: Vec<TaskTerminalEvent>,
    diagnostics_dirty: bool,
    pub last_run_label: Option<String>,
    next_exec_seq: u64,
    next_run_seq: u64,
}

impl Default for TaskRunner {
    fn default() -> Self {
        Self::new(
            ProblemMatcherRegistry::new(),
            Arc::new(DiagnosticCollectionManager::new()),
        )
    }
}

impl TaskRunner {
    pub fn new(
        problem_matchers: ProblemMatcherRegistry,
        diagnostics: Arc<DiagnosticCollectionManager>,
    ) -> Self {
        Self {
            config: None,
            workspace_root: None,
            configured_shell: None,
            problem_matchers,
            diagnostics,
            contributed_task_definitions: Vec::new(),
            env_var_manager: None,
            workspace_scope: None,
            execution_target: TaskExecutionTarget::PipedHeadless,
            default_terminal_rows: DEFAULT_TERMINAL_ROWS,
            default_terminal_cols: DEFAULT_TERMINAL_COLS,
            terminal_launcher: None,
            terminal_pool: TaskTerminalPool::default(),
            input_resolver: None,
            preset_inputs: HashMap::new(),
            preset_commands: HashMap::new(),
            last_resolved_inputs: HashMap::new(),
            executions: HashMap::new(),
            execution_order: Vec::new(),
            graph_runs: Vec::new(),
            pending_events: Vec::new(),
            pending_terminal_events: Vec::new(),
            diagnostics_dirty: false,
            last_run_label: None,
            next_exec_seq: 0,
            next_run_seq: 0,
        }
    }

    /// Creates a `TaskRunner` configured to execute tasks inside real OS PTY sessions via
    /// [`PtyTaskTerminalLauncher`].
    pub fn with_pty_launcher(
        problem_matchers: ProblemMatcherRegistry,
        diagnostics: Arc<DiagnosticCollectionManager>,
    ) -> Self {
        let mut runner = Self::new(problem_matchers, diagnostics);
        runner.use_pty_terminal_launcher();
        runner
    }

    /// Attaches a [`TaskTerminalLauncher`] (e.g. wired to `TerminalPanelView`, `PtyTaskTerminalLauncher`,
    /// or `HeadlessTaskTerminalLauncher`) and switches execution target to [`TaskExecutionTarget::Terminal`].
    pub fn set_terminal_launcher(&mut self, launcher: Box<dyn TaskTerminalLauncher>) {
        self.terminal_launcher = Some(launcher);
        self.execution_target = TaskExecutionTarget::Terminal;
    }

    /// Enables real OS PTY execution using [`PtyTaskTerminalLauncher`].
    pub fn use_pty_terminal_launcher(&mut self) {
        self.set_terminal_launcher(Box::new(PtyTaskTerminalLauncher::new()));
    }

    /// Explicitly switches to the non-TTY piped subprocess fallback (intended for headless CI tests).
    pub fn use_piped_headless_fallback(&mut self) {
        self.terminal_launcher = None;
        self.execution_target = TaskExecutionTarget::PipedHeadless;
    }

    /// Attaches an interactive [`TaskInputResolver`] for `promptString`, `pickString`,
    /// `command` inputs, and `${command:...}` variable expansion.
    pub fn set_input_resolver(&mut self, resolver: Arc<dyn TaskInputResolver>) {
        self.input_resolver = Some(resolver);
    }

    /// Pre-populates a resolved `${input:<id>}` override value (useful for headless/scripted runs).
    pub fn set_preset_input(&mut self, id: impl Into<String>, value: impl Into<String>) {
        self.preset_inputs.insert(id.into(), value.into());
    }

    /// Pre-populates a resolved `${command:<id>}` override value.
    pub fn set_preset_command_value(
        &mut self,
        command_id: impl Into<String>,
        value: impl Into<String>,
    ) {
        self.preset_commands
            .insert(command_id.into(), value.into());
    }

    /// Drains pending terminal-backed task lifecycle & ANSI stream events for `TerminalPanelView`.
    pub fn take_terminal_events(&mut self) -> Vec<TaskTerminalEvent> {
        std::mem::take(&mut self.pending_terminal_events)
    }

    /// Forwards interactive stdin bytes directly into a running terminal-backed task's PTY.
    pub fn send_input(&mut self, exec_id: &str, data: &[u8]) -> Result<(), TaskError> {
        let exec = self
            .executions
            .get_mut(exec_id)
            .ok_or_else(|| TaskError::UnknownTask(exec_id.to_string()))?;
        if exec.status.is_finished() {
            return Err(TaskError::InvalidConfiguration(format!(
                "task execution '{exec_id}' has already finished"
            )));
        }
        let session = exec.terminal_session.as_mut().ok_or_else(|| {
            TaskError::InvalidConfiguration(format!(
                "task execution '{exec_id}' is not attached to an interactive terminal"
            ))
        })?;
        session
            .write_input(data)
            .map_err(TaskError::Io)
    }

    /// Sends an interrupt (`Ctrl+C` / `SIGINT`) signal to a running terminal-backed task.
    pub fn send_interrupt(&mut self, exec_id: &str) -> Result<(), TaskError> {
        let exec = self
            .executions
            .get_mut(exec_id)
            .ok_or_else(|| TaskError::UnknownTask(exec_id.to_string()))?;
        if let Some(session) = exec.terminal_session.as_mut() {
            session
                .send_signal(TerminalSignal::Interrupt)
                .map_err(TaskError::Io)
        } else {
            self.terminate_execution(exec_id)
        }
    }

    /// Resizes the PTY backing a running terminal-backed task.
    pub fn resize_execution(
        &mut self,
        exec_id: &str,
        rows: u16,
        cols: u16,
    ) -> Result<(), TaskError> {
        let exec = self
            .executions
            .get_mut(exec_id)
            .ok_or_else(|| TaskError::UnknownTask(exec_id.to_string()))?;
        if let Some(session) = exec.terminal_session.as_mut() {
            session
                .resize(rows.max(1), cols.max(1))
                .map_err(TaskError::Io)?;
        }
        Ok(())
    }

    /// Runs all built-in auto-detected task providers (`npm`, `cargo`, `tsc`, `gulp`, `grunt`, `jake`)
    /// against the loaded `workspace_root`.
    pub fn detect_tasks(&self) -> Vec<DetectedTask> {
        let Some(root) = self.workspace_root.as_deref() else {
            return Vec::new();
        };
        detect_workspace_tasks(root)
    }

    /// Lists configured `tasks.json` tasks merged with auto-detected workspace tasks
    /// (explicit `tasks.json` definitions take precedence on matching label).
    pub fn list_all_tasks(&self) -> Vec<TaskDefinition> {
        let mut out = self.list_tasks();
        let existing: HashSet<String> = out.iter().map(|t| t.label.clone()).collect();
        for detected in self.detect_tasks() {
            if !existing.contains(&detected.definition.label) {
                out.push(detected.definition);
            }
        }
        out
    }

    /// Returns all tasks declaring `"runOptions": { "runOn": "folderOpen" }`.
    pub fn folder_open_tasks(&self) -> Vec<TaskDefinition> {
        self.config
            .as_ref()
            .map(|cfg| {
                cfg.tasks
                    .iter()
                    .filter(|t| {
                        t.run_options
                            .as_ref()
                            .and_then(|r| r.run_on.as_deref())
                            .is_some_and(|v| v.eq_ignore_ascii_case("folderOpen"))
                    })
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Automatically starts every task configured with `"runOptions": { "runOn": "folderOpen" }`.
    pub fn run_folder_open_tasks(
        &mut self,
        ctx: &TaskVariableContext,
    ) -> Vec<Result<(String, Vec<String>), TaskError>> {
        let labels: Vec<String> = self
            .folder_open_tasks()
            .into_iter()
            .map(|t| t.label)
            .collect();
        labels
            .into_iter()
            .map(|label| self.start_task(&label, ctx))
            .collect()
    }

    /// Returns the execution snapshot for a given `terminal_id`, if any active or most-recent task ran in it.
    pub fn execution_for_terminal(&self, terminal_id: &str) -> Option<TaskExecutionSnapshot> {
        self.execution_order
            .iter()
            .rev()
            .filter_map(|id| self.executions.get(id))
            .find(|e| e.terminal_id.as_deref() == Some(terminal_id))
            .map(RunningTaskExecution::snapshot)
    }

    pub fn set_diagnostics_manager(&mut self, diagnostics: Arc<DiagnosticCollectionManager>) {
        self.diagnostics = diagnostics;
    }

    pub fn set_env_var_manager(&mut self, mgr: Option<Arc<ExtHostEnvVarManager>>) {
        self.env_var_manager = mgr;
    }

    pub fn set_workspace_scope(&mut self, scope: Option<String>) {
        self.workspace_scope = scope;
    }

    pub fn register_contributed_task_definitions(&mut self, defs: &[TaskDefinitionContribution]) {
        for def in defs {
            if let Some(existing) = self
                .contributed_task_definitions
                .iter_mut()
                .find(|d| d.task_type == def.task_type)
            {
                *existing = def.clone();
            } else {
                self.contributed_task_definitions.push(def.clone());
            }
        }
    }

    /// Spawn a real shell/process execution for an extension-provided `ExtTaskExecutionState`
    /// (invoked via `vscode.tasks.executeTask`), returning the local `exec_id`.
    pub fn start_ext_task(
        &mut self,
        ext_task: &ExtTaskExecutionState,
        ctx: &TaskVariableContext,
    ) -> Result<String, TaskError> {
        let spec = ext_task.execution_spec();
        let Some(cmd_str) = spec.command.filter(|s| !s.trim().is_empty()) else {
            return Err(TaskError::InvalidConfiguration(format!(
                "extension task '{}' has no shell/process command",
                ext_task.name
            )));
        };
        let is_process = spec.kind.eq_ignore_ascii_case("process");
        let problem_matcher = if spec.problem_matchers.is_empty() {
            None
        } else {
            Some(ProblemMatcherField::Multiple(
                spec.problem_matchers
                    .into_iter()
                    .map(ProblemMatcherEntry::Name)
                    .collect(),
            ))
        };
        let pres = TaskPresentation {
            reveal: spec.presentation.reveal.as_deref().and_then(|s| {
                match s.to_ascii_lowercase().as_str() {
                    "always" => Some(TaskRevealKind::Always),
                    "silent" => Some(TaskRevealKind::Silent),
                    "never" => Some(TaskRevealKind::Never),
                    _ => None,
                }
            }),
            panel: spec.presentation.panel.as_deref().and_then(|s| {
                match s.to_ascii_lowercase().as_str() {
                    "shared" => Some(TaskPanelKind::Shared),
                    "dedicated" => Some(TaskPanelKind::Dedicated),
                    "new" => Some(TaskPanelKind::New),
                    _ => None,
                }
            }),
            clear: spec.presentation.clear,
            echo: spec.presentation.echo,
            focus: spec.presentation.focus,
            close: spec.presentation.close,
            show_reuse_message: spec.presentation.show_reuse_message,
            group: spec.presentation.group,
        };
        let env = if spec.env.is_empty() {
            None
        } else {
            Some(spec.env)
        };
        let def = TaskDefinition {
            label: ext_task.name.clone(),
            task_type: Some(if is_process {
                TaskType::Process
            } else {
                TaskType::Shell
            }),
            command: Some(cmd_str),
            args: spec.args.into_iter().map(TaskArg::String).collect(),
            group: None,
            presentation: Some(pres),
            problem_matcher,
            is_background: Some(spec.is_background),
            depends_on: None,
            depends_order: None,
            options: Some(TaskOptions {
                cwd: spec.cwd,
                env,
                shell: None,
            }),
            run_options: None,
            detail: spec.detail,
            windows: None,
            osx: None,
            linux: None,
            extra: serde_json::Map::new(),
        };
        let temp_cfg = TasksConfigFile {
            version: Some("2.0.0".to_string()),
            tasks: vec![def],
            ..TasksConfigFile::default()
        };
        self.spawn_single_task(&temp_cfg, &ext_task.name, ctx, false)
    }

    pub fn load_workspace(&mut self, workspace_root: &Path) -> Result<bool, TaskError> {
        self.workspace_root = Some(workspace_root.to_path_buf());
        let path = workspace_root.join(".vscode").join("tasks.json");
        if !path.is_file() {
            self.config = None;
            return Ok(false);
        }
        let parsed = load_tasks_json(workspace_root)?;
        self.config = Some(parsed);
        Ok(true)
    }

    pub fn set_tasks_config(&mut self, config: TasksConfigFile, workspace_root: Option<PathBuf>) {
        if let Some(root) = workspace_root {
            self.workspace_root = Some(root);
        }
        self.config = Some(config);
    }

    pub fn list_tasks(&self) -> Vec<TaskDefinition> {
        self.config
            .as_ref()
            .map(|c| c.tasks.clone())
            .unwrap_or_default()
    }

    pub fn take_pending_events(&mut self) -> Vec<TaskOutputEvent> {
        std::mem::take(&mut self.pending_events)
    }

    pub fn take_diagnostics_dirty(&mut self) -> bool {
        let dirty = self.diagnostics_dirty;
        self.diagnostics_dirty = false;
        dirty
    }

    pub fn running_task_count(&self) -> usize {
        self.executions
            .values()
            .filter(|e| e.status.is_active())
            .count()
    }

    pub fn active_executions(&self) -> Vec<TaskExecutionSnapshot> {
        self.execution_order
            .iter()
            .filter_map(|id| self.executions.get(id))
            .filter(|e| e.status.is_active())
            .map(RunningTaskExecution::snapshot)
            .collect()
    }

    pub fn execution_snapshot(&self, exec_id: &str) -> Option<TaskExecutionSnapshot> {
        self.executions.get(exec_id).map(RunningTaskExecution::snapshot)
    }

    pub fn latest_execution_for_label(&self, label: &str) -> Option<TaskExecutionSnapshot> {
        self.execution_order
            .iter()
            .rev()
            .filter_map(|id| self.executions.get(id))
            .find(|e| e.label == label)
            .map(RunningTaskExecution::snapshot)
    }

    /// Starts a task by label, resolving its transitive `dependsOn` DAG (deduplicating diamonds,
    /// honoring `dependsOrder`, supporting pure compound tasks, and rejecting cycles).
    /// Returns `(run_id, initial_started_exec_ids)`.
    pub fn start_task(
        &mut self,
        label: &str,
        ctx: &TaskVariableContext,
    ) -> Result<(String, Vec<String>), TaskError> {
        self.start_task_internal(label, ctx, false)
    }

    /// Starts an auto-detected or ad-hoc `TaskDefinition` directly without requiring it in `tasks.json`.
    pub fn start_task_definition(
        &mut self,
        def: TaskDefinition,
        ctx: &TaskVariableContext,
    ) -> Result<String, TaskError> {
        let label = def.label.clone();
        let temp_cfg = TasksConfigFile {
            version: Some("2.0.0".to_string()),
            tasks: vec![def],
            inputs: self
                .config
                .as_ref()
                .map(|c| c.inputs.clone())
                .unwrap_or_default(),
            ..TasksConfigFile::default()
        };
        self.last_run_label = Some(label.clone());
        self.spawn_single_task(&temp_cfg, &label, ctx, false)
    }

    fn start_task_internal(
        &mut self,
        label: &str,
        ctx: &TaskVariableContext,
        is_rerun: bool,
    ) -> Result<(String, Vec<String>), TaskError> {
        let cfg = self
            .config
            .as_ref()
            .ok_or_else(|| TaskError::InvalidConfiguration("no tasks.json loaded".to_string()))?
            .clone();

        // Validate full transitive DAG + cycles before spawning anything.
        let dag = resolve_dependency_dag(&cfg, label)?;
        let prereqs = engine::compute_effective_prerequisites(&dag);
        let mut states = HashMap::with_capacity(dag.nodes.len());
        for (lbl, node) in &dag.nodes {
            states.insert(
                lbl.clone(),
                DagExecutionNodeState {
                    started: false,
                    ready: false,
                    failed: false,
                    is_compound: node.is_compound,
                    exec_id: None,
                },
            );
        }

        self.next_run_seq += 1;
        let run_id = format!("task_run_{}", self.next_run_seq);
        self.last_run_label = Some(label.to_string());

        let mut graph = TaskGraphRun {
            run_id: run_id.clone(),
            root_label: label.to_string(),
            topo_order: dag.topological_order,
            prereqs,
            states,
            ctx: ctx.clone(),
            is_rerun,
            finished: false,
            failed: false,
        };

        let started = self.advance_graph_run(&cfg, &mut graph)?;
        if !graph.finished {
            self.graph_runs.push(graph);
        }
        Ok((run_id, started))
    }

    /// Re-runs the most recently started task label, honoring `runOptions.reevaluateOnRerun`.
    pub fn rerun_last(&mut self, ctx: &TaskVariableContext) -> Result<(String, Vec<String>), TaskError> {
        let label = self
            .last_run_label
            .clone()
            .ok_or_else(|| TaskError::UnknownTask("no previously run task".to_string()))?;
        self.start_task_internal(&label, ctx, true)
    }

    /// Terminates a running task execution and cancels any dependent graph run waiting on it.
    pub fn terminate_execution(&mut self, exec_id: &str) -> Result<(), TaskError> {
        let (released_tid, label, channel_id, exit_code) = {
            let Some(exec) = self.executions.get_mut(exec_id) else {
                return Err(TaskError::UnknownTask(exec_id.to_string()));
            };
            if exec.status.is_finished() {
                return Ok(());
            }
            if let Some(mut session) = exec.terminal_session.take() {
                let tail = session.read_output();
                if !tail.is_empty() {
                    let text = String::from_utf8_lossy(&tail).into_owned();
                    exec.output.push_str(&text);
                }
                session.close();
            }
            terminate_child(&mut exec.child, exec.process_id);
            for handle in exec.reader_handles.drain(..) {
                let _ = handle.join();
            }
            drain_live_buffers(exec);
            exec.status = TaskRunStatus::Terminated;
            exec.background_active = false;
            (
                exec.terminal_id.clone(),
                exec.label.clone(),
                exec.channel_id.clone(),
                exec.exit_code,
            )
        };

        if let Some(tid) = released_tid {
            self.terminal_pool.release(&tid, false);
            self.pending_terminal_events
                .push(TaskTerminalEvent::TerminalExited {
                    exec_id: exec_id.to_string(),
                    terminal_id: tid,
                    label: label.clone(),
                    status: TaskRunStatus::Terminated,
                    exit_code,
                    reuse_message: None,
                    should_close: false,
                });
        }

        self.pending_events.push(TaskOutputEvent::TaskEnded {
            exec_id: exec_id.to_string(),
            label,
            channel_id,
            status: TaskRunStatus::Terminated,
            exit_code,
        });

        for run in &mut self.graph_runs {
            if run
                .states
                .values()
                .any(|n| n.exec_id.as_deref() == Some(exec_id))
            {
                run.failed = true;
                run.finished = true;
            }
        }
        Ok(())
    }

    pub fn terminate_all(&mut self) {
        let active_ids: Vec<String> = self
            .executions
            .iter()
            .filter(|(_, e)| e.status.is_active())
            .map(|(id, _)| id.clone())
            .collect();
        for id in active_ids {
            let _ = self.terminate_execution(&id);
        }
    }

    /// Terminates an execution (if still running) and restarts its task label,
    /// honoring `runOptions.reevaluateOnRerun`.
    pub fn restart_execution(
        &mut self,
        exec_id: &str,
        ctx: &TaskVariableContext,
    ) -> Result<(String, Vec<String>), TaskError> {
        let label = self
            .executions
            .get(exec_id)
            .map(|e| e.label.clone())
            .ok_or_else(|| TaskError::UnknownTask(exec_id.to_string()))?;
        let _ = self.terminate_execution(exec_id);
        self.start_task_internal(&label, ctx, true)
    }

    /// Polls all active task processes & terminal sessions, drains stdout/stderr/PTY chunks,
    /// evaluates background patterns & problem matchers, handles presentation reuse/close,
    /// and advances `dependsOn` DAGs.
    pub fn poll(&mut self) -> bool {
        let mut any_change = false;
        let ids: Vec<String> = self.execution_order.clone();
        let mut newly_ready_or_failed = false;

        for id in ids {
            let mut terminal_exit_info: Option<(String, String, ResolvedTaskPresentation, TaskRunStatus, Option<i32>, usize)> = None;
            {
                let Some(exec) = self.executions.get_mut(&id) else {
                    continue;
                };
                if exec.status.is_finished() {
                    continue;
                }

                // 1. Terminal-backed execution path (real PTY / HeadlessTaskTerminalLauncher)
                if exec.terminal_session.is_some() {
                    let bytes = exec
                        .terminal_session
                        .as_mut()
                        .map(|s| s.read_output())
                        .unwrap_or_default();
                    if !bytes.is_empty() {
                        let new_text = String::from_utf8_lossy(&bytes).into_owned();
                        exec.output.push_str(&new_text);
                        any_change = true;
                        if let Some(tid) = &exec.terminal_id {
                            self.pending_terminal_events
                                .push(TaskTerminalEvent::TerminalOutput {
                                    exec_id: exec.exec_id.clone(),
                                    terminal_id: tid.clone(),
                                    data: new_text.clone(),
                                });
                        }
                        self.pending_events.push(TaskOutputEvent::OutputChunk {
                            exec_id: exec.exec_id.clone(),
                            channel_id: exec.channel_id.clone(),
                            text: new_text,
                        });
                        if exec.is_background && !exec.bg_watchers.is_empty() {
                            let prev_ready = exec.background_ready;
                            if process_background_lines(
                                exec,
                                &self.problem_matchers,
                                &self.diagnostics,
                            ) {
                                self.diagnostics_dirty = true;
                            }
                            if !prev_ready && exec.background_ready {
                                newly_ready_or_failed = true;
                            }
                        }
                    }

                    let exited_code = exec
                        .terminal_session
                        .as_mut()
                        .and_then(|s| s.try_wait());
                    if let Some(code) = exited_code {
                        if let Some(mut session) = exec.terminal_session.take() {
                            let tail = session.read_output();
                            if !tail.is_empty() {
                                let tail_text = String::from_utf8_lossy(&tail).into_owned();
                                exec.output.push_str(&tail_text);
                                if let Some(tid) = &exec.terminal_id {
                                    self.pending_terminal_events.push(
                                        TaskTerminalEvent::TerminalOutput {
                                            exec_id: exec.exec_id.clone(),
                                            terminal_id: tid.clone(),
                                            data: tail_text.clone(),
                                        },
                                    );
                                }
                                self.pending_events.push(TaskOutputEvent::OutputChunk {
                                    exec_id: exec.exec_id.clone(),
                                    channel_id: exec.channel_id.clone(),
                                    text: tail_text,
                                });
                            }
                        }
                        if exec.is_background
                            && !exec.bg_watchers.is_empty()
                            && process_background_lines(
                                exec,
                                &self.problem_matchers,
                                &self.diagnostics,
                            )
                        {
                            self.diagnostics_dirty = true;
                        }
                        exec.exit_code = Some(code);
                        exec.status = if code == 0 {
                            TaskRunStatus::Succeeded
                        } else {
                            TaskRunStatus::Failed
                        };
                        exec.background_active = false;

                        let matched = apply_matchers_to_diagnostics(
                            &exec.matcher_entries,
                            &self.problem_matchers,
                            exec.workspace_root.as_deref(),
                            &exec.output,
                            &self.diagnostics,
                        );
                        exec.problem_count = matched;
                        if matched > 0 || !exec.matcher_entries.is_empty() {
                            self.diagnostics_dirty = true;
                        }

                        self.pending_events.push(TaskOutputEvent::TaskEnded {
                            exec_id: exec.exec_id.clone(),
                            label: exec.label.clone(),
                            channel_id: exec.channel_id.clone(),
                            status: exec.status,
                            exit_code: Some(code),
                        });
                        if let Some(tid) = exec.terminal_id.clone() {
                            terminal_exit_info = Some((
                                exec.exec_id.clone(),
                                tid,
                                exec.presentation.clone(),
                                exec.status,
                                Some(code),
                                matched,
                            ));
                        }
                        any_change = true;
                        newly_ready_or_failed = true;
                    }
                } else {
                    // 2. Explicit non-TTY piped subprocess fallback
                    let new_text = drain_live_buffers(exec);
                    if !new_text.is_empty() {
                        any_change = true;
                        self.pending_events.push(TaskOutputEvent::OutputChunk {
                            exec_id: exec.exec_id.clone(),
                            channel_id: exec.channel_id.clone(),
                            text: new_text,
                        });

                        if exec.is_background && !exec.bg_watchers.is_empty() {
                            let prev_ready = exec.background_ready;
                            if process_background_lines(
                                exec,
                                &self.problem_matchers,
                                &self.diagnostics,
                            ) {
                                self.diagnostics_dirty = true;
                            }
                            if !prev_ready && exec.background_ready {
                                newly_ready_or_failed = true;
                            }
                        }
                    }

                    if let Some(child) = exec.child.as_mut() {
                        match child.try_wait() {
                            Ok(Some(exit_status)) => {
                                for handle in exec.reader_handles.drain(..) {
                                    let _ = handle.join();
                                }
                                let tail = drain_live_buffers(exec);
                                if !tail.is_empty() {
                                    self.pending_events.push(TaskOutputEvent::OutputChunk {
                                        exec_id: exec.exec_id.clone(),
                                        channel_id: exec.channel_id.clone(),
                                        text: tail,
                                    });
                                }
                                if exec.is_background
                                    && !exec.bg_watchers.is_empty()
                                    && process_background_lines(
                                        exec,
                                        &self.problem_matchers,
                                        &self.diagnostics,
                                    )
                                {
                                    self.diagnostics_dirty = true;
                                }
                                let code = exit_status.code();
                                exec.exit_code = code;
                                exec.status = if exit_status.success() {
                                    TaskRunStatus::Succeeded
                                } else {
                                    TaskRunStatus::Failed
                                };
                                exec.background_active = false;
                                exec.child = None;

                                let matched = apply_matchers_to_diagnostics(
                                    &exec.matcher_entries,
                                    &self.problem_matchers,
                                    exec.workspace_root.as_deref(),
                                    &exec.output,
                                    &self.diagnostics,
                                );
                                exec.problem_count = matched;
                                if matched > 0 || !exec.matcher_entries.is_empty() {
                                    self.diagnostics_dirty = true;
                                }

                                self.pending_events.push(TaskOutputEvent::TaskEnded {
                                    exec_id: exec.exec_id.clone(),
                                    label: exec.label.clone(),
                                    channel_id: exec.channel_id.clone(),
                                    status: exec.status,
                                    exit_code: code,
                                });
                                any_change = true;
                                newly_ready_or_failed = true;
                            }
                            Ok(None) => {}
                            Err(_) => {}
                        }
                    }
                }
            }

            if let Some((exec_id, tid, pres, status, exit_code, problem_count)) = terminal_exit_info
            {
                let label = self
                    .executions
                    .get(&exec_id)
                    .map(|e| e.label.clone())
                    .unwrap_or_default();
                let should_reveal_silent = pres.reveal == TaskRevealKind::Silent
                    && (exit_code.unwrap_or(0) != 0 || problem_count > 0);
                if should_reveal_silent {
                    if let Some(launcher) = self.terminal_launcher.as_mut() {
                        launcher.reveal_terminal(&tid, pres.focus);
                    }
                    self.pending_terminal_events
                        .push(TaskTerminalEvent::TerminalReveal {
                            exec_id: exec_id.clone(),
                            terminal_id: tid.clone(),
                            reveal: TaskRevealKind::Silent,
                            focus: pres.focus,
                        });
                }

                let reuse_message = if !pres.close && pres.show_reuse_message {
                    let msg = "\r\n *  Terminal will be reused by tasks, press any key to close it. \r\n".to_string();
                    if let Some(launcher) = self.terminal_launcher.as_mut() {
                        launcher.write_banner(&tid, &msg);
                    }
                    Some(msg)
                } else {
                    None
                };

                self.terminal_pool.release(&tid, pres.close);
                self.pending_terminal_events
                    .push(TaskTerminalEvent::TerminalExited {
                        exec_id: exec_id.clone(),
                        terminal_id: tid.clone(),
                        label,
                        status,
                        exit_code,
                        reuse_message,
                        should_close: pres.close,
                    });

                if pres.close {
                    if let Some(launcher) = self.terminal_launcher.as_mut() {
                        launcher.close_terminal(&tid);
                    }
                    self.pending_terminal_events
                        .push(TaskTerminalEvent::TerminalCloseRequested {
                            exec_id,
                            terminal_id: tid,
                        });
                }
            }
        }

        if newly_ready_or_failed || !self.graph_runs.is_empty() {
            if let Some(cfg) = self.config.clone() {
                let mut runs = std::mem::take(&mut self.graph_runs);
                for run in &mut runs {
                    self.sync_graph_nodes_from_executions(run);
                    if !run.finished {
                        if let Ok(started) = self.advance_graph_run(&cfg, run) {
                            if !started.is_empty() {
                                any_change = true;
                            }
                        } else {
                            run.failed = true;
                            run.finished = true;
                            any_change = true;
                        }
                    }
                }
                runs.retain(|r| !r.finished);
                self.graph_runs = runs;
            }
        }

        any_change
    }

    pub fn is_run_finished(&self, run_id: &str) -> bool {
        !self.graph_runs.iter().any(|r| r.run_id == run_id && !r.finished)
    }

    pub fn wait_for_execution(
        &mut self,
        exec_id: &str,
        timeout: Duration,
    ) -> Result<TaskExecutionSnapshot, TaskError> {
        let start = Instant::now();
        loop {
            self.poll();
            if let Some(snap) = self.execution_snapshot(exec_id) {
                if snap.status.is_finished() {
                    return Ok(snap);
                }
            } else {
                return Err(TaskError::UnknownTask(exec_id.to_string()));
            }
            if start.elapsed() >= timeout {
                return Err(TaskError::Timeout(exec_id.to_string()));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    pub fn wait_for_run(
        &mut self,
        run_id: &str,
        timeout: Duration,
    ) -> Result<TaskExecutionSnapshot, TaskError> {
        let start = Instant::now();
        let mut target_label = None;
        if let Some(run) = self.graph_runs.iter().find(|r| r.run_id == run_id) {
            target_label = Some(run.root_label.clone());
        }
        loop {
            self.poll();
            if self.is_run_finished(run_id) {
                if let Some(label) = target_label.as_deref().or(self.last_run_label.as_deref()) {
                    if let Some(snap) = self.latest_execution_for_label(label) {
                        if snap.status.is_finished() {
                            return Ok(snap);
                        }
                    }
                }
                if let Some(last_id) = self.execution_order.last() {
                    if let Some(snap) = self.execution_snapshot(last_id) {
                        return Ok(snap);
                    }
                }
                return Err(TaskError::InvalidConfiguration(
                    "task run terminated before spawning root task".to_string(),
                ));
            }
            if start.elapsed() >= timeout {
                return Err(TaskError::Timeout(run_id.to_string()));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn sync_graph_nodes_from_executions(&self, run: &mut TaskGraphRun) {
        for node in run.states.values_mut() {
            if node.ready || node.failed {
                continue;
            }
            if let Some(exec_id) = &node.exec_id {
                if let Some(exec) = self.executions.get(exec_id) {
                    match exec.status {
                        TaskRunStatus::Succeeded | TaskRunStatus::BackgroundReady => {
                            node.ready = true;
                        }
                        TaskRunStatus::Failed | TaskRunStatus::Terminated => {
                            node.failed = true;
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    fn advance_graph_run(
        &mut self,
        cfg: &TasksConfigFile,
        run: &mut TaskGraphRun,
    ) -> Result<Vec<String>, TaskError> {
        let mut started = Vec::new();
        loop {
            let mut progress = false;
            let topo = run.topo_order.clone();
            for label in &topo {
                let (already_started, already_ready, already_failed, is_compound) =
                    match run.states.get(label) {
                        Some(st) => (st.started, st.ready, st.failed, st.is_compound),
                        None => continue,
                    };
                if already_ready || already_failed || already_started {
                    continue;
                }
                let deps = run.prereqs.get(label);
                let any_failed = deps.is_some_and(|list| {
                    list.iter()
                        .any(|d| run.states.get(d).is_some_and(|s| s.failed))
                });
                if any_failed {
                    if let Some(st) = run.states.get_mut(label) {
                        st.failed = true;
                    }
                    progress = true;
                    continue;
                }
                let all_ready = deps.is_none_or(|list| {
                    list.iter()
                        .all(|d| run.states.get(d).is_some_and(|s| s.ready))
                });
                if !all_ready {
                    continue;
                }

                if is_compound {
                    let eid = self.record_compound_task_completed(label);
                    if let Some(st) = run.states.get_mut(label) {
                        st.started = true;
                        st.ready = true;
                        st.exec_id = Some(eid.clone());
                    }
                    started.push(eid);
                    progress = true;
                } else {
                    let eid = self.spawn_single_task(cfg, label, &run.ctx, run.is_rerun)?;
                    let immediately_ready = self.executions.get(&eid).is_some_and(|e| {
                        matches!(
                            e.status,
                            TaskRunStatus::Succeeded | TaskRunStatus::BackgroundReady
                        )
                    });
                    if let Some(st) = run.states.get_mut(label) {
                        st.started = true;
                        st.ready = immediately_ready;
                        st.exec_id = Some(eid.clone());
                    }
                    started.push(eid);
                    progress = true;
                }
            }

            if let Some(root_st) = run.states.get(&run.root_label) {
                if root_st.failed {
                    run.failed = true;
                    run.finished = true;
                    break;
                }
                if root_st.ready {
                    run.finished = true;
                    break;
                }
            }
            if !progress {
                let any_in_flight = run
                    .states
                    .values()
                    .any(|s| s.started && !s.ready && !s.failed);
                if !any_in_flight {
                    run.failed = true;
                    run.finished = true;
                }
                break;
            }
        }
        Ok(started)
    }

    fn record_compound_task_completed(&mut self, label: &str) -> String {
        self.next_exec_seq += 1;
        let exec_id = format!("task_exec_{}", self.next_exec_seq);
        let channel_id = format!("task:{label}");
        let exec = RunningTaskExecution {
            exec_id: exec_id.clone(),
            label: label.to_string(),
            channel_id: channel_id.clone(),
            terminal_id: None,
            presentation: ResolvedTaskPresentation::default(),
            _resolved: TaskDefinition {
                label: label.to_string(),
                ..TaskDefinition::default()
            },
            status: TaskRunStatus::Succeeded,
            process_id: None,
            exit_code: Some(0),
            output: String::new(),
            background_buffer: String::new(),
            partial_line_scan_offset: 0,
            is_background: false,
            is_compound: true,
            background_active: false,
            background_ready: false,
            problem_count: 0,
            matcher_entries: Vec::new(),
            bg_watchers: Vec::new(),
            workspace_root: self.workspace_root.clone(),
            live_buffers: Arc::new(Mutex::new(LiveBuffers { chunks: Vec::new() })),
            child: None,
            reader_handles: Vec::new(),
            terminal_session: None,
        };
        self.pending_events.push(TaskOutputEvent::TaskStarted {
            exec_id: exec_id.clone(),
            label: label.to_string(),
            channel_id: channel_id.clone(),
            channel_name: format!("Task - {label}"),
            clear: false,
            reveal: TaskRevealKind::Never,
            focus: false,
            echo_line: None,
        });
        self.pending_events.push(TaskOutputEvent::TaskEnded {
            exec_id: exec_id.clone(),
            label: label.to_string(),
            channel_id,
            status: TaskRunStatus::Succeeded,
            exit_code: Some(0),
        });
        self.execution_order.push(exec_id.clone());
        self.executions.insert(exec_id.clone(), exec);
        exec_id
    }

    fn enforce_instance_limit(
        &mut self,
        label: &str,
        run_opts: Option<&TaskRunOptions>,
    ) -> Result<Option<String>, TaskError> {
        let Some(limit) = run_opts.and_then(|r| r.instance_limit) else {
            return Ok(None);
        };
        if limit == 0 {
            return Ok(None);
        }
        let active_ids: Vec<String> = self
            .execution_order
            .iter()
            .filter(|id| {
                self.executions
                    .get(*id)
                    .is_some_and(|e| e.label == label && e.status.is_active())
            })
            .cloned()
            .collect();
        if active_ids.len() < limit as usize {
            return Ok(None);
        }
        let policy = run_opts
            .and_then(|r| r.instance_policy)
            .unwrap_or(TaskInstancePolicy::Prompt);
        let to_drop = active_ids.len() - limit as usize + 1;
        match policy {
            TaskInstancePolicy::TerminateOldest => {
                for id in active_ids.iter().take(to_drop) {
                    let _ = self.terminate_execution(id);
                }
                Ok(None)
            }
            TaskInstancePolicy::TerminateNewest => {
                for id in active_ids.iter().rev().take(to_drop) {
                    let _ = self.terminate_execution(id);
                }
                Ok(None)
            }
            TaskInstancePolicy::Silent => Ok(active_ids.last().cloned()),
            TaskInstancePolicy::Warn => {
                if let Some(existing_id) = active_ids.last() {
                    if let Some(ch) = self.executions.get(existing_id).map(|e| e.channel_id.clone())
                    {
                        self.pending_events.push(TaskOutputEvent::OutputChunk {
                            exec_id: existing_id.clone(),
                            channel_id: ch,
                            text: format!(
                                "\n[warn] Task '{label}' is already at its instanceLimit ({limit}).\n"
                            ),
                        });
                    }
                }
                Err(TaskError::InvalidConfiguration(format!(
                    "task `{label}` reached instanceLimit ({limit}) (policy: warn)"
                )))
            }
            TaskInstancePolicy::Prompt => Err(TaskError::InvalidConfiguration(format!(
                "task `{label}` reached instanceLimit ({limit}) (policy: prompt)"
            ))),
        }
    }

    fn spawn_single_task(
        &mut self,
        cfg: &TasksConfigFile,
        label: &str,
        ctx: &TaskVariableContext,
        is_rerun: bool,
    ) -> Result<String, TaskError> {
        let task_def = cfg
            .find_task(label)
            .ok_or_else(|| TaskError::UnknownTask(label.to_string()))?;

        // Check `runOptions.instanceLimit` / `instancePolicy` before resolving inputs or spawning.
        let effective_run_opts = task_def.run_options.as_ref();
        if let Some(reused_exec_id) = self.enforce_instance_limit(label, effective_run_opts)? {
            return Ok(reused_exec_id);
        }

        // Resolve `${input:...}` and `${command:...}` respecting `reevaluateOnRerun`.
        let reevaluate = effective_run_opts
            .and_then(|r| r.reevaluate_on_rerun)
            .unwrap_or(true);
        let resolved_inputs = if is_rerun && !reevaluate {
            if let Some(cached) = self.last_resolved_inputs.get(label).cloned() {
                cached
            } else {
                let fresh = resolve_inputs_for_task(
                    task_def,
                    &cfg.inputs,
                    &self.preset_inputs,
                    &self.preset_commands,
                    self.input_resolver.as_deref(),
                )?;
                self.last_resolved_inputs
                    .insert(label.to_string(), fresh.clone());
                fresh
            }
        } else {
            let fresh = resolve_inputs_for_task(
                task_def,
                &cfg.inputs,
                &self.preset_inputs,
                &self.preset_commands,
                self.input_resolver.as_deref(),
            )?;
            self.last_resolved_inputs
                .insert(label.to_string(), fresh.clone());
            fresh
        };

        let mut resolved = cfg.resolve_task_with_inputs(task_def, ctx, &resolved_inputs);

        let workspace_base = self
            .workspace_root
            .clone()
            .or_else(|| Some(ctx.workspace_folder.clone()))
            .filter(|p| !p.as_os_str().is_empty());

        // Synthesize provider command (`npm`, `cargo`, `tsc`/`typescript`, `gulp`, `grunt`, `jake`)
        // when the task omits an explicit shell/process `command` or uses `type: "cargo"`.
        let needs_synth = resolved
            .command
            .as_deref()
            .map(str::trim)
            .is_none_or(str::is_empty)
            || resolved
                .task_type
                .as_ref()
                .is_some_and(|t| t.as_str().eq_ignore_ascii_case("cargo"))
                && resolved.command.as_deref() != Some("cargo");
        if needs_synth {
            if let Some((synth_cmd, synth_args)) =
                synthesize_provider_command(&resolved, workspace_base.as_deref())
            {
                resolved.command = Some(expand_task_variables_with_inputs(
                    &synth_cmd,
                    ctx,
                    &resolved_inputs,
                ));
                resolved.args = synth_args
                    .iter()
                    .map(|a| a.expand_with_inputs(ctx, &resolved_inputs))
                    .collect();
            }
        }

        let matcher_entries = resolve_matcher_contributions(
            resolved.problem_matcher.as_ref(),
            &self.problem_matchers,
        );

        // Clear existing diagnostics for every owner used by this task on re-run
        for contrib in &matcher_entries {
            if let Some(owner) = self.problem_matchers.resolve_owner_for_contribution(contrib) {
                self.diagnostics.clear_all_in_collection(&owner);
                self.diagnostics_dirty = true;
            }
        }

        let is_bg = resolved.is_background.unwrap_or(false)
            || matcher_entries.iter().any(|m| m.background.is_some());
        let mut bg_watchers = Vec::new();
        for contrib in &matcher_entries {
            if let Ok(Some((_, begins, ends))) = self.problem_matchers.compile_background(contrib) {
                bg_watchers.push(CompiledBackgroundWatcher {
                    owner_hint: self.problem_matchers.resolve_owner_for_contribution(contrib),
                    begins,
                    ends,
                });
            }
        }
        let active_on_start = matcher_entries.iter().any(|m| {
            m.background
                .as_ref()
                .and_then(|b| b.active_on_start)
                .unwrap_or(false)
        });

        let cwd = resolved
            .options
            .as_ref()
            .and_then(|o| o.cwd.as_deref())
            .filter(|s| !s.trim().is_empty())
            .map(|c| {
                let p = PathBuf::from(c);
                if p.is_absolute() {
                    p
                } else if let Some(ws) = &workspace_base {
                    ws.join(p)
                } else {
                    p
                }
            })
            .or_else(|| workspace_base.clone());

        let cmd_str = resolved
            .command
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                TaskError::InvalidConfiguration(format!("task `{label}` has no `command`"))
            })?
            .to_string();

        let is_shell = resolved
            .task_type
            .as_ref()
            .is_none_or(|t| t.is_shell() || !t.as_str().eq_ignore_ascii_case("process"));

        let mut env_overlay: BTreeMap<String, String> = BTreeMap::new();
        if let Some(ref mgr) = self.env_var_manager {
            if mgr.revision() > 0 {
                let mut combined: HashMap<String, String> = std::env::vars().collect();
                let before = combined.clone();
                mgr.apply_to_env_for_scope(self.workspace_scope.as_deref(), &mut combined);
                for (k, v) in combined {
                    if before.get(&k) != Some(&v) {
                        env_overlay.insert(k, v);
                    }
                }
            }
        }
        if let Some(env_map) = resolved.options.as_ref().and_then(|o| o.env.as_ref()) {
            for (k, v) in env_map {
                env_overlay.insert(k.clone(), v.clone());
            }
        }

        self.next_exec_seq += 1;
        let exec_id = format!("task_exec_{}", self.next_exec_seq);
        let pres = ResolvedTaskPresentation::from_presentation(resolved.presentation.as_ref());
        let channel_id = match pres.panel {
            TaskPanelKind::Shared => format!("task:{label}"),
            TaskPanelKind::Dedicated => format!("task:dedicated:{label}"),
            TaskPanelKind::New => format!("task:{label}:{}", self.next_exec_seq),
        };
        let channel_name = format!("Task - {label}");
        let raw_preview = format_command_preview(&cmd_str, &resolved.args);
        let masked_preview = resolved_inputs.mask_secrets(&raw_preview);
        let echo_line = if pres.echo {
            Some(format!("> Executing task: {masked_preview} <\n"))
        } else {
            None
        };

        let initial_status = if is_bg && active_on_start {
            TaskRunStatus::BackgroundActive
        } else {
            TaskRunStatus::Running
        };

        // Prefer real Integrated Terminal execution whenever configured with a `TaskTerminalLauncher`.
        if self.execution_target == TaskExecutionTarget::Terminal {
            if let Some(launcher) = self.terminal_launcher.as_mut() {
                let (program, args) = if is_shell {
                    build_shell_program_and_args(
                        &cmd_str,
                        &resolved.args,
                        resolved.options.as_ref().and_then(|o| o.shell.as_ref()),
                        self.configured_shell.as_deref(),
                    )
                } else {
                    (
                        cmd_str.clone(),
                        resolved
                            .args
                            .iter()
                            .map(|a| a.value().to_string())
                            .collect(),
                    )
                };
                let reuse_terminal_id = self.terminal_pool.acquire_reusable(
                    pres.panel,
                    label,
                    pres.group.as_deref(),
                );
                let saved_reuse_id = reuse_terminal_id.clone();
                let reused = reuse_terminal_id.is_some();
                let req = TaskTerminalLaunchRequest {
                    exec_id: exec_id.clone(),
                    label: label.to_string(),
                    title: channel_name.clone(),
                    program,
                    args,
                    echo_command_line: masked_preview.clone(),
                    cwd: cwd.clone(),
                    env: env_overlay,
                    rows: self.default_terminal_rows.max(1),
                    cols: self.default_terminal_cols.max(1),
                    presentation: pres.clone(),
                    is_background: is_bg,
                    reuse_terminal_id,
                };
                let session = match launcher.launch_task_terminal(req) {
                    Ok(s) => s,
                    Err(e) => {
                        if let Some(tid) = saved_reuse_id {
                            self.terminal_pool.restore_idle(
                                tid,
                                pres.panel,
                                label.to_string(),
                                pres.group.clone(),
                            );
                        }
                        return Err(TaskError::ProcessSpawnFailed(format!("{cmd_str}: {e}")));
                    }
                };
                let terminal_id = session.terminal_id().to_string();
                let pid = session.process_id();
                self.terminal_pool.mark_busy(
                    terminal_id.clone(),
                    pres.panel,
                    label.to_string(),
                    pres.group.clone(),
                );

                self.pending_terminal_events
                    .push(TaskTerminalEvent::TerminalLaunched {
                        exec_id: exec_id.clone(),
                        terminal_id: terminal_id.clone(),
                        label: label.to_string(),
                        title: channel_name.clone(),
                        reused,
                        presentation: pres.clone(),
                    });

                if pres.clear {
                    launcher.clear_terminal(&terminal_id);
                    self.pending_terminal_events
                        .push(TaskTerminalEvent::TerminalClear {
                            exec_id: exec_id.clone(),
                            terminal_id: terminal_id.clone(),
                        });
                }
                if let Some(ref banner) = echo_line {
                    let crlf_banner = banner.replace('\n', "\r\n");
                    launcher.write_banner(&terminal_id, &crlf_banner);
                    self.pending_terminal_events
                        .push(TaskTerminalEvent::TerminalBanner {
                            exec_id: exec_id.clone(),
                            terminal_id: terminal_id.clone(),
                            text: crlf_banner,
                        });
                }
                if pres.reveal == TaskRevealKind::Always {
                    launcher.reveal_terminal(&terminal_id, pres.focus);
                    self.pending_terminal_events
                        .push(TaskTerminalEvent::TerminalReveal {
                            exec_id: exec_id.clone(),
                            terminal_id: terminal_id.clone(),
                            reveal: pres.reveal,
                            focus: pres.focus,
                        });
                }

                self.pending_events.push(TaskOutputEvent::TaskStarted {
                    exec_id: exec_id.clone(),
                    label: label.to_string(),
                    channel_id: channel_id.clone(),
                    channel_name,
                    clear: pres.clear,
                    reveal: pres.reveal,
                    focus: pres.focus,
                    echo_line,
                });

                let exec = RunningTaskExecution {
                    exec_id: exec_id.clone(),
                    label: label.to_string(),
                    channel_id,
                    terminal_id: Some(terminal_id),
                    presentation: pres,
                    _resolved: resolved,
                    status: initial_status,
                    process_id: pid,
                    exit_code: None,
                    output: String::new(),
                    background_buffer: String::new(),
                    partial_line_scan_offset: 0,
                    is_background: is_bg,
                    is_compound: false,
                    background_active: is_bg && active_on_start,
                    background_ready: false,
                    problem_count: 0,
                    matcher_entries,
                    bg_watchers,
                    workspace_root: cwd.or(workspace_base),
                    live_buffers: Arc::new(Mutex::new(LiveBuffers { chunks: Vec::new() })),
                    child: None,
                    reader_handles: Vec::new(),
                    terminal_session: Some(session),
                };
                self.execution_order.push(exec_id.clone());
                self.executions.insert(exec_id.clone(), exec);
                return Ok(exec_id);
            }
        }

        // Explicit non-TTY piped subprocess fallback (headless tests)
        let mut command = if is_shell {
            build_shell_command(
                &cmd_str,
                &resolved.args,
                resolved.options.as_ref().and_then(|o| o.shell.as_ref()),
                self.configured_shell.as_deref(),
            )
        } else {
            let mut cmd = Command::new(&cmd_str);
            for arg in &resolved.args {
                cmd.arg(arg.value());
            }
            cmd
        };

        if let Some(ref dir) = cwd {
            if dir.exists() {
                command.current_dir(dir);
            }
        }
        for (k, v) in &env_overlay {
            command.env(k, v);
        }
        command.stdin(Stdio::null());
        command.stdout(Stdio::piped());
        command.stderr(Stdio::piped());

        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }

        let mut child = command
            .spawn()
            .map_err(|e| TaskError::ProcessSpawnFailed(format!("{cmd_str}: {e}")))?;
        let pid = Some(child.id());

        let live_buffers = Arc::new(Mutex::new(LiveBuffers { chunks: Vec::new() }));
        let mut reader_handles = Vec::new();
        if let Some(stdout) = child.stdout.take() {
            reader_handles.push(spawn_pipe_reader(stdout, Arc::clone(&live_buffers)));
        }
        if let Some(stderr) = child.stderr.take() {
            reader_handles.push(spawn_pipe_reader(stderr, Arc::clone(&live_buffers)));
        }

        self.pending_events.push(TaskOutputEvent::TaskStarted {
            exec_id: exec_id.clone(),
            label: label.to_string(),
            channel_id: channel_id.clone(),
            channel_name,
            clear: pres.clear,
            reveal: pres.reveal,
            focus: pres.focus,
            echo_line,
        });

        let exec = RunningTaskExecution {
            exec_id: exec_id.clone(),
            label: label.to_string(),
            channel_id,
            terminal_id: None,
            presentation: pres,
            _resolved: resolved,
            status: initial_status,
            process_id: pid,
            exit_code: None,
            output: String::new(),
            background_buffer: String::new(),
            partial_line_scan_offset: 0,
            is_background: is_bg,
            is_compound: false,
            background_active: is_bg && active_on_start,
            background_ready: false,
            problem_count: 0,
            matcher_entries,
            bg_watchers,
            workspace_root: cwd.or(workspace_base),
            live_buffers,
            child: Some(child),
            reader_handles,
            terminal_session: None,
        };

        self.execution_order.push(exec_id.clone());
        self.executions.insert(exec_id.clone(), exec);
        Ok(exec_id)
    }
}

fn build_shell_program_and_args(
    command_str: &str,
    args: &[TaskArg],
    shell_opts: Option<&ShellOptions>,
    configured_shell: Option<&str>,
) -> (String, Vec<String>) {
    let full_line = format_command_preview(command_str, args);
    let executable = shell_opts
        .and_then(|s| s.executable.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| configured_shell.map(str::trim).filter(|s| !s.is_empty()));

    #[cfg(windows)]
    {
        let exe = executable.unwrap_or("cmd.exe").to_string();
        let exe_lower = Path::new(&exe)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(&exe)
            .to_ascii_lowercase();
        let mut out_args = Vec::new();
        if let Some(custom_args) = shell_opts.and_then(|s| s.args.as_ref()) {
            out_args.extend(custom_args.iter().cloned());
        } else if exe_lower == "cmd" || exe_lower == "cmd.exe" {
            out_args.extend(["/d".into(), "/s".into(), "/c".into()]);
        } else if exe_lower.contains("powershell") || exe_lower == "pwsh" || exe_lower == "pwsh.exe"
        {
            out_args.extend(["-NoLogo".into(), "-Command".into()]);
        } else {
            out_args.push("-c".into());
        }
        out_args.push(full_line);
        (exe, out_args)
    }

    #[cfg(not(windows))]
    {
        let exe = executable.unwrap_or("/bin/sh").to_string();
        let mut out_args = if let Some(custom_args) = shell_opts.and_then(|s| s.args.as_ref()) {
            custom_args.clone()
        } else {
            vec!["-c".to_string()]
        };
        out_args.push(full_line);
        (exe, out_args)
    }
}

fn spawn_pipe_reader<R: Read + Send + 'static>(
    mut reader: R,
    buffers: Arc<Mutex<LiveBuffers>>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        loop {
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    let s = String::from_utf8_lossy(&buf[..n]).into_owned();
                    buffers.lock().chunks.push(s);
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
    })
}

fn drain_live_buffers(exec: &mut RunningTaskExecution) -> String {
    let chunks = {
        let mut guard = exec.live_buffers.lock();
        if guard.chunks.is_empty() {
            return String::new();
        }
        std::mem::take(&mut guard.chunks)
    };
    let joined = chunks.concat();
    exec.output.push_str(&joined);
    joined
}

fn terminate_child(child: &mut Option<Child>, pid: Option<u32>) {
    #[cfg(windows)]
    if let Some(p) = pid {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let _ = Command::new("taskkill")
            .args(["/T", "/F", "/PID", &p.to_string()])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
    }
    let _ = pid;
    if let Some(c) = child.as_mut() {
        let _ = c.kill();
        let _ = c.wait();
    }
    *child = None;
}

fn format_command_preview(cmd: &str, args: &[TaskArg]) -> String {
    if args.is_empty() {
        cmd.to_string()
    } else {
        let rendered: Vec<String> = args.iter().map(format_shell_arg).collect();
        format!("{cmd} {}", rendered.join(" "))
    }
}

fn format_shell_arg(arg: &TaskArg) -> String {
    let val = arg.value();
    match arg.quoting() {
        Some(TaskArgQuoting::Strong) => {
            if cfg!(windows) {
                format!("\"{}\"", val.replace('"', "\"\""))
            } else {
                format!("'{}'", val.replace('\'', "'\\''"))
            }
        }
        Some(TaskArgQuoting::Weak) => format!("\"{}\"", val.replace('"', "\\\"")),
        Some(TaskArgQuoting::Escape) => val.replace(' ', "\\ "),
        None => {
            if val.contains(' ') && !val.starts_with('"') && !val.starts_with('\'') {
                format!("\"{}\"", val)
            } else {
                val.to_string()
            }
        }
    }
}

fn build_shell_command(
    command_str: &str,
    args: &[TaskArg],
    shell_opts: Option<&ShellOptions>,
    configured_shell: Option<&str>,
) -> Command {
    let full_line = format_command_preview(command_str, args);
    let executable = shell_opts
        .and_then(|s| s.executable.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| configured_shell.map(str::trim).filter(|s| !s.is_empty()));

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let exe = executable.unwrap_or("cmd.exe");
        let exe_lower = Path::new(exe)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(exe)
            .to_ascii_lowercase();
        let mut cmd = Command::new(exe);
        if let Some(custom_args) = shell_opts.and_then(|s| s.args.as_ref()) {
            for a in custom_args {
                cmd.arg(a);
            }
            if exe_lower == "cmd" || exe_lower == "cmd.exe" {
                cmd.raw_arg(format!("\"{full_line}\""));
            } else {
                cmd.arg(&full_line);
            }
        } else if exe_lower == "cmd" || exe_lower == "cmd.exe" {
            cmd.arg("/d").arg("/s").arg("/c").raw_arg(format!("\"{full_line}\""));
        } else if exe_lower.contains("powershell") || exe_lower == "pwsh" || exe_lower == "pwsh.exe"
        {
            cmd.arg("-NoLogo").arg("-Command").arg(&full_line);
        } else {
            cmd.arg("-c").arg(&full_line);
        }
        cmd
    }

    #[cfg(not(windows))]
    {
        let exe = executable.unwrap_or("/bin/sh");
        let mut cmd = Command::new(exe);
        if let Some(custom_args) = shell_opts.and_then(|s| s.args.as_ref()) {
            for a in custom_args {
                cmd.arg(a);
            }
        } else {
            cmd.arg("-c");
        }
        cmd.arg(&full_line);
        cmd
    }
}

fn resolve_matcher_contributions(
    field: Option<&ProblemMatcherField>,
    registry: &ProblemMatcherRegistry,
) -> Vec<ProblemMatcherContribution> {
    let Some(field) = field else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in field.entries() {
        match entry {
            ProblemMatcherEntry::Name(name) => {
                if let Ok(resolved) = registry.resolve_contribution(&name) {
                    out.push(resolved);
                }
            }
            ProblemMatcherEntry::Inline(contrib) => {
                if let Ok(resolved) = registry.resolve_contribution_inline(&contrib) {
                    out.push(resolved);
                } else {
                    out.push(*contrib);
                }
            }
        }
    }
    out
}

fn process_background_lines(
    exec: &mut RunningTaskExecution,
    registry: &ProblemMatcherRegistry,
    diagnostics: &DiagnosticCollectionManager,
) -> bool {
    let mut updated_diags = false;
    while let Some(rel_nl) = exec.output[exec.partial_line_scan_offset..].find('\n') {
        let end = exec.partial_line_scan_offset + rel_nl;
        let line = strip_ansi_sequences(
            exec.output[exec.partial_line_scan_offset..end].trim_end_matches('\r'),
        );
        exec.partial_line_scan_offset = end + 1;

        let mut began = false;
        let mut ended = false;
        for w in &exec.bg_watchers {
            if w.begins.as_ref().is_some_and(|re| re.is_match(&line)) {
                began = true;
                if let Some(owner) = &w.owner_hint {
                    diagnostics.clear_all_in_collection(owner);
                    updated_diags = true;
                }
            }
            if w.ends.as_ref().is_some_and(|re| re.is_match(&line)) {
                ended = true;
            }
        }

        if began {
            exec.background_active = true;
            exec.status = TaskRunStatus::BackgroundActive;
            exec.background_buffer.clear();
        }
        exec.background_buffer.push_str(&line);
        exec.background_buffer.push('\n');

        if ended {
            exec.background_active = false;
            exec.background_ready = true;
            exec.status = TaskRunStatus::BackgroundReady;
            let count = apply_matchers_to_diagnostics(
                &exec.matcher_entries,
                registry,
                exec.workspace_root.as_deref(),
                &exec.background_buffer,
                diagnostics,
            );
            exec.problem_count = count;
            updated_diags = true;
        }
    }
    updated_diags
}

fn apply_matchers_to_diagnostics(
    entries: &[ProblemMatcherContribution],
    registry: &ProblemMatcherRegistry,
    workspace_root: Option<&Path>,
    output: &str,
    diagnostics: &DiagnosticCollectionManager,
) -> usize {
    let mut total = 0usize;
    for contrib in entries {
        if let Ok((_, count)) = registry.apply_contribution_output_to_diagnostics(
            contrib,
            workspace_root,
            output,
            diagnostics,
        ) {
            total += count;
        }
    }
    total
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDirGuard(PathBuf);
    impl TempDirGuard {
        fn new(prefix: &str) -> Self {
            let unique = format!(
                "{}_{}_{}",
                prefix,
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_nanos()
            );
            let dir = std::env::temp_dir().join(unique);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }
    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn test_parse_tasks_json_all_fields_comments_trailing_commas_and_os_overrides() {
        let jsonc = r#"{
            // Version 2.0.0 tasks.json with comments and trailing commas
            "version": "2.0.0",
            "tasks": [
                {
                    "label": "build-app",
                    "type": "shell",
                    "command": "cargo",
                    "args": [
                        "build",
                        { "value": "--message-format=json", "quoting": "strong" },
                    ],
                    "options": {
                        "cwd": "${workspaceFolder}",
                        "env": { "RUST_LOG": "info", "SHARED": "base" },
                        "shell": { "executable": "/bin/bash", "args": ["-c"] }
                    },
                    "group": { "kind": "build", "isDefault": true },
                    "dependsOn": ["codegen", "lint"],
                    "dependsOrder": "sequence",
                    "problemMatcher": ["$rustc", {
                        "owner": "custom-lint",
                        "pattern": {
                            "regexp": "^(.*)$",
                            "file": 1,
                            "message": 1
                        },
                        "background": {
                            "activeOnStart": true,
                            "beginsPattern": "^BEGIN",
                            "endsPattern": { "regexp": "^END" }
                        }
                    }],
                    "isBackground": false,
                    "presentation": {
                        "reveal": "silent",
                        "panel": "dedicated",
                        "clear": true,
                        "echo": false,
                        "focus": true,
                    },
                    "runOptions": { "reevaluateOnRerun": true, "runOn": "default" },
                    "detail": "Builds the workspace binary",
                    "windows": {
                        "command": "cargo.exe",
                        "options": {
                            "env": { "SHARED": "win" },
                            "shell": { "executable": "cmd.exe", "args": ["/d", "/s", "/c"] }
                        }
                    },
                    "linux": {
                        "args": ["build", "--release"]
                    },
                    "osx": {
                        "command": "cargo-mac"
                    },
                },
                {
                    "label": "codegen",
                    "type": "process",
                    "command": "echo",
                    "args": ["gen"],
                    "group": "test",
                },
                {
                    "label": "lint",
                    "type": "shell",
                    "command": "echo lint",
                },
            ],
        }"#;

        let parsed = parse_tasks_json(jsonc).unwrap();
        assert_eq!(parsed.version.as_deref(), Some("2.0.0"));
        assert_eq!(parsed.tasks.len(), 3);
        let build = parsed.default_build_task().unwrap();
        assert_eq!(build.label, "build-app");
        assert_eq!(build.detail.as_deref(), Some("Builds the workspace binary"));
        assert_eq!(build.depends_order, Some(DependsOrder::Sequence));
        assert_eq!(parsed.default_test_task().unwrap().label, "codegen");

        let ctx = TaskVariableContext::new("/repo/my-proj");
        let win_resolved = parsed.resolve_task_for_os(build, "windows", &ctx);
        assert_eq!(win_resolved.command.as_deref(), Some("cargo.exe"));
        let win_env = win_resolved.options.as_ref().unwrap().env.as_ref().unwrap();
        assert_eq!(win_env.get("SHARED").map(String::as_str), Some("win"));
        assert_eq!(win_env.get("RUST_LOG").map(String::as_str), Some("info"));
        assert_eq!(
            win_resolved
                .options
                .as_ref()
                .unwrap()
                .shell
                .as_ref()
                .unwrap()
                .executable
                .as_deref(),
            Some("cmd.exe")
        );

        let linux_resolved = parsed.resolve_task_for_os(build, "linux", &ctx);
        assert_eq!(linux_resolved.command.as_deref(), Some("cargo"));
        assert_eq!(linux_resolved.args.len(), 2);
        assert_eq!(linux_resolved.args[1].value(), "--release");

        let osx_resolved = parsed.resolve_task_for_os(build, "osx", &ctx);
        assert_eq!(osx_resolved.command.as_deref(), Some("cargo-mac"));
    }

    #[test]
    fn test_task_variable_substitution_and_unknown_preserved() {
        let cfg = ConfigurationService::new();
        let ws = PathBuf::from("/workspace/rustcode");
        let active = PathBuf::from("/workspace/rustcode/src/main.rs");
        let ctx = TaskVariableContext::new(&ws)
            .with_active_file(&active)
            .with_line_number(42)
            .with_selected_text("let x = 1;")
            .with_cwd("/workspace/rustcode/sub")
            .with_env("MY_TASK_ENV", "abc")
            .with_config(cfg);

        let input = "${workspaceFolder}|${workspaceFolderBasename}|${file}|${fileBasename}|${fileBasenameNoExtension}|${fileDirname}|${fileExtname}|${relativeFile}|${lineNumber}|${selectedText}|${cwd}|${pathSeparator}|${env:MY_TASK_ENV}|${config:editor.tabSize}|${unknownVar}";
        let out = expand_task_variables(input, &ctx);
        let expected_rel = Path::new("src").join("main.rs");
        let expected_file_dir = Path::new("/workspace/rustcode/src").to_string_lossy().into_owned();
        let expected = format!(
            "{}|rustcode|{}|main.rs|main|{}|.rs|{}|42|let x = 1;|{}|{}|abc|4|${{unknownVar}}",
            ws.display(),
            active.display(),
            expected_file_dir,
            expected_rel.display(),
            Path::new("/workspace/rustcode/sub").display(),
            std::path::MAIN_SEPARATOR_STR,
        );
        assert_eq!(out, expected);
    }

    #[test]
    fn test_depends_on_ordering_and_cycle_detection() {
        let cfg = parse_tasks_json(
            r#"{
                "version": "2.0.0",
                "tasks": [
                    { "label": "prep", "type": "shell", "command": "echo prep" },
                    { "label": "build", "type": "shell", "command": "echo build", "dependsOn": "prep" },
                    { "label": "lint", "type": "shell", "command": "echo lint", "dependsOn": "prep" },
                    { "label": "test", "type": "shell", "command": "echo test", "dependsOn": ["build", "lint"], "dependsOrder": "sequence" },
                    { "label": "cyc_a", "type": "shell", "command": "echo a", "dependsOn": "cyc_b" },
                    { "label": "cyc_b", "type": "shell", "command": "echo b", "dependsOn": "cyc_a" },
                    { "label": "bad", "type": "shell", "command": "echo bad", "dependsOn": "nonexistent" }
                ]
            }"#,
        )
        .unwrap();

        let order = resolve_dependency_order(&cfg, "test").unwrap();
        assert_eq!(order, vec!["prep", "build", "lint", "test"]);

        let cyc_err = resolve_dependency_order(&cfg, "cyc_a").unwrap_err();
        assert!(matches!(cyc_err, TaskError::DependencyCycle(_)));

        let missing_err = resolve_dependency_order(&cfg, "bad").unwrap_err();
        assert!(matches!(missing_err, TaskError::UnknownTask(_)));

        let mut runner = TaskRunner::default();
        runner.set_tasks_config(cfg, None);
        assert!(matches!(
            runner.start_task("cyc_a", &TaskVariableContext::default()),
            Err(TaskError::DependencyCycle(_))
        ));
    }

    #[test]
    fn test_task_runner_real_shell_echo_and_depends_on_sequence() {
        let tmp = TempDirGuard::new("rustcode_task_run");
        let cfg = parse_tasks_json(
            r#"{
                "version": "2.0.0",
                "tasks": [
                    { "label": "first", "type": "shell", "command": "echo step-one" },
                    {
                        "label": "second",
                        "type": "shell",
                        "command": "echo step-two",
                        "dependsOn": ["first"],
                        "dependsOrder": "sequence"
                    }
                ]
            }"#,
        )
        .unwrap();

        let mut runner = TaskRunner::default();
        runner.set_tasks_config(cfg, Some(tmp.0.clone()));
        let ctx = TaskVariableContext::new(&tmp.0);
        let (run_id, _) = runner.start_task("second", &ctx).unwrap();
        let snap = runner
            .wait_for_run(&run_id, Duration::from_secs(10))
            .unwrap();
        assert_eq!(snap.status, TaskRunStatus::Succeeded);
        assert_eq!(snap.exit_code, Some(0));
        assert!(snap.output.contains("step-two"));

        let first_snap = runner.latest_execution_for_label("first").unwrap();
        assert_eq!(first_snap.status, TaskRunStatus::Succeeded);
        assert!(first_snap.output.contains("step-one"));
    }

    #[test]
    fn test_task_runner_problem_matcher_gcc_and_tsc_to_diagnostics_and_rerun_clear() {
        let tmp = TempDirGuard::new("rustcode_task_pm");
        // Write a tiny script or echo command emitting gcc and tsc diagnostics
        let diag_file = tmp.0.join("output.txt");
        std::fs::write(
            &diag_file,
            "src/main.c:10:4: error: missing semicolon\nsrc/app.ts(5,2): warning TS6133: unused\n",
        )
        .unwrap();

        let echo_cmd = if cfg!(windows) {
            "echo src/main.c:10:4: error: missing semicolon && echo src/app.ts(5,2): warning TS6133: unused"
        } else {
            "printf 'src/main.c:10:4: error: missing semicolon\\nsrc/app.ts(5,2): warning TS6133: unused\\n'"
        };

        let tasks_json = serde_json::json!({
            "version": "2.0.0",
            "tasks": [
                {
                    "label": "compile",
                    "type": "shell",
                    "command": echo_cmd,
                    "problemMatcher": ["$gcc", "$tsc"]
                },
                {
                    "label": "clean_ok",
                    "type": "shell",
                    "command": "echo all clean",
                    "problemMatcher": ["$gcc", "$tsc"]
                }
            ]
        })
        .to_string();

        let cfg = parse_tasks_json(&tasks_json).unwrap();
        let mut runner = TaskRunner::default();
        runner.set_tasks_config(cfg, Some(tmp.0.clone()));
        let ctx = TaskVariableContext::new(&tmp.0);

        let (run_id, _) = runner.start_task("compile", &ctx).unwrap();
        let snap = runner
            .wait_for_run(&run_id, Duration::from_secs(10))
            .unwrap();
        assert_eq!(snap.status, TaskRunStatus::Succeeded);
        assert_eq!(
            snap.problem_count, 2,
            "expected 2 diagnostics from gcc+tsc, output was: {:?}, all_diags={:?}",
            snap.output,
            runner.diagnostics.get_all_diagnostics()
        );

        let all_diags = runner.diagnostics.get_all_diagnostics();
        let c_uri = rustcode_platform::path_to_file_uri(&tmp.0.join("src/main.c"));
        let ts_uri = rustcode_platform::path_to_file_uri(&tmp.0.join("src/app.ts"));
        assert_eq!(all_diags.get(&c_uri).map(Vec::len), Some(1));
        assert_eq!(all_diags.get(&ts_uri).map(Vec::len), Some(1));

        // Re-run clean task using same problem matchers -> old diagnostics cleared!
        let (run2, _) = runner.start_task("clean_ok", &ctx).unwrap();
        let snap2 = runner
            .wait_for_run(&run2, Duration::from_secs(10))
            .unwrap();
        assert_eq!(snap2.problem_count, 0);
        assert!(runner.diagnostics.get_all_diagnostics().is_empty());
    }

    #[test]
    fn test_task_runner_background_pattern_detection() {
        let tmp = TempDirGuard::new("rustcode_task_bg");
        let cmd = if cfg!(windows) {
            "echo Starting compilation in watch mode... && echo src/index.ts(3,1): error TS1005: ';' expected. && echo Found 1 error. Watching for file changes."
        } else {
            "printf 'Starting compilation in watch mode...\\nsrc/index.ts(3,1): error TS1005: ; expected.\\nFound 1 error. Watching for file changes.\\n'"
        };

        let tasks_json = serde_json::json!({
            "version": "2.0.0",
            "tasks": [
                {
                    "label": "watch",
                    "type": "shell",
                    "command": cmd,
                    "isBackground": true,
                    "problemMatcher": "$tsc-watch"
                }
            ]
        })
        .to_string();
        let cfg = parse_tasks_json(&tasks_json).unwrap();
        let mut runner = TaskRunner::default();
        runner.set_tasks_config(cfg, Some(tmp.0.clone()));
        let (run_id, _) = runner
            .start_task("watch", &TaskVariableContext::new(&tmp.0))
            .unwrap();
        let snap = runner
            .wait_for_run(&run_id, Duration::from_secs(10))
            .unwrap();
        assert!(snap.background_ready);
        let ts_uri = rustcode_platform::path_to_file_uri(&tmp.0.join("src/index.ts"));
        assert_eq!(
            runner
                .diagnostics
                .get_diagnostics_for_uri(&ts_uri)
                .len(),
            1
        );
    }

    #[test]
    fn test_terminal_backed_task_lifecycle_stdin_ansi_presentation_and_reuse() {
        let launcher = HeadlessTaskTerminalLauncher::new();
        let state = Arc::clone(&launcher.state);
        let mut runner = TaskRunner::default();
        runner.set_terminal_launcher(Box::new(launcher.clone()));

        let cfg = parse_tasks_json(
            r#"{
                "version": "2.0.0",
                "tasks": [
                    {
                        "label": "build-shared",
                        "type": "shell",
                        "command": "cargo build",
                        "presentation": {
                            "panel": "shared",
                            "reveal": "always",
                            "clear": true,
                            "echo": true,
                            "focus": true,
                            "showReuseMessage": true,
                            "group": "main-group"
                        },
                        "problemMatcher": "$tsc"
                    },
                    {
                        "label": "silent-fail",
                        "type": "shell",
                        "command": "tsc",
                        "presentation": {
                            "panel": "dedicated",
                            "reveal": "silent",
                            "close": true
                        }
                    }
                ]
            }"#,
        )
        .unwrap();
        runner.set_tasks_config(cfg, Some(PathBuf::from("/repo")));
        let ctx = TaskVariableContext::new("/repo");

        let (_run1, started1) = runner.start_task("build-shared", &ctx).unwrap();
        let exec1 = started1[0].clone();
        let snap1 = runner.execution_snapshot(&exec1).unwrap();
        let tid1 = snap1.terminal_id.clone().expect("terminal id assigned");

        // Forward interactive stdin & resize
        runner.send_input(&exec1, b"y\n").unwrap();
        runner.resize_execution(&exec1, 40, 120).unwrap();
        let backend1 = launcher.backend_for_exec(&exec1).unwrap();
        assert_eq!(backend1.written_input(), b"y\n");
        assert_eq!(backend1.size(), (40, 120));

        // Emit ANSI-colored output with a $tsc diagnostic, then exit 0
        backend1.push_output_str("\x1b[32mBuilding...\x1b[0m\nsrc/app.ts(2,4): error TS2304: Cannot find name 'foo'.\n");
        backend1.simulate_exit(0);
        runner.poll();

        let done1 = runner.execution_snapshot(&exec1).unwrap();
        assert_eq!(done1.status, TaskRunStatus::Succeeded);
        assert_eq!(done1.problem_count, 1);

        let term_events = runner.take_terminal_events();
        assert!(term_events.iter().any(|e| matches!(
            e,
            TaskTerminalEvent::TerminalOutput { data, .. } if data.contains("\x1b[32mBuilding...")
        )));
        assert!(term_events.iter().any(|e| matches!(
            e,
            TaskTerminalEvent::TerminalExited { reuse_message: Some(_), should_close: false, .. }
        )));
        assert_eq!(state.lock().cleared, vec![tid1.clone()]);
        assert_eq!(state.lock().revealed, vec![(tid1.clone(), true)]);

        // Re-running shared task in same group reuses tid1!
        let (_run2, started2) = runner.start_task("build-shared", &ctx).unwrap();
        let snap2 = runner.execution_snapshot(&started2[0]).unwrap();
        assert_eq!(snap2.terminal_id.as_deref(), Some(tid1.as_str()));

        // Silent-reveal task that exits non-zero reveals on failure and closes (`close: true`)
        let (_run3, started3) = runner.start_task("silent-fail", &ctx).unwrap();
        let exec3 = started3[0].clone();
        let tid3 = runner.execution_snapshot(&exec3).unwrap().terminal_id.unwrap();
        assert_ne!(tid3, tid1);
        let backend3 = launcher.backend_for_exec(&exec3).unwrap();
        backend3.simulate_exit(2);
        runner.poll();
        assert!(state.lock().revealed.iter().any(|(id, _)| id == &tid3));
        assert!(state.lock().closed.contains(&tid3));
    }

    #[test]
    fn test_inputs_prompt_pick_command_password_masking_and_reevaluate_on_rerun() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_clone = Arc::clone(&calls);

        let resolver = CallbackTaskInputResolver::new()
            .with_prompt(move |id, _desc, default, _pw| {
                if id == "token" {
                    Ok(Some("super-secret-42".to_string()))
                } else {
                    let n = calls_clone.fetch_add(1, Ordering::SeqCst) + 1;
                    Ok(Some(format!("{}-{n}", default.unwrap_or("val"))))
                }
            })
            .with_pick(|_id, _desc, options, _def| Ok(Some(options[1].value().to_string())))
            .with_command(|cmd, args| {
                let extra = args
                    .and_then(|v| v.get("env"))
                    .and_then(Value::as_str)
                    .unwrap_or("none");
                Ok(Some(format!("{cmd}:{extra}")))
            });

        let launcher = HeadlessTaskTerminalLauncher::new();
        let state = Arc::clone(&launcher.state);
        let mut runner = TaskRunner::default();
        runner.set_terminal_launcher(Box::new(launcher.clone()));
        runner.set_input_resolver(Arc::new(resolver));

        let cfg = parse_tasks_json(
            r#"{
                "version": "2.0.0",
                "inputs": [
                    { "id": "tag", "type": "promptString", "default": "v1" },
                    { "id": "token", "type": "promptString", "password": true },
                    { "id": "target", "type": "pickString", "options": [
                        { "label": "Debug", "value": "debug-bin" },
                        { "label": "Release", "value": "release-bin" }
                    ]},
                    { "id": "region", "type": "command", "command": "ext.pickRegion", "args": { "env": "prod" } }
                ],
                "tasks": [
                    {
                        "label": "deploy-cached",
                        "type": "process",
                        "command": "deploy",
                        "args": ["${input:tag}", "${input:token}", "${input:target}", "${input:region}", "${command:git.branch}"],
                        "runOptions": { "reevaluateOnRerun": false }
                    }
                ]
            }"#,
        )
        .unwrap();
        runner.set_tasks_config(cfg, Some(PathBuf::from("/repo")));
        let ctx = TaskVariableContext::new("/repo");

        let (_r1, s1) = runner.start_task("deploy-cached", &ctx).unwrap();
        {
            let st = state.lock();
            let req = &st.launches[0];
            assert_eq!(
                req.args,
                vec![
                    "v1-1",
                    "super-secret-42",
                    "release-bin",
                    "ext.pickRegion:prod",
                    "git.branch:none"
                ]
            );
            // Password MUST be masked in echoed command preview!
            assert!(!req.echo_command_line.contains("super-secret-42"));
            assert!(req.echo_command_line.contains("********"));
        }
        launcher.backend_for_exec(&s1[0]).unwrap().simulate_exit(0);
        runner.poll();

        // Rerun with reevaluateOnRerun: false reuses v1-1 without re-prompting!
        let (_r2, _s2) = runner.rerun_last(&ctx).unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(state.lock().launches[1].args[0], "v1-1");
    }

    #[test]
    fn test_transitive_dag_compound_task_and_instance_limit_policies() {
        let launcher = HeadlessTaskTerminalLauncher::new();
        let mut runner = TaskRunner::default();
        runner.set_terminal_launcher(Box::new(launcher.clone()));

        let cfg = parse_tasks_json(
            r#"{
                "version": "2.0.0",
                "tasks": [
                    { "label": "prep", "type": "shell", "command": "echo prep" },
                    { "label": "build", "type": "shell", "command": "echo build", "dependsOn": "prep" },
                    { "label": "lint", "type": "shell", "command": "echo lint", "dependsOn": "prep" },
                    {
                        "label": "ci-all",
                        "dependsOn": ["build", "lint"],
                        "dependsOrder": "sequence"
                    },
                    {
                        "label": "server-oldest",
                        "type": "shell",
                        "command": "serve",
                        "runOptions": { "instanceLimit": 1, "instancePolicy": "terminateOldest", "runOn": "folderOpen" }
                    },
                    {
                        "label": "server-silent",
                        "type": "shell",
                        "command": "serve",
                        "runOptions": { "instanceLimit": 1, "instancePolicy": "silent" }
                    }
                ]
            }"#,
        )
        .unwrap();
        runner.set_tasks_config(cfg, Some(PathBuf::from("/repo")));
        let ctx = TaskVariableContext::new("/repo");

        // Transitive diamond + sequence + pure compound task (`ci-all` has NO command)
        let (run_id, initial) = runner.start_task("ci-all", &ctx).unwrap();
        assert_eq!(initial.len(), 1);
        assert_eq!(runner.execution_snapshot(&initial[0]).unwrap().label, "prep");

        // Complete prep -> only `build` should start (sequence order: build before lint)
        launcher.backend_for_exec(&initial[0]).unwrap().simulate_exit(0);
        runner.poll();
        let active_after_prep: Vec<String> = runner
            .active_executions()
            .into_iter()
            .map(|e| e.label)
            .collect();
        assert_eq!(active_after_prep, vec!["build"]);

        // Complete build -> `lint` starts
        let build_id = runner.latest_execution_for_label("build").unwrap().exec_id;
        launcher.backend_for_exec(&build_id).unwrap().simulate_exit(0);
        runner.poll();
        let active_after_build: Vec<String> = runner
            .active_executions()
            .into_iter()
            .map(|e| e.label)
            .collect();
        assert_eq!(active_after_build, vec!["lint"]);

        // Complete lint -> pure compound `ci-all` finishes immediately as Succeeded!
        let lint_id = runner.latest_execution_for_label("lint").unwrap().exec_id;
        launcher.backend_for_exec(&lint_id).unwrap().simulate_exit(0);
        runner.poll();
        assert!(runner.is_run_finished(&run_id));
        let compound_snap = runner.latest_execution_for_label("ci-all").unwrap();
        assert!(compound_snap.is_compound);
        assert_eq!(compound_snap.status, TaskRunStatus::Succeeded);
        // Diamond dedup: `prep` executed strictly ONCE
        assert_eq!(
            launcher
                .state
                .lock()
                .launches
                .iter()
                .filter(|l| l.label == "prep")
                .count(),
            1
        );

        // folderOpen auto-run + instanceLimit terminateOldest
        let folder_results = runner.run_folder_open_tasks(&ctx);
        assert_eq!(folder_results.len(), 1);
        let first_srv = folder_results[0].as_ref().unwrap().1[0].clone();
        let (_, second_srv_list) = runner.start_task("server-oldest", &ctx).unwrap();
        assert_eq!(
            runner.execution_snapshot(&first_srv).unwrap().status,
            TaskRunStatus::Terminated
        );
        assert_eq!(
            runner
                .execution_snapshot(&second_srv_list[0])
                .unwrap()
                .status,
            TaskRunStatus::Running
        );

        // instancePolicy: silent reuses running execution without spawning duplicate
        let (_, s_a) = runner.start_task("server-silent", &ctx).unwrap();
        let (_, s_b) = runner.start_task("server-silent", &ctx).unwrap();
        assert_eq!(s_a[0], s_b[0]);
    }

    #[test]
    fn test_auto_detected_task_providers_all_six() {
        let tmp = TempDirGuard::new("rustcode_task_providers");
        let root = &tmp.0;

        // npm with pnpm lockfile
        std::fs::write(
            root.join("package.json"),
            r#"{"name":"demo","scripts":{"build":"vite build","test":"vitest","watch":"vite"}}"#,
        )
        .unwrap();
        std::fs::write(root.join("pnpm-lock.yaml"), "lockfileVersion: '9.0'\n").unwrap();

        // cargo
        std::fs::write(
            root.join("Cargo.toml"),
            "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();

        // tsc
        std::fs::write(root.join("tsconfig.json"), r#"{"compilerOptions":{}}"#).unwrap();

        // gulp
        std::fs::write(
            root.join("gulpfile.mjs"),
            "export function clean() {}\nexport const bundle = () => {};\n",
        )
        .unwrap();

        // grunt
        std::fs::write(
            root.join("Gruntfile.js"),
            "module.exports = (grunt) => { grunt.registerTask('dist', []); grunt.registerMultiTask('lint', 'desc', () => {}); };\n",
        )
        .unwrap();

        // jake
        std::fs::write(
            root.join("Jakefile"),
            "task('default', function () {});\nnamespace('db', function () {\n  task('migrate', function () {});\n});\n",
        )
        .unwrap();

        let detected = detect_workspace_tasks(root);
        let labels: Vec<&str> = detected.iter().map(|d| d.definition.label.as_str()).collect();

        assert!(labels.contains(&"npm: build"));
        assert!(labels.contains(&"npm: test"));
        let npm_build = detected
            .iter()
            .find(|d| d.definition.label == "npm: build")
            .unwrap();
        assert_eq!(npm_build.definition.command.as_deref(), Some("pnpm"));

        for sub in ["build", "check", "test", "clippy", "run", "bench"] {
            assert!(labels.contains(&format!("cargo: {sub}").as_str()));
        }
        assert!(labels.contains(&"tsc: build - tsconfig.json"));
        assert!(labels.contains(&"tsc: watch - tsconfig.json"));
        assert!(labels.contains(&"gulp: clean"));
        assert!(labels.contains(&"gulp: bundle"));
        assert!(labels.contains(&"grunt: dist"));
        assert!(labels.contains(&"grunt: lint"));
        assert!(labels.contains(&"jake: default"));
        assert!(labels.contains(&"jake: db:migrate"));
    }

    #[test]
    fn test_sequence_dag_diamond_no_deadlock_and_transitive_subtree_wait() {
        let launcher = HeadlessTaskTerminalLauncher::new();
        let mut runner = TaskRunner::default();
        runner.set_terminal_launcher(Box::new(launcher.clone()));

        // Repro 1: Root(sequence: [A, B]) where A depends on B -> must NOT deadlock!
        let cfg1 = parse_tasks_json(
            r#"{
                "version": "2.0.0",
                "tasks": [
                    { "label": "B", "type": "shell", "command": "echo B" },
                    { "label": "A", "type": "shell", "command": "echo A", "dependsOn": ["B"] },
                    { "label": "Root", "type": "shell", "command": "echo Root", "dependsOn": ["A", "B"], "dependsOrder": "sequence" }
                ]
            }"#,
        )
        .unwrap();
        runner.set_tasks_config(cfg1, Some(PathBuf::from("/repo")));
        let ctx = TaskVariableContext::new("/repo");

        let (run1, init1) = runner.start_task("Root", &ctx).unwrap();
        assert_eq!(init1.len(), 1);
        assert_eq!(runner.execution_snapshot(&init1[0]).unwrap().label, "B");

        launcher.backend_for_exec(&init1[0]).unwrap().simulate_exit(0);
        runner.poll();
        let a_id = runner.latest_execution_for_label("A").unwrap().exec_id;
        launcher.backend_for_exec(&a_id).unwrap().simulate_exit(0);
        runner.poll();
        let root_id = runner.latest_execution_for_label("Root").unwrap().exec_id;
        launcher.backend_for_exec(&root_id).unwrap().simulate_exit(0);
        runner.poll();
        assert!(runner.is_run_finished(&run1));
        assert_eq!(
            runner.execution_snapshot(&root_id).unwrap().status,
            TaskRunStatus::Succeeded
        );

        // Repro 2: Root(sequence: [A, B]) where B depends on C -> C must NOT start while A is running!
        let cfg2 = parse_tasks_json(
            r#"{
                "version": "2.0.0",
                "tasks": [
                    { "label": "A", "type": "shell", "command": "echo A" },
                    { "label": "C", "type": "shell", "command": "echo C" },
                    { "label": "B", "type": "shell", "command": "echo B", "dependsOn": ["C"] },
                    { "label": "Root", "type": "shell", "command": "echo Root", "dependsOn": ["A", "B"], "dependsOrder": "sequence" }
                ]
            }"#,
        )
        .unwrap();
        runner.set_tasks_config(cfg2, Some(PathBuf::from("/repo")));
        let (run2, init2) = runner.start_task("Root", &ctx).unwrap();
        let started_labels: Vec<String> = init2
            .iter()
            .map(|id| runner.execution_snapshot(id).unwrap().label)
            .collect();
        assert_eq!(started_labels, vec!["A"]);
        assert!(runner.latest_execution_for_label("C").is_none());

        launcher.backend_for_exec(&init2[0]).unwrap().simulate_exit(0);
        runner.poll();
        let c_id = runner.latest_execution_for_label("C").unwrap().exec_id;
        assert!(runner
            .active_executions()
            .iter()
            .map(|e| e.label.as_str())
            .collect::<Vec<_>>()
            == vec!["C"]);

        launcher.backend_for_exec(&c_id).unwrap().simulate_exit(0);
        runner.poll();
        let b_id = runner.latest_execution_for_label("B").unwrap().exec_id;
        launcher.backend_for_exec(&b_id).unwrap().simulate_exit(0);
        runner.poll();
        let root2_id = runner.latest_execution_for_label("Root").unwrap().exec_id;
        launcher.backend_for_exec(&root2_id).unwrap().simulate_exit(0);
        runner.poll();
        assert!(runner.is_run_finished(&run2));
    }

    #[test]
    fn test_terminal_pool_restores_reusable_id_on_launch_failure() {
        use std::sync::atomic::{AtomicBool, Ordering};

        struct FlakyLauncher {
            inner: HeadlessTaskTerminalLauncher,
            fail_next: Arc<AtomicBool>,
        }
        impl TaskTerminalLauncher for FlakyLauncher {
            fn launch_task_terminal(
                &mut self,
                req: TaskTerminalLaunchRequest,
            ) -> Result<Box<dyn TaskTerminalSession>, String> {
                if self.fail_next.swap(false, Ordering::SeqCst) {
                    return Err("simulated spawn error".to_string());
                }
                self.inner.launch_task_terminal(req)
            }
        }

        let inner = HeadlessTaskTerminalLauncher::new();
        let fail_next = Arc::new(AtomicBool::new(false));
        let mut runner = TaskRunner::default();
        runner.set_terminal_launcher(Box::new(FlakyLauncher {
            inner: inner.clone(),
            fail_next: Arc::clone(&fail_next),
        }));
        let cfg = parse_tasks_json(
            r#"{
                "version": "2.0.0",
                "tasks": [
                    { "label": "build", "type": "shell", "command": "echo ok", "presentation": { "panel": "shared" } }
                ]
            }"#,
        )
        .unwrap();
        runner.set_tasks_config(cfg, Some(PathBuf::from("/repo")));
        let ctx = TaskVariableContext::new("/repo");

        // Run 1 acquires terminal id and releases it to idle pool on exit
        let (_, s1) = runner.start_task("build", &ctx).unwrap();
        let tid1 = runner.execution_snapshot(&s1[0]).unwrap().terminal_id.unwrap();
        inner.backend_for_exec(&s1[0]).unwrap().simulate_exit(0);
        runner.poll();

        // Run 2 fails during launch -> tid1 must be returned to idle pool
        fail_next.store(true, Ordering::SeqCst);
        assert!(matches!(
            runner.start_task("build", &ctx),
            Err(TaskError::ProcessSpawnFailed(_))
        ));

        // Run 3 succeeds and MUST reuse tid1 (no pool leak)
        let (_, s3) = runner.start_task("build", &ctx).unwrap();
        assert_eq!(
            runner.execution_snapshot(&s3[0]).unwrap().terminal_id.as_deref(),
            Some(tid1.as_str())
        );
    }
}
