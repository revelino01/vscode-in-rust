//! VS Code `tasks.json` `inputs` (`promptString`, `pickString`, `command`) and `${command:...}`
//! resolution, with password masking and `reevaluateOnRerun` caching.

use crate::tasks::engine::{collect_dynamic_var_refs, DynamicVarRef};
use crate::tasks::{TaskDefinition, TaskError};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum TaskPickOption {
    Plain(String),
    Labeled { label: String, value: String },
}

impl TaskPickOption {
    pub fn label(&self) -> &str {
        match self {
            Self::Plain(s) => s.as_str(),
            Self::Labeled { label, .. } => label.as_str(),
        }
    }

    pub fn value(&self) -> &str {
        match self {
            Self::Plain(s) => s.as_str(),
            Self::Labeled { value, .. } => value.as_str(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TaskInputType {
    PromptString,
    PickString,
    Command,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskInputDefinition {
    pub id: String,
    #[serde(rename = "type")]
    pub input_type: TaskInputType,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub default: Option<String>,
    #[serde(default)]
    pub password: Option<bool>,
    #[serde(default)]
    pub options: Vec<TaskPickOption>,
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub args: Option<Value>,
}

/// Trait allowing `p7-wiring` (or CI tests) to resolve interactive `promptString`, `pickString`,
/// and `${command:...}` / `command` input variables cleanly without touching workbench chrome.
pub trait TaskInputResolver: Send + Sync {
    fn resolve_prompt(
        &self,
        id: &str,
        description: Option<&str>,
        default: Option<&str>,
        password: bool,
    ) -> Result<Option<String>, String>;

    fn resolve_pick(
        &self,
        id: &str,
        description: Option<&str>,
        options: &[TaskPickOption],
        default: Option<&str>,
    ) -> Result<Option<String>, String>;

    fn resolve_command(
        &self,
        command_id: &str,
        args: Option<&Value>,
    ) -> Result<Option<String>, String>;
}

/// Deterministic in-memory resolver for unit/headless CI tests.
/// Uses pre-seeded answers first, then falls back to `default` (or the first pick option).
#[derive(Debug, Clone, Default)]
pub struct HeadlessTaskInputResolver {
    pub inputs: HashMap<String, String>,
    pub commands: HashMap<String, String>,
    pub cancelled_ids: HashSet<String>,
}

impl HeadlessTaskInputResolver {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_input(mut self, id: impl Into<String>, value: impl Into<String>) -> Self {
        self.inputs.insert(id.into(), value.into());
        self
    }

    pub fn with_command(mut self, command_id: impl Into<String>, value: impl Into<String>) -> Self {
        self.commands.insert(command_id.into(), value.into());
        self
    }

    pub fn with_cancelled(mut self, id: impl Into<String>) -> Self {
        self.cancelled_ids.insert(id.into());
        self
    }
}

impl TaskInputResolver for HeadlessTaskInputResolver {
    fn resolve_prompt(
        &self,
        id: &str,
        _description: Option<&str>,
        default: Option<&str>,
        _password: bool,
    ) -> Result<Option<String>, String> {
        if self.cancelled_ids.contains(id) {
            return Ok(None);
        }
        if let Some(v) = self.inputs.get(id) {
            return Ok(Some(v.clone()));
        }
        Ok(default.map(ToString::to_string))
    }

    fn resolve_pick(
        &self,
        id: &str,
        _description: Option<&str>,
        options: &[TaskPickOption],
        default: Option<&str>,
    ) -> Result<Option<String>, String> {
        if self.cancelled_ids.contains(id) {
            return Ok(None);
        }
        if let Some(v) = self.inputs.get(id) {
            // Allow matching by either option label or option value.
            if let Some(opt) = options.iter().find(|o| o.value() == v || o.label() == v) {
                return Ok(Some(opt.value().to_string()));
            }
            return Ok(Some(v.clone()));
        }
        if let Some(def) = default {
            if let Some(opt) = options
                .iter()
                .find(|o| o.value() == def || o.label() == def)
            {
                return Ok(Some(opt.value().to_string()));
            }
            return Ok(Some(def.to_string()));
        }
        Ok(options.first().map(|o| o.value().to_string()))
    }

    fn resolve_command(
        &self,
        command_id: &str,
        _args: Option<&Value>,
    ) -> Result<Option<String>, String> {
        if self.cancelled_ids.contains(command_id) {
            return Ok(None);
        }
        Ok(self.commands.get(command_id).cloned())
    }
}

type PromptCallback =
    Arc<dyn Fn(&str, Option<&str>, Option<&str>, bool) -> Result<Option<String>, String> + Send + Sync>;
type PickCallback = Arc<
    dyn Fn(&str, Option<&str>, &[TaskPickOption], Option<&str>) -> Result<Option<String>, String>
        + Send
        + Sync,
>;
type CommandCallback =
    Arc<dyn Fn(&str, Option<&Value>) -> Result<Option<String>, String> + Send + Sync>;

/// Callback-based resolver enabling `p7-wiring` to connect `TaskRunner` directly to
/// `PromptOverlay`, `CommandPalette`, and workbench command execution.
#[derive(Clone, Default)]
pub struct CallbackTaskInputResolver {
    on_prompt: Option<PromptCallback>,
    on_pick: Option<PickCallback>,
    on_command: Option<CommandCallback>,
}

impl CallbackTaskInputResolver {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_prompt<F>(mut self, f: F) -> Self
    where
        F: Fn(&str, Option<&str>, Option<&str>, bool) -> Result<Option<String>, String>
            + Send
            + Sync
            + 'static,
    {
        self.on_prompt = Some(Arc::new(f));
        self
    }

    pub fn with_pick<F>(mut self, f: F) -> Self
    where
        F: Fn(&str, Option<&str>, &[TaskPickOption], Option<&str>) -> Result<Option<String>, String>
            + Send
            + Sync
            + 'static,
    {
        self.on_pick = Some(Arc::new(f));
        self
    }

    pub fn with_command<F>(mut self, f: F) -> Self
    where
        F: Fn(&str, Option<&Value>) -> Result<Option<String>, String> + Send + Sync + 'static,
    {
        self.on_command = Some(Arc::new(f));
        self
    }
}

impl TaskInputResolver for CallbackTaskInputResolver {
    fn resolve_prompt(
        &self,
        id: &str,
        description: Option<&str>,
        default: Option<&str>,
        password: bool,
    ) -> Result<Option<String>, String> {
        if let Some(cb) = &self.on_prompt {
            cb(id, description, default, password)
        } else {
            Ok(default.map(ToString::to_string))
        }
    }

    fn resolve_pick(
        &self,
        id: &str,
        description: Option<&str>,
        options: &[TaskPickOption],
        default: Option<&str>,
    ) -> Result<Option<String>, String> {
        if let Some(cb) = &self.on_pick {
            cb(id, description, options, default)
        } else {
            Ok(default
                .map(ToString::to_string)
                .or_else(|| options.first().map(|o| o.value().to_string())))
        }
    }

    fn resolve_command(
        &self,
        command_id: &str,
        args: Option<&Value>,
    ) -> Result<Option<String>, String> {
        if let Some(cb) = &self.on_command {
            cb(command_id, args)
        } else {
            Ok(None)
        }
    }
}

/// Resolved `${input:...}` and `${command:...}` values for a single task execution,
/// along with any password values that must be masked from terminal echo banners.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResolvedTaskInputs {
    pub input_values: HashMap<String, String>,
    pub command_values: HashMap<String, String>,
    pub secret_values: Vec<String>,
}

impl ResolvedTaskInputs {
    pub fn mask_secrets(&self, text: &str) -> String {
        let mut out = text.to_string();
        for secret in &self.secret_values {
            if !secret.is_empty() {
                out = out.replace(secret, "********");
            }
        }
        out
    }
}

/// Scans all string fields of a `TaskDefinition` for `${input:...}` and `${command:...}` tokens.
pub fn collect_task_dynamic_refs(task: &TaskDefinition) -> Vec<DynamicVarRef> {
    let mut refs = Vec::new();
    if let Some(cmd) = &task.command {
        collect_dynamic_var_refs(cmd, &mut refs);
    }
    for arg in &task.args {
        collect_dynamic_var_refs(arg.value(), &mut refs);
    }
    if let Some(opts) = &task.options {
        if let Some(cwd) = &opts.cwd {
            collect_dynamic_var_refs(cwd, &mut refs);
        }
        if let Some(env) = &opts.env {
            let mut keys: Vec<&String> = env.keys().collect();
            keys.sort();
            for k in keys {
                collect_dynamic_var_refs(&env[k], &mut refs);
            }
        }
        if let Some(shell) = &opts.shell {
            if let Some(exe) = &shell.executable {
                collect_dynamic_var_refs(exe, &mut refs);
            }
            if let Some(sargs) = &shell.args {
                for a in sargs {
                    collect_dynamic_var_refs(a, &mut refs);
                }
            }
        }
    }
    for val in task.extra.values() {
        collect_json_value_refs(val, &mut refs);
    }
    refs
}

fn collect_json_value_refs(val: &Value, out: &mut Vec<DynamicVarRef>) {
    let mut stack: Vec<(&Value, usize)> = vec![(val, 0)];
    while let Some((cur, depth)) = stack.pop() {
        if depth > 64 {
            continue;
        }
        match cur {
            Value::String(s) => collect_dynamic_var_refs(s, out),
            Value::Array(arr) => {
                for item in arr.iter().rev() {
                    stack.push((item, depth + 1));
                }
            }
            Value::Object(map) => {
                let mut keys: Vec<&String> = map.keys().collect();
                keys.sort();
                for k in keys.into_iter().rev() {
                    stack.push((&map[k], depth + 1));
                }
            }
            _ => {}
        }
    }
}

/// Resolves every `${input:...}` and `${command:...}` referenced by `task` against
/// `input_defs`, existing pre-populated overrides, and an optional interactive `resolver`.
pub fn resolve_inputs_for_task(
    task: &TaskDefinition,
    input_defs: &[TaskInputDefinition],
    preset_inputs: &HashMap<String, String>,
    preset_commands: &HashMap<String, String>,
    resolver: Option<&dyn TaskInputResolver>,
) -> Result<ResolvedTaskInputs, TaskError> {
    let defs_by_id: HashMap<&str, &TaskInputDefinition> =
        input_defs.iter().map(|d| (d.id.as_str(), d)).collect();
    let refs = collect_task_dynamic_refs(task);
    let mut resolved = ResolvedTaskInputs::default();

    for r in refs {
        match r {
            DynamicVarRef::Input(id) => {
                let def_opt = defs_by_id.get(id.as_str()).copied();
                let is_password = def_opt
                    .and_then(|d| d.password)
                    .unwrap_or(false);
                if let Some(val) = preset_inputs.get(&id) {
                    if is_password && !val.is_empty() {
                        resolved.secret_values.push(val.clone());
                    }
                    resolved.input_values.insert(id, val.clone());
                    continue;
                }
                let Some(def) = def_opt else {
                    return Err(TaskError::InvalidConfiguration(format!(
                        "undefined task input variable '${{input:{id}}}'"
                    )));
                };
                let answer = match def.input_type {
                    TaskInputType::PromptString => {
                        if let Some(res) = resolver {
                            res.resolve_prompt(
                                &def.id,
                                def.description.as_deref(),
                                def.default.as_deref(),
                                is_password,
                            )
                            .map_err(TaskError::InvalidConfiguration)?
                        } else {
                            def.default.clone()
                        }
                    }
                    TaskInputType::PickString => {
                        if def.options.is_empty() && def.default.is_none() {
                            return Err(TaskError::InvalidConfiguration(format!(
                                "pickString input '{}' has no options",
                                def.id
                            )));
                        }
                        if let Some(res) = resolver {
                            res.resolve_pick(
                                &def.id,
                                def.description.as_deref(),
                                &def.options,
                                def.default.as_deref(),
                            )
                            .map_err(TaskError::InvalidConfiguration)?
                        } else {
                            def.default
                                .as_deref()
                                .and_then(|d| {
                                    def.options
                                        .iter()
                                        .find(|o| o.value() == d || o.label() == d)
                                        .map(|o| o.value().to_string())
                                        .or_else(|| Some(d.to_string()))
                                })
                                .or_else(|| def.options.first().map(|o| o.value().to_string()))
                        }
                    }
                    TaskInputType::Command => {
                        let cmd_id = def.command.as_deref().ok_or_else(|| {
                            TaskError::InvalidConfiguration(format!(
                                "command input '{}' is missing `command` field",
                                def.id
                            ))
                        })?;
                        if let Some(preset) = preset_commands.get(cmd_id) {
                            Some(preset.clone())
                        } else if let Some(res) = resolver {
                            res.resolve_command(cmd_id, def.args.as_ref())
                                .map_err(TaskError::InvalidConfiguration)?
                        } else {
                            def.default.clone()
                        }
                    }
                };

                let Some(value) = answer else {
                    return Err(TaskError::InvalidConfiguration(format!(
                        "task input '{}' was cancelled or unresolved",
                        def.id
                    )));
                };
                if is_password && !value.is_empty() {
                    resolved.secret_values.push(value.clone());
                }
                resolved.input_values.insert(id, value);
            }
            DynamicVarRef::Command(cmd_id) => {
                if let Some(val) = preset_commands.get(&cmd_id) {
                    resolved.command_values.insert(cmd_id, val.clone());
                    continue;
                }
                if let Some(res) = resolver {
                    if let Some(val) = res
                        .resolve_command(&cmd_id, None)
                        .map_err(TaskError::InvalidConfiguration)?
                    {
                        resolved.command_values.insert(cmd_id, val);
                    }
                }
            }
        }
    }

    Ok(resolved)
}
