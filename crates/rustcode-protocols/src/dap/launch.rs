//! VS Code `.vscode/launch.json` JSONC parser, multi-root discovery, compounds,
//! interactive inputs, and complete `${...}` variable expander.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use thiserror::Error;

/// Errors produced when loading, stripping JSONC, or validating `.vscode/launch.json`.
#[derive(Debug, Error)]
pub enum LaunchConfigError {
    #[error("I/O error reading launch.json: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid JSONC syntax: {0}")]
    InvalidJsonc(String),
    #[error("invalid launch.json JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("invalid launch configuration: {0}")]
    InvalidConfiguration(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LaunchRequestKind {
    Launch,
    Attach,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct LaunchPresentation {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hidden: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order: Option<i32>,
}

/// A single entry inside `.vscode/launch.json`'s `"configurations"` array.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LaunchConfiguration {
    pub name: String,
    #[serde(rename = "type")]
    pub adapter_type: String,
    pub request: String,
    // Unset attributes are left out of the DAP `launch` arguments: adapters such as debugpy
    // reject `"program": null` for a module launch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default)]
    pub env: HashMap<String, String>,
    #[serde(default, rename = "stopOnEntry", skip_serializing_if = "Option::is_none")]
    pub stop_on_entry: Option<bool>,
    #[serde(default, rename = "preLaunchTask", skip_serializing_if = "Option::is_none")]
    pub pre_launch_task: Option<String>,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, Value>,
}

impl LaunchConfiguration {
    pub fn request_kind(&self) -> Option<LaunchRequestKind> {
        match self.request.as_str() {
            "launch" => Some(LaunchRequestKind::Launch),
            "attach" => Some(LaunchRequestKind::Attach),
            _ => None,
        }
    }

    /// Returns the optional `postDebugTask` task name configured on this launch entry.
    pub fn post_debug_task(&self) -> Option<&str> {
        self.extra.get("postDebugTask").and_then(|v| v.as_str())
    }

    /// Sets or clears `postDebugTask` on this launch entry.
    pub fn set_post_debug_task(&mut self, task: Option<String>) {
        match task {
            Some(t) => {
                self.extra
                    .insert("postDebugTask".to_string(), Value::String(t));
            }
            None => {
                self.extra.remove("postDebugTask");
            }
        }
    }

    /// Returns a copy of this configuration with all VS Code variables (`${workspaceFolder}`,
    /// `${file}`, `${relativeFile}`, `${lineNumber}`, `${selectedText}`, `${env:VAR}`,
    /// `${config:KEY}`, `${input:ID}`, `${command:ID}`, etc.) expanded.
    pub fn resolve(&self, ctx: &LaunchVariableContext) -> Self {
        let mut resolved = self.clone();
        resolved.program = self
            .program
            .as_deref()
            .map(|s| expand_launch_variables(s, ctx));
        resolved.args = self
            .args
            .iter()
            .map(|a| expand_launch_variables(a, ctx))
            .collect();
        resolved.cwd = self
            .cwd
            .as_deref()
            .map(|s| expand_launch_variables(s, ctx));
        resolved.env = self
            .env
            .iter()
            .map(|(k, v)| (k.clone(), expand_launch_variables(v, ctx)))
            .collect();
        resolved.pre_launch_task = self
            .pre_launch_task
            .as_deref()
            .map(|s| expand_launch_variables(s, ctx));
        resolved.extra = self
            .extra
            .iter()
            .map(|(k, v)| (k.clone(), expand_value_variables(v, ctx)))
            .collect();
        resolved
    }

    /// Collects all `${input:<id>}` IDs referenced anywhere in this configuration.
    pub fn referenced_input_ids(&self) -> Vec<String> {
        let mut ids = Vec::new();
        if let Some(p) = &self.program {
            collect_input_refs_str(p, &mut ids);
        }
        for a in &self.args {
            collect_input_refs_str(a, &mut ids);
        }
        if let Some(c) = &self.cwd {
            collect_input_refs_str(c, &mut ids);
        }
        for v in self.env.values() {
            collect_input_refs_str(v, &mut ids);
        }
        if let Some(t) = &self.pre_launch_task {
            collect_input_refs_str(t, &mut ids);
        }
        for v in self.extra.values() {
            collect_input_refs_value(v, &mut ids);
        }
        ids
    }
}

/// Target reference inside a compound launch configuration's `"configurations"` array.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum CompoundConfigRef {
    Name(String),
    FolderScoped {
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        folder: Option<String>,
    },
}

impl CompoundConfigRef {
    pub fn name(&self) -> &str {
        match self {
            Self::Name(n) => n,
            Self::FolderScoped { name, .. } => name,
        }
    }

