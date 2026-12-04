//! VS Code `.vscode/tasks.json` (version 2.0.0) JSONC parser, variable expander, and `TaskRunner`.

use parking_lot::Mutex;
use regex::Regex;
use rustcode_ext_host::env::ExtHostEnvVarManager;
use rustcode_ext_host::manifest::TaskDefinitionContribution;
use rustcode_ext_host::provider::DiagnosticCollectionManager;
use rustcode_ext_host::tasks::{
    ExtTaskExecutionState, ProblemMatcherContribution, ProblemMatcherRegistry,
};
use rustcode_platform::configuration::ConfigurationService;
use rustcode_protocols::dap::launch::strip_jsonc;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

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
        }
    }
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
            .map(|c| expand_task_variables(c, ctx));
        resolved.args = resolved.args.iter().map(|a| a.expand(ctx)).collect();
        if let Some(opts) = &mut resolved.options {
            opts.cwd = opts.cwd.as_deref().map(|s| expand_task_variables(s, ctx));
            if let Some(env_map) = &mut opts.env {
                for v in env_map.values_mut() {
                    *v = expand_task_variables(v, ctx);
                }
            }
            if let Some(shell) = &mut opts.shell {
                shell.executable = shell
                    .executable
                    .as_deref()
                    .map(|s| expand_task_variables(s, ctx));
                if let Some(sargs) = &mut shell.args {
                    for a in sargs.iter_mut() {
                        *a = expand_task_variables(a, ctx);
                    }
                }
            }
        }
        if let Some(pm) = &mut resolved.problem_matcher {
            expand_problem_matcher_field(pm, ctx);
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

fn expand_problem_matcher_field(field: &mut ProblemMatcherField, ctx: &TaskVariableContext) {
    match field {
        ProblemMatcherField::Single(_) => {}
        ProblemMatcherField::Inline(contrib) => expand_problem_matcher_contrib(contrib, ctx),
        ProblemMatcherField::Multiple(entries) => {
            for e in entries {
                if let ProblemMatcherEntry::Inline(contrib) = e {
                    expand_problem_matcher_contrib(contrib, ctx);
                }
            }
        }
    }
}

fn expand_problem_matcher_contrib(
    contrib: &mut ProblemMatcherContribution,
    ctx: &TaskVariableContext,
) {
    if let Some(loc) = &mut contrib.file_location {
        *loc = expand_json_value_variables(loc, ctx);
    }
}

fn expand_json_value_variables(val: &Value, ctx: &TaskVariableContext) -> Value {
    match val {
        Value::String(s) => Value::String(expand_task_variables(s, ctx)),
        Value::Array(arr) => {
            Value::Array(arr.iter().map(|v| expand_json_value_variables(v, ctx)).collect())
        }
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, v)| (k.clone(), expand_json_value_variables(v, ctx)))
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
/// `${lineNumber}`, `${selectedText}`, `${cwd}`, `${pathSeparator}`, `${env:NAME}`, `${config:key}`).
/// Unknown variables are left intact.
pub fn expand_task_variables(input: &str, ctx: &TaskVariableContext) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;

    while let Some(start) = rest.find("${") {
        out.push_str(&rest[..start]);
        let after_open = &rest[start + 2..];
        if let Some(end) = after_open.find('}') {
            let var_name = &after_open[..end];
            if let Some(replacement) = resolve_task_variable(var_name, ctx) {
                out.push_str(&replacement);
            } else {
                out.push_str("${");
                out.push_str(var_name);
                out.push('}');
            }
            rest = &after_open[end + 1..];
        } else {
            out.push_str(&rest[start..]);
            rest = "";
            break;
        }
    }

    out.push_str(rest);
    out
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

/// Validates the dependency graph for cycles and missing tasks, and returns a topological
/// execution order of task labels (dependencies before dependents).
pub fn resolve_dependency_order(
    config: &TasksConfigFile,
    root_label: &str,
) -> Result<Vec<String>, TaskError> {
    let mut visiting = Vec::new();
    let mut visited = HashSet::new();
    let mut order = Vec::new();
    visit_deps(config, root_label, &mut visiting, &mut visited, &mut order)?;
    Ok(order)
}

fn visit_deps(
    config: &TasksConfigFile,
    label: &str,
    visiting: &mut Vec<String>,
    visited: &mut HashSet<String>,
    order: &mut Vec<String>,
) -> Result<(), TaskError> {
    if visited.contains(label) {
        return Ok(());
    }
    if let Some(pos) = visiting.iter().position(|l| l == label) {
        let mut cycle = visiting[pos..].to_vec();
        cycle.push(label.to_string());
        return Err(TaskError::DependencyCycle(cycle));
    }
    let task = config
        .find_task(label)
        .ok_or_else(|| TaskError::UnknownTask(label.to_string()))?;

    visiting.push(label.to_string());
    if let Some(deps) = &task.depends_on {
        for dep in deps.labels() {
            visit_deps(config, dep, visiting, visited, order)?;
        }
    }
    visiting.pop();
    visited.insert(label.to_string());
    order.push(label.to_string());
    Ok(())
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
    pub status: TaskRunStatus,
    pub process_id: Option<u32>,
    pub exit_code: Option<i32>,
    pub output: String,
    pub is_background: bool,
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
    _resolved: TaskDefinition,
    status: TaskRunStatus,
    process_id: Option<u32>,
    exit_code: Option<i32>,
    output: String,
    background_buffer: String,
    partial_line_scan_offset: usize,
    is_background: bool,
    background_active: bool,
    background_ready: bool,
    problem_count: usize,
    matcher_entries: Vec<ProblemMatcherContribution>,
    bg_watchers: Vec<CompiledBackgroundWatcher>,
    workspace_root: Option<PathBuf>,
    live_buffers: Arc<Mutex<LiveBuffers>>,
    child: Option<Child>,
    reader_handles: Vec<std::thread::JoinHandle<()>>,
}

impl RunningTaskExecution {
    fn snapshot(&self) -> TaskExecutionSnapshot {
        TaskExecutionSnapshot {
            exec_id: self.exec_id.clone(),
            label: self.label.clone(),
            channel_id: self.channel_id.clone(),
            status: self.status,
            process_id: self.process_id,
            exit_code: self.exit_code,
            output: self.output.clone(),
            is_background: self.is_background,
            background_active: self.background_active,
            background_ready: self.background_ready,
            problem_count: self.problem_count,
        }
    }
}

#[derive(Debug, Clone)]
enum GraphNodeKind {
    Task { label: String },
    Wait {
        order: DependsOrder,
        children: Vec<usize>,
    },
}

#[derive(Debug, Clone)]
struct GraphNodeState {
    kind: GraphNodeKind,
    started: bool,
    ready: bool,
    failed: bool,
    exec_id: Option<String>,
}

struct TaskGraphRun {
    run_id: String,
    root_label: String,
    nodes: Vec<GraphNodeState>,
    root_node: usize,
    ctx: TaskVariableContext,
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
    executions: HashMap<String, RunningTaskExecution>,
    execution_order: Vec<String>,
    graph_runs: Vec<TaskGraphRun>,
    pending_events: Vec<TaskOutputEvent>,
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
            executions: HashMap::new(),
            execution_order: Vec::new(),
            graph_runs: Vec::new(),
            pending_events: Vec::new(),
            diagnostics_dirty: false,
            last_run_label: None,
            next_exec_seq: 0,
            next_run_seq: 0,
        }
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
        let def_val = &ext_task.definition;
        let exec_val = def_val.get("execution").unwrap_or(def_val);
        let command = exec_val
            .get("commandLine")
            .or_else(|| exec_val.get("command"))
            .or_else(|| exec_val.get("process"))
            .and_then(|v| v.as_str())
            .map(ToString::to_string);
        let args: Vec<TaskArg> = exec_val
            .get("args")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|a| {
                        a.as_str()
                            .or_else(|| a.get("value").and_then(|v| v.as_str()))
                            .map(|s| TaskArg::String(s.to_string()))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let cwd = exec_val
            .get("options")
            .and_then(|o| o.get("cwd"))
            .or_else(|| exec_val.get("cwd"))
            .and_then(|v| v.as_str())
            .map(ToString::to_string);
        let env: Option<HashMap<String, String>> = exec_val
            .get("options")
            .and_then(|o| o.get("env"))
            .or_else(|| exec_val.get("env"))
            .and_then(|v| v.as_object())
            .map(|obj| {
                obj.iter()
                    .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                    .collect()
            });
        let is_process = exec_val.get("process").is_some()
            || exec_val
                .get("kind")
                .and_then(|v| v.as_str())
                .is_some_and(|k| k.eq_ignore_ascii_case("process"))
            || ext_task.task_type.eq_ignore_ascii_case("process");

        let problem_matcher = def_val
            .get("problemMatchers")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(|s| ProblemMatcherEntry::Name(s.to_string())))
                    .collect::<Vec<_>>()
            })
            .filter(|v| !v.is_empty())
            .map(ProblemMatcherField::Multiple);

        let is_background = def_val
            .get("isBackground")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        let Some(cmd_str) = command.filter(|s| !s.trim().is_empty()) else {
            return Err(TaskError::InvalidConfiguration(format!(
                "extension task '{}' has no shell/process command",
                ext_task.name
            )));
        };

        let def = TaskDefinition {
            label: ext_task.name.clone(),
            task_type: Some(if is_process {
                TaskType::Process
            } else {
                TaskType::Shell
            }),
            command: Some(cmd_str),
            args,
            group: None,
            presentation: None,
            problem_matcher,
            is_background: Some(is_background),
            depends_on: None,
            depends_order: None,
            options: Some(TaskOptions {
                cwd,
                env,
                shell: None,
            }),
            run_options: None,
            detail: def_val
                .get("detail")
                .and_then(|v| v.as_str())
                .map(ToString::to_string),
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
        self.spawn_single_task(&temp_cfg, &ext_task.name, ctx)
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

    /// Starts a task by label, resolving its `dependsOn` graph (and rejecting cycles).
    /// Returns `(run_id, initial_started_exec_ids)`.
    pub fn start_task(
        &mut self,
        label: &str,
        ctx: &TaskVariableContext,
    ) -> Result<(String, Vec<String>), TaskError> {
        let cfg = self
            .config
            .as_ref()
            .ok_or_else(|| TaskError::InvalidConfiguration("no tasks.json loaded".to_string()))?
            .clone();

        // Validate DAG + cycles before spawning anything
        let _ = resolve_dependency_order(&cfg, label)?;

        let mut nodes = Vec::new();
        let root_node = build_graph_nodes(&cfg, label, &mut nodes)?;

        self.next_run_seq += 1;
        let run_id = format!("task_run_{}", self.next_run_seq);
        self.last_run_label = Some(label.to_string());

        let mut graph = TaskGraphRun {
            run_id: run_id.clone(),
            root_label: label.to_string(),
            nodes,
            root_node,
            ctx: ctx.clone(),
            finished: false,
            failed: false,
        };

        let started = self.advance_graph_run(&cfg, &mut graph)?;
        if !graph.finished {
            self.graph_runs.push(graph);
        }
        Ok((run_id, started))
    }

    /// Re-runs the most recently started task label.
    pub fn rerun_last(&mut self, ctx: &TaskVariableContext) -> Result<(String, Vec<String>), TaskError> {
        let label = self
            .last_run_label
            .clone()
            .ok_or_else(|| TaskError::UnknownTask("no previously run task".to_string()))?;
        self.start_task(&label, ctx)
    }

    /// Terminates a running task execution and cancels any dependent graph run waiting on it.
    pub fn terminate_execution(&mut self, exec_id: &str) -> Result<(), TaskError> {
        let Some(exec) = self.executions.get_mut(exec_id) else {
            return Err(TaskError::UnknownTask(exec_id.to_string()));
        };
        if exec.status.is_finished() {
            return Ok(());
        }
        terminate_child(&mut exec.child, exec.process_id);
        for handle in exec.reader_handles.drain(..) {
            let _ = handle.join();
        }
        drain_live_buffers(exec);
        exec.status = TaskRunStatus::Terminated;
        exec.background_active = false;
        self.pending_events.push(TaskOutputEvent::TaskEnded {
            exec_id: exec.exec_id.clone(),
            label: exec.label.clone(),
            channel_id: exec.channel_id.clone(),
            status: TaskRunStatus::Terminated,
            exit_code: exec.exit_code,
        });

        for run in &mut self.graph_runs {
            if run.nodes.iter().any(|n| n.exec_id.as_deref() == Some(exec_id)) {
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

    /// Terminates an execution (if still running) and restarts its task label.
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
        self.start_task(&label, ctx)
    }

    /// Polls all active task processes, drains stdout/stderr chunks, evaluates background
    /// patterns & problem matchers, and advances `dependsOn` graphs.
    pub fn poll(&mut self) -> bool {
        let mut any_change = false;
        let ids: Vec<String> = self.execution_order.clone();
        let mut newly_ready_or_failed = false;

        for id in ids {
            let Some(exec) = self.executions.get_mut(&id) else {
                continue;
            };
            if exec.status.is_finished() {
                continue;
            }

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
                    if process_background_lines(exec, &self.problem_matchers, &self.diagnostics) {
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
        for node in &mut run.nodes {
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
            for idx in 0..run.nodes.len() {
                if run.nodes[idx].ready || run.nodes[idx].failed {
                    continue;
                }
                let kind = run.nodes[idx].kind.clone();
                match kind {
                    GraphNodeKind::Wait { order, children } => {
                        let any_failed = children.iter().any(|&c| run.nodes[c].failed);
                        if any_failed {
                            run.nodes[idx].failed = true;
                            progress = true;
                            continue;
                        }
                        let all_ready = children.iter().all(|&c| run.nodes[c].ready);
                        if all_ready {
                            run.nodes[idx].ready = true;
                            progress = true;
                            continue;
                        }
                        match order {
                            DependsOrder::Parallel => {
                                for &c in &children {
                                    if !run.nodes[c].started {
                                        run.nodes[c].started = true;
                                        if let GraphNodeKind::Task { ref label } = run.nodes[c].kind
                                        {
                                            let eid = self.spawn_single_task(cfg, label, &run.ctx)?;
                                            run.nodes[c].exec_id = Some(eid.clone());
                                            started.push(eid);
                                            progress = true;
                                        }
                                    }
                                }
                            }
                            DependsOrder::Sequence => {
                                for &c in &children {
                                    if run.nodes[c].ready {
                                        continue;
                                    }
                                    if !run.nodes[c].started {
                                        run.nodes[c].started = true;
                                        if let GraphNodeKind::Task { ref label } = run.nodes[c].kind
                                        {
                                            let eid = self.spawn_single_task(cfg, label, &run.ctx)?;
                                            run.nodes[c].exec_id = Some(eid.clone());
                                            started.push(eid);
                                            progress = true;
                                        }
                                    }
                                    break;
                                }
                            }
                        }
                    }
                    GraphNodeKind::Task { ref label } => {
                        let deps_ok = if idx > 0 && idx == run.root_node {
                            run.nodes[idx - 1].ready
                        } else {
                            false
                        };
                        let _ = (label, deps_ok);
                    }
                }
            }

            // Check root node readiness/start when dependencies are satisfied
            let root_idx = run.root_node;
            let root_wait_idx = match &run.nodes[root_idx].kind {
                GraphNodeKind::Wait { children, .. } => Some(children.clone()),
                GraphNodeKind::Task { .. } => None,
            };
            if root_wait_idx.is_none() && !run.nodes[root_idx].started {
                let deps_failed = root_idx > 0 && run.nodes[root_idx - 1].failed;
                let deps_ready = root_idx == 0 || run.nodes[root_idx - 1].ready;
                if deps_failed {
                    run.nodes[root_idx].failed = true;
                    run.failed = true;
                    run.finished = true;
                    break;
                }
                if deps_ready {
                    run.nodes[root_idx].started = true;
                    let label = run.root_label.clone();
                    let eid = self.spawn_single_task(cfg, &label, &run.ctx)?;
                    run.nodes[root_idx].exec_id = Some(eid.clone());
                    started.push(eid);
                    progress = true;
                }
            }

            if run.nodes[root_idx].failed {
                run.failed = true;
                run.finished = true;
                break;
            }
            if run.nodes[root_idx].ready {
                run.finished = true;
                break;
            }
            if !progress {
                break;
            }
        }
        Ok(started)
    }

    fn spawn_single_task(
        &mut self,
        cfg: &TasksConfigFile,
        label: &str,
        ctx: &TaskVariableContext,
    ) -> Result<String, TaskError> {
        let task_def = cfg
            .find_task(label)
            .ok_or_else(|| TaskError::UnknownTask(label.to_string()))?;
        let resolved = cfg.resolve_task(task_def, ctx);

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

        let workspace_base = self
            .workspace_root
            .clone()
            .or_else(|| Some(ctx.workspace_folder.clone()))
            .filter(|p| !p.as_os_str().is_empty());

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
            })?;

        let is_shell = resolved
            .task_type
            .as_ref()
            .is_none_or(TaskType::is_shell);

        let mut command = if is_shell {
            build_shell_command(
                cmd_str,
                &resolved.args,
                resolved.options.as_ref().and_then(|o| o.shell.as_ref()),
                self.configured_shell.as_deref(),
            )
        } else {
            let mut cmd = Command::new(cmd_str);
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
        if let Some(ref mgr) = self.env_var_manager {
            if mgr.revision() > 0 {
                let mut combined: HashMap<String, String> = std::env::vars().collect();
                let before = combined.clone();
                mgr.apply_to_env_for_scope(self.workspace_scope.as_deref(), &mut combined);
                for (k, v) in combined {
                    if before.get(&k) != Some(&v) {
                        command.env(k, v);
                    }
                }
            }
        }
        if let Some(env_map) = resolved.options.as_ref().and_then(|o| o.env.as_ref()) {
            for (k, v) in env_map {
                command.env(k, v);
            }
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

        self.next_exec_seq += 1;
        let exec_id = format!("task_exec_{}", self.next_exec_seq);
        let pres = resolved.presentation.clone().unwrap_or_default();
        let panel_kind = pres.panel.unwrap_or_default();
        let channel_id = match panel_kind {
            TaskPanelKind::Shared => format!("task:{}", label),
            TaskPanelKind::Dedicated => format!("task:dedicated:{}", label),
            TaskPanelKind::New => format!("task:{}:{}", label, self.next_exec_seq),
        };
        let channel_name = format!("Task - {}", label);
        let reveal = pres.reveal.unwrap_or_default();
        let clear = pres.clear.unwrap_or(false);
        let focus = pres.focus.unwrap_or(false);
        let echo_line = if pres.echo.unwrap_or(true) {
            Some(format!("> Executing task: {} <\n", format_command_preview(cmd_str, &resolved.args)))
        } else {
            None
        };

        self.pending_events.push(TaskOutputEvent::TaskStarted {
            exec_id: exec_id.clone(),
            label: label.to_string(),
            channel_id: channel_id.clone(),
            channel_name,
            clear,
            reveal,
            focus,
            echo_line,
        });

        let initial_status = if is_bg && active_on_start {
            TaskRunStatus::BackgroundActive
        } else {
            TaskRunStatus::Running
        };

        let exec = RunningTaskExecution {
            exec_id: exec_id.clone(),
            label: label.to_string(),
            channel_id,
            _resolved: resolved,
            status: initial_status,
            process_id: pid,
            exit_code: None,
            output: String::new(),
            background_buffer: String::new(),
            partial_line_scan_offset: 0,
            is_background: is_bg,
            background_active: is_bg && active_on_start,
            background_ready: false,
            problem_count: 0,
            matcher_entries,
            bg_watchers,
            workspace_root: cwd.or(workspace_base),
            live_buffers,
            child: Some(child),
            reader_handles,
        };

        self.execution_order.push(exec_id.clone());
        self.executions.insert(exec_id.clone(), exec);
        Ok(exec_id)
    }
}

fn build_graph_nodes(
    cfg: &TasksConfigFile,
    label: &str,
    nodes: &mut Vec<GraphNodeState>,
) -> Result<usize, TaskError> {
    let task = cfg
        .find_task(label)
        .ok_or_else(|| TaskError::UnknownTask(label.to_string()))?;
    if let Some(deps) = &task.depends_on {
        let dep_labels = deps.labels();
        if !dep_labels.is_empty() {
            let mut dep_roots = Vec::with_capacity(dep_labels.len());
            for dep in dep_labels {
                let child_root = build_graph_nodes(cfg, dep, nodes)?;
                // If child_root is a Wait node, its task node isn't emitted yet: emit task node after Wait
                let child_task_node = if matches!(nodes[child_root].kind, GraphNodeKind::Wait { .. })
                {
                    let idx = nodes.len();
                    nodes.push(GraphNodeState {
                        kind: GraphNodeKind::Task {
                            label: dep.to_string(),
                        },
                        started: false,
                        ready: false,
                        failed: false,
                        exec_id: None,
                    });
                    idx
                } else {
                    child_root
                };
                dep_roots.push(child_task_node);
            }
            let wait_idx = nodes.len();
            nodes.push(GraphNodeState {
                kind: GraphNodeKind::Wait {
                    order: task.depends_order.unwrap_or_default(),
                    children: dep_roots,
                },
                started: false,
                ready: false,
                failed: false,
                exec_id: None,
            });
            let task_idx = nodes.len();
            nodes.push(GraphNodeState {
                kind: GraphNodeKind::Task {
                    label: label.to_string(),
                },
                started: false,
                ready: false,
                failed: false,
                exec_id: None,
            });
            let _ = wait_idx;
            return Ok(task_idx);
        }
    }
    let idx = nodes.len();
    nodes.push(GraphNodeState {
        kind: GraphNodeKind::Task {
            label: label.to_string(),
        },
        started: false,
        ready: false,
        failed: false,
        exec_id: None,
    });
    Ok(idx)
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
        let line = exec.output[exec.partial_line_scan_offset..end]
            .trim_end_matches('\r')
            .to_string();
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
}