    pub fn folder(&self) -> Option<&str> {
        match self {
            Self::Name(_) => None,
            Self::FolderScoped { folder, .. } => folder.as_deref(),
        }
    }
}

/// Multi-session compound launch configuration (`"compounds"` in `launch.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompoundConfiguration {
    pub name: String,
    #[serde(default)]
    pub configurations: Vec<CompoundConfigRef>,
    #[serde(default, rename = "preLaunchTask", skip_serializing_if = "Option::is_none")]
    pub pre_launch_task: Option<String>,
    #[serde(default, rename = "stopAll")]
    pub stop_all: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presentation: Option<LaunchPresentation>,
}

/// Option entry inside a `pickString` launch input.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum PickStringOption {
    Simple(String),
    Labeled { label: String, value: String },
}

impl PickStringOption {
    pub fn label(&self) -> &str {
        match self {
            Self::Simple(s) => s,
            Self::Labeled { label, .. } => label,
        }
    }

    pub fn value(&self) -> &str {
        match self {
            Self::Simple(s) => s,
            Self::Labeled { value, .. } => value,
        }
    }
}

/// Interactive input variable definition inside `"inputs"` of `launch.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum LaunchInput {
    #[serde(rename = "promptString")]
    PromptString {
        id: String,
        #[serde(default)]
        description: Option<String>,
        #[serde(default)]
        default: Option<String>,
        #[serde(default)]
        password: bool,
    },
    #[serde(rename = "pickString")]
    PickString {
        id: String,
        #[serde(default)]
        description: Option<String>,
        #[serde(default)]
        options: Vec<PickStringOption>,
        #[serde(default)]
        default: Option<String>,
    },
    #[serde(rename = "command")]
    Command {
        id: String,
        command: String,
        #[serde(default)]
        args: Option<Value>,
    },
}

impl LaunchInput {
    pub fn id(&self) -> &str {
        match self {
            Self::PromptString { id, .. }
            | Self::PickString { id, .. }
            | Self::Command { id, .. } => id,
        }
    }

    pub fn default_value(&self) -> Option<&str> {
        match self {
            Self::PromptString { default, .. } | Self::PickString { default, .. } => {
                default.as_deref()
            }
            Self::Command { .. } => None,
        }
    }
}

/// Top-level `.vscode/launch.json` document.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct LaunchConfigFile {
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub configurations: Vec<LaunchConfiguration>,
    #[serde(default)]
    pub compounds: Vec<CompoundConfiguration>,
    #[serde(default)]
    pub inputs: Vec<LaunchInput>,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, Value>,
}

/// Resolved launch session plan produced from a [`CompoundConfiguration`].
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedCompoundLaunch {
    pub name: String,
    pub pre_launch_task: Option<String>,
    pub stop_all: bool,
    pub sessions: Vec<(Option<PathBuf>, LaunchConfiguration)>,
}

/// Per-folder discovered launch configuration file in a multi-root workspace.
#[derive(Debug, Clone, PartialEq)]
pub struct FolderLaunchConfigs {
    pub folder_name: String,
    pub folder_path: PathBuf,
    pub config_file: LaunchConfigFile,
}

impl LaunchConfigFile {
    /// Expands variables across all configurations in the file, using any `inputs` defaults
    /// when not explicitly overridden in `ctx`.
    pub fn resolve(&self, ctx: &LaunchVariableContext) -> Self {
        let mut effective_ctx = ctx.clone();
        for input in &self.inputs {
            if !effective_ctx.input_values.contains_key(input.id()) {
                if let Some(def) = input.default_value() {
                    effective_ctx
                        .input_values
                        .insert(input.id().to_string(), def.to_string());
                } else if let LaunchInput::Command { id, command, .. } = input {
                    if let Some(cmd_val) = effective_ctx.resolve_command(command) {
                        effective_ctx.input_values.insert(id.clone(), cmd_val);
                    }
                }
            }
        }
        Self {
            version: self.version.clone(),
            configurations: self
                .configurations
                .iter()
                .map(|c| c.resolve(&effective_ctx))
                .collect(),
            compounds: self.compounds.clone(),
            inputs: self.inputs.clone(),
            extra: self.extra.clone(),
        }
    }

    pub fn find_configuration(&self, name: &str) -> Option<&LaunchConfiguration> {
        self.configurations.iter().find(|c| c.name == name)
    }

    pub fn find_compound(&self, name: &str) -> Option<&CompoundConfiguration> {
        self.compounds.iter().find(|c| c.name == name)
    }

    pub fn find_input(&self, id: &str) -> Option<&LaunchInput> {
        self.inputs.iter().find(|i| i.id() == id)
    }

    /// Resolves a named compound configuration into concrete `(folder_path, LaunchConfiguration)`
    /// session targets across this file and any sibling multi-root workspace folders.
    pub fn resolve_compound(
        &self,
        compound_name: &str,
        owner_folder: Option<&Path>,
        workspace_folders: &[FolderLaunchConfigs],
    ) -> Result<ResolvedCompoundLaunch, LaunchConfigError> {
        let compound = self.find_compound(compound_name).ok_or_else(|| {
            LaunchConfigError::InvalidConfiguration(format!(
                "compound configuration '{}' not found",
                compound_name
            ))
        })?;

        let mut sessions = Vec::with_capacity(compound.configurations.len());
        for target in &compound.configurations {
            if let Some(folder_name) = target.folder() {
                let folder = workspace_folders
                    .iter()
                    .find(|f| f.folder_name == folder_name)
                    .ok_or_else(|| {
                        LaunchConfigError::InvalidConfiguration(format!(
                            "compound '{}' references unknown folder '{}'",
                            compound_name, folder_name
                        ))
                    })?;
                let cfg = folder
                    .config_file
                    .find_configuration(target.name())
                    .ok_or_else(|| {
                        LaunchConfigError::InvalidConfiguration(format!(
                            "compound '{}' references missing config '{}' in folder '{}'",
                            compound_name,
                            target.name(),
                            folder_name
                        ))
                    })?;
                sessions.push((Some(folder.folder_path.clone()), cfg.clone()));
            } else if let Some(cfg) = self.find_configuration(target.name()) {
                sessions.push((owner_folder.map(Path::to_path_buf), cfg.clone()));
            } else {
                // Search across all multi-root folders if not found locally
                let found = workspace_folders.iter().find_map(|f| {
                    f.config_file
                        .find_configuration(target.name())
                        .map(|c| (Some(f.folder_path.clone()), c.clone()))
                });
                match found {
                    Some(pair) => sessions.push(pair),
                    None => {
                        return Err(LaunchConfigError::InvalidConfiguration(format!(
                            "compound '{}' references unknown configuration '{}'",
                            compound_name,
                            target.name()
                        )));
                    }
                }
            }
        }

        Ok(ResolvedCompoundLaunch {
            name: compound.name.clone(),
            pre_launch_task: compound.pre_launch_task.clone(),
            stop_all: compound.stop_all,
            sessions,
        })
    }
}

pub type DynamicVarResolver = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// Context used for expanding all VS Code launch configuration `${...}` variables.
#[derive(Clone, Default)]
pub struct LaunchVariableContext {
    pub workspace_folder: PathBuf,
    pub active_file: Option<PathBuf>,
    pub env_overrides: HashMap<String, String>,
    pub workspace_folders: HashMap<String, PathBuf>,
    pub file_workspace_folder: Option<PathBuf>,
    pub cwd: Option<PathBuf>,
    pub line_number: Option<u32>,
    pub selected_text: Option<String>,
    pub exec_path: Option<PathBuf>,
    pub config_values: HashMap<String, String>,
    pub input_values: HashMap<String, String>,
    pub command_values: HashMap<String, String>,
    pub input_resolver: Option<DynamicVarResolver>,
    pub command_resolver: Option<DynamicVarResolver>,
}

impl std::fmt::Debug for LaunchVariableContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LaunchVariableContext")
            .field("workspace_folder", &self.workspace_folder)
            .field("active_file", &self.active_file)
            .field("env_overrides", &self.env_overrides)
            .field("workspace_folders", &self.workspace_folders)
            .field("file_workspace_folder", &self.file_workspace_folder)
            .field("cwd", &self.cwd)
            .field("line_number", &self.line_number)
            .field("selected_text", &self.selected_text)
            .field("exec_path", &self.exec_path)
            .field("config_values", &self.config_values)
            .field("input_values", &self.input_values)
            .field("command_values", &self.command_values)
            .finish()
    }
}

impl LaunchVariableContext {
    pub fn new(workspace_folder: impl Into<PathBuf>) -> Self {
        Self {
            workspace_folder: workspace_folder.into(),
            ..Default::default()
        }
    }

    pub fn with_active_file(mut self, file: impl Into<PathBuf>) -> Self {
        self.active_file = Some(file.into());
        self
    }

    pub fn with_env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env_overrides.insert(key.into(), value.into());
        self
    }

    pub fn with_workspace_folder(
        mut self,
        name: impl Into<String>,
        path: impl Into<PathBuf>,
    ) -> Self {
        self.workspace_folders.insert(name.into(), path.into());
        self
    }

    pub fn with_file_workspace_folder(mut self, folder: impl Into<PathBuf>) -> Self {
        self.file_workspace_folder = Some(folder.into());
        self
    }

    pub fn with_cwd(mut self, cwd: impl Into<PathBuf>) -> Self {
        self.cwd = Some(cwd.into());
        self
    }

    pub fn with_line_number(mut self, line: u32) -> Self {
        self.line_number = Some(line);
        self
    }

    pub fn with_selected_text(mut self, text: impl Into<String>) -> Self {
        self.selected_text = Some(text.into());
        self
    }

    pub fn with_exec_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.exec_path = Some(path.into());
        self
    }

    pub fn with_config(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.config_values.insert(key.into(), value.into());
        self
    }

    pub fn with_input(mut self, id: impl Into<String>, value: impl Into<String>) -> Self {
        self.input_values.insert(id.into(), value.into());
        self
    }

    pub fn with_command_value(mut self, id: impl Into<String>, value: impl Into<String>) -> Self {
        self.command_values.insert(id.into(), value.into());
        self
    }

    pub fn with_input_resolver<F>(mut self, resolver: F) -> Self
    where
        F: Fn(&str) -> Option<String> + Send + Sync + 'static,
    {
        self.input_resolver = Some(Arc::new(resolver));
        self
    }

    pub fn with_command_resolver<F>(mut self, resolver: F) -> Self
    where
        F: Fn(&str) -> Option<String> + Send + Sync + 'static,
    {
        self.command_resolver = Some(Arc::new(resolver));
        self
    }

    fn resolve_command(&self, id: &str) -> Option<String> {
        if let Some(val) = self.command_values.get(id) {
            return Some(val.clone());
        }
        self.command_resolver.as_ref().and_then(|f| f(id))
    }

    fn effective_file_workspace_folder(&self) -> &Path {
        if let Some(ref f) = self.file_workspace_folder {
            return f.as_path();
        }
        if let Some(ref active) = self.active_file {
            for folder in self.workspace_folders.values() {
                if active.starts_with(folder) {
                    return folder.as_path();
                }
            }
        }
        self.workspace_folder.as_path()
    }
}

/// Strips JSONC `//` line comments, `/* ... */` block comments, and trailing commas
/// without altering string literals (including URLs like `"http://..."`).
pub fn strip_jsonc(input: &str) -> Result<String, LaunchConfigError> {
    let input = input.strip_prefix('\u{FEFF}').unwrap_or(input);
    let without_comments = strip_jsonc_comments(input)?;
    Ok(strip_trailing_commas(&without_comments))
}

fn strip_jsonc_comments(input: &str) -> Result<String, LaunchConfigError> {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    let mut in_string = false;
    let mut escaped = false;

    while i < bytes.len() {
        let ch = input[i..].chars().next().ok_or_else(|| {
            LaunchConfigError::InvalidJsonc("unexpected end of UTF-8 stream".to_string())
        })?;
        let ch_len = ch.len_utf8();

        if in_string {
            out.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            i += ch_len;
            continue;
        }

        if ch == '"' {
            in_string = true;
            out.push('"');
            i += 1;
            continue;
        }

        if ch == '/' && i + 1 < bytes.len() {
            let next = bytes[i + 1];
            if next == b'/' {
                i += 2;
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            if next == b'*' {
                i += 2;
                let mut closed = false;
                while i < bytes.len() {
                    if bytes[i] == b'*' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                        i += 2;
                        closed = true;
                        break;
                    }
                    if bytes[i] == b'\n' {
                        out.push('\n');
                    }
                    i += 1;
                }
                if !closed {
                    return Err(LaunchConfigError::InvalidJsonc(
                        "unterminated /* ... */ block comment".to_string(),
                    ));
                }
                continue;
            }
        }

        out.push(ch);
        i += ch_len;
    }

    Ok(out)
}

fn strip_trailing_commas(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    let mut in_string = false;
    let mut escaped = false;

    while i < bytes.len() {
        let ch = match input[i..].chars().next() {
            Some(c) => c,
            None => break,
        };
        let ch_len = ch.len_utf8();

        if in_string {
            out.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            i += ch_len;
            continue;
        }

        if ch == '"' {
            in_string = true;
            out.push('"');
            i += 1;
            continue;
        }

        if ch == ',' {
            let mut j = i + 1;
            while j < bytes.len() && matches!(bytes[j], b' ' | b'\t' | b'\r' | b'\n') {
                j += 1;
            }
            if j < bytes.len() && matches!(bytes[j], b'}' | b']') {
                i += 1;
                continue;
            }
        }

        out.push(ch);
        i += ch_len;
    }

    out
}

/// Parses JSONC `launch.json` text into a validated `LaunchConfigFile`.
pub fn parse_launch_json(content: &str) -> Result<LaunchConfigFile, LaunchConfigError> {
    let cleaned = strip_jsonc(content)?;
    let parsed: LaunchConfigFile = serde_json::from_str(&cleaned)?;
    validate_launch_config_file(&parsed)?;
    Ok(parsed)
}

fn validate_launch_config_file(parsed: &LaunchConfigFile) -> Result<(), LaunchConfigError> {
    for cfg in &parsed.configurations {
        if cfg.name.trim().is_empty() {
            return Err(LaunchConfigError::InvalidConfiguration(
                "configuration `name` cannot be empty".to_string(),
            ));
        }
        if cfg.adapter_type.trim().is_empty() {
            return Err(LaunchConfigError::InvalidConfiguration(format!(
                "configuration `{}` has empty `type`",
                cfg.name
            )));
        }
        if cfg.request != "launch" && cfg.request != "attach" {
            return Err(LaunchConfigError::InvalidConfiguration(format!(
                "configuration `{}` has invalid `request`: `{}` (expected `launch` or `attach`)",
                cfg.name, cfg.request
            )));
        }
    }

    for cmp in &parsed.compounds {
        if cmp.name.trim().is_empty() {
            return Err(LaunchConfigError::InvalidConfiguration(
                "compound `name` cannot be empty".to_string(),
            ));
        }
        if cmp.configurations.is_empty() {
            return Err(LaunchConfigError::InvalidConfiguration(format!(
                "compound `{}` must reference at least one configuration",
                cmp.name
            )));
        }
    }

    let mut seen_input_ids = std::collections::HashSet::new();
    for input in &parsed.inputs {
        if input.id().trim().is_empty() {
            return Err(LaunchConfigError::InvalidConfiguration(
                "input `id` cannot be empty".to_string(),
            ));
        }
        if !seen_input_ids.insert(input.id()) {
            return Err(LaunchConfigError::InvalidConfiguration(format!(
                "duplicate launch input id `{}`",
                input.id()
            )));
        }
    }

    Ok(())
}

/// Loads and parses `<workspace_root>/.vscode/launch.json`.
pub fn load_launch_json(workspace_root: &Path) -> Result<LaunchConfigFile, LaunchConfigError> {
    let path = workspace_root.join(".vscode").join("launch.json");
    let content = std::fs::read_to_string(path)?;
    parse_launch_json(&content)
}

/// Discovers `.vscode/launch.json` files across all workspace folders in a multi-root workspace.
pub fn discover_workspace_launch_configs(folders: &[PathBuf]) -> Vec<FolderLaunchConfigs> {
    let mut results = Vec::new();
    for folder in folders {
        let launch_path = folder.join(".vscode").join("launch.json");
        if !launch_path.is_file() {
            continue;
        }
        if let Ok(config_file) = load_launch_json(folder) {
            let folder_name = folder
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| folder.to_string_lossy().into_owned());
            results.push(FolderLaunchConfigs {
                folder_name,
                folder_path: folder.clone(),
                config_file,
            });
        }
    }
    results
}

/// Parses an embedded `"launch"` section from a multi-root `.code-workspace` JSONC file.
pub fn parse_code_workspace_launch(
    jsonc: &str,
) -> Result<Option<LaunchConfigFile>, LaunchConfigError> {
    let cleaned = strip_jsonc(jsonc)?;
    let root: Value = serde_json::from_str(&cleaned)?;
    let Some(launch_val) = root.get("launch") else {
        return Ok(None);
    };
    if launch_val.is_null() {
        return Ok(None);
    }
    let parsed: LaunchConfigFile = serde_json::from_value(launch_val.clone())?;
    validate_launch_config_file(&parsed)?;
    Ok(Some(parsed))
}

/// Expands all VS Code launch variables (`${workspaceFolder}`, `${workspaceFolderBasename}`,
/// `${file}`, `${fileWorkspaceFolder}`, `${relativeFile}`, `${relativeFileDirname}`,
/// `${fileBasename}`, `${fileBasenameNoExtension}`, `${fileDirname}`, `${fileExtname}`,
/// `${cwd}`, `${lineNumber}`, `${selectedText}`, `${execPath}`, `${pathSeparator}`,
/// `${env:VAR}`, `${config:KEY}`, `${input:ID}`, `${command:ID}`).
pub fn expand_launch_variables(input: &str, ctx: &LaunchVariableContext) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;

    while let Some(start) = rest.find("${") {
        out.push_str(&rest[..start]);
        let after_open = &rest[start + 2..];
        if let Some(end) = after_open.find('}') {
            let var_name = &after_open[..end];
            if let Some(replacement) = resolve_variable(var_name, ctx) {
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

fn relative_path_str(file: &Path, root: &Path) -> String {
    file.strip_prefix(root)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| file.to_string_lossy().into_owned())
}

fn resolve_variable(name: &str, ctx: &LaunchVariableContext) -> Option<String> {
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
        "fileWorkspaceFolder" => Some(
            ctx.effective_file_workspace_folder()
                .to_string_lossy()
                .into_owned(),
        ),
        "relativeFile" => Some(
            ctx.active_file
                .as_ref()
                .map(|p| relative_path_str(p, ctx.effective_file_workspace_folder()))
                .unwrap_or_default(),
        ),
        "relativeFileDirname" => Some(
            ctx.active_file
                .as_ref()
                .and_then(|p| p.parent())
                .map(|dir| {
                    let root = ctx.effective_file_workspace_folder();
                    if dir == root {
                        String::new()
                    } else {
                        relative_path_str(dir, root)
                    }
                })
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
        "cwd" => Some(
            ctx.cwd
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned())
                .or_else(|| {
                    std::env::current_dir()
                        .ok()
                        .map(|p| p.to_string_lossy().into_owned())
                })
                .unwrap_or_else(|| ctx.workspace_folder.to_string_lossy().into_owned()),
        ),
        "lineNumber" => Some(ctx.line_number.unwrap_or(1).to_string()),
        "selectedText" => Some(ctx.selected_text.clone().unwrap_or_default()),
        "execPath" => Some(
            ctx.exec_path
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned())
                .or_else(|| {
                    std::env::current_exe()
                        .ok()
                        .map(|p| p.to_string_lossy().into_owned())
                })
                .unwrap_or_default(),
        ),
        "pathSeparator" | "/" => Some(std::path::MAIN_SEPARATOR.to_string()),
        _ if name.starts_with("workspaceFolder:") => {
            let folder_name = &name["workspaceFolder:".len()..];
            ctx.workspace_folders
                .get(folder_name)
                .map(|p| p.to_string_lossy().into_owned())
        }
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
            let cfg_key = &name["config:".len()..];
            Some(ctx.config_values.get(cfg_key).cloned().unwrap_or_default())
        }
        _ if name.starts_with("input:") => {
            let input_id = &name["input:".len()..];
            ctx.input_values
                .get(input_id)
                .cloned()
                .or_else(|| ctx.input_resolver.as_ref().and_then(|f| f(input_id)))
        }
        _ if name.starts_with("command:") => {
            let cmd_id = &name["command:".len()..];
            ctx.resolve_command(cmd_id)
        }
        _ => None,
    }
}

fn expand_value_variables(val: &Value, ctx: &LaunchVariableContext) -> Value {
    match val {
        Value::String(s) => Value::String(expand_launch_variables(s, ctx)),
        Value::Array(arr) => {
            Value::Array(arr.iter().map(|v| expand_value_variables(v, ctx)).collect())
        }
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, v)| (k.clone(), expand_value_variables(v, ctx)))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn collect_input_refs_str(s: &str, out: &mut Vec<String>) {
    let mut rest = s;
    while let Some(start) = rest.find("${input:") {
        let after = &rest[start + "${input:".len()..];
        if let Some(end) = after.find('}') {
            let id = after[..end].to_string();
            if !out.contains(&id) {
                out.push(id);
            }
            rest = &after[end + 1..];
        } else {
            break;
        }
    }
}

fn collect_input_refs_value(val: &Value, out: &mut Vec<String>) {
    match val {
        Value::String(s) => collect_input_refs_str(s, out),
        Value::Array(arr) => {
            for v in arr {
                collect_input_refs_value(v, out);
            }
        }
        Value::Object(map) => {
            for v in map.values() {
                collect_input_refs_value(v, out);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_strip_jsonc_preserves_urls_and_strings() {
        let jsonc = r#"{
            // Top-level comment
            "url": "http://localhost:8080/api/*not-a-comment*/",
            /* Block comment
               across lines */
            "text": "escaped \" // not comment, ",
            "arr": [1, 2, /* trailing */ ],
        }"#;
        let stripped = strip_jsonc(jsonc).unwrap();
        let val: Value = serde_json::from_str(&stripped).unwrap();
        assert_eq!(val["url"], "http://localhost:8080/api/*not-a-comment*/");
        assert_eq!(val["text"], "escaped \" // not comment, ");
        assert_eq!(val["arr"], serde_json::json!([1, 2]));
    }

    #[test]
    fn test_parse_launch_json_comments_trailing_commas_and_extra_fields() {
        let jsonc = "\u{FEFF}{
            // Use IntelliSense to learn about possible attributes.
            \"version\": \"0.2.0\",
            \"configurations\": [
                {
                    \"name\": \"Debug Rust Binary\",
                    \"type\": \"lldb\",
                    \"request\": \"launch\",
                    \"program\": \"${workspaceFolder}/target/debug/app\",
                    \"args\": [\"--input\", \"${file}\", \"--base\", \"${fileBasename}\",],
                    \"cwd\": \"${workspaceFolder}\",
                    \"env\": {
                        \"RUST_LOG\": \"debug\",
                        \"TOKEN\": \"${env:TEST_LAUNCH_TOKEN}\",
                        \"ENDPOINT\": \"https://example.com/v1\", // inline comment
                    },
                    \"stopOnEntry\": true,
                    \"preLaunchTask\": \"cargo build\",
                    \"sourceLanguages\": [\"rust\"],
                },
                {
                    \"name\": \"Attach Node\",
                    \"type\": \"node\",
                    \"request\": \"attach\",
                    \"port\": 9229,
                },
            ],
        }";

        let parsed = parse_launch_json(jsonc).unwrap();
        assert_eq!(parsed.version.as_deref(), Some("0.2.0"));
        assert_eq!(parsed.configurations.len(), 2);

        let cfg0 = &parsed.configurations[0];
        assert_eq!(cfg0.name, "Debug Rust Binary");
        assert_eq!(cfg0.adapter_type, "lldb");
        assert_eq!(cfg0.request_kind(), Some(LaunchRequestKind::Launch));
        assert_eq!(cfg0.stop_on_entry, Some(true));
        assert_eq!(cfg0.pre_launch_task.as_deref(), Some("cargo build"));
        assert_eq!(cfg0.extra.get("sourceLanguages"), Some(&serde_json::json!(["rust"])));

        let cfg1 = &parsed.configurations[1];
        assert_eq!(cfg1.request_kind(), Some(LaunchRequestKind::Attach));
        assert_eq!(cfg1.extra.get("port"), Some(&serde_json::json!(9229)));

        // Variable expansion
        let ctx = LaunchVariableContext::new("/workspace/myproj")
            .with_active_file("/workspace/myproj/src/main.rs")
            .with_env("TEST_LAUNCH_TOKEN", "secret-123");

        let resolved = cfg0.resolve(&ctx);
        assert_eq!(
            resolved.program.as_deref(),
            Some("/workspace/myproj/target/debug/app")
        );
        assert_eq!(
            resolved.args,
            vec![
                "--input",
                "/workspace/myproj/src/main.rs",
                "--base",
                "main.rs"
            ]
        );
        assert_eq!(resolved.cwd.as_deref(), Some("/workspace/myproj"));
        assert_eq!(resolved.env.get("TOKEN").map(String::as_str), Some("secret-123"));
        assert_eq!(
            resolved.env.get("ENDPOINT").map(String::as_str),
            Some("https://example.com/v1")
        );
    }

    #[test]
    fn test_parse_launch_json_malformed_returns_structured_error() {
        assert!(matches!(
            parse_launch_json("{ /* unterminated"),
            Err(LaunchConfigError::InvalidJsonc(_))
        ));
        assert!(matches!(
            parse_launch_json("{ \"configurations\": [ { \"name\": 123 } ] }"),
            Err(LaunchConfigError::Json(_))
        ));
        assert!(matches!(
            parse_launch_json(
                r#"{ "configurations": [ { "name": "Bad", "type": "lldb", "request": "restart" } ] }"#
            ),
            Err(LaunchConfigError::InvalidConfiguration(_))
        ));
    }

    #[test]
    fn test_load_launch_json_from_workspace() {
        let unique = format!(
            "rustcode_launch_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        );
        let root = std::env::temp_dir().join(unique);
        let vscode_dir = root.join(".vscode");
        std::fs::create_dir_all(&vscode_dir).unwrap();
        std::fs::write(
            vscode_dir.join("launch.json"),
            r#"{ "version": "0.2.0", "configurations": [ { "name": "Run", "type": "node", "request": "launch", "program": "${workspaceFolder}/index.js" } ] }"#,
        )
        .unwrap();

        let loaded = load_launch_json(&root).unwrap();
        assert_eq!(loaded.configurations.len(), 1);
        assert_eq!(loaded.configurations[0].name, "Run");

        let _ = std::fs::remove_dir_all(&root);
    }
}
