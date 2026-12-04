//! VS Code extension manifest parser (`package.json`) and loader.

pub mod registry;
pub use registry::{ContributedItem, ExtensionContributionRegistry};

use rustcode_platform::i18n::{
    locale_fallback_chain, normalize_locale_tag, parse_nls_bundle_json, RegisteredLanguagePack,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

fn deserialize_string_or_vec<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let val = Option::<Value>::deserialize(deserializer)?;
    Ok(match val {
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                Vec::new()
            } else {
                vec![trimmed.to_string()]
            }
        }
        Some(Value::Array(arr)) => arr
            .into_iter()
            .filter_map(|v| v.as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string))
            .collect(),
        _ => Vec::new(),
    })
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExtensionBadge {
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub href: String,
    #[serde(default)]
    pub description: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ExtensionManifest {
    pub name: String,
    #[serde(default)]
    pub publisher: String,
    #[serde(default)]
    pub version: String,
    #[serde(rename = "displayName")]
    pub display_name: Option<String>,
    pub description: Option<String>,
    pub main: Option<String>,
    #[serde(default)]
    pub browser: Option<String>,
    #[serde(rename = "type", default)]
    pub module_type: Option<String>,
    #[serde(rename = "activationEvents", default)]
    pub activation_events: Vec<String>,
    #[serde(rename = "extensionPack", default)]
    pub extension_pack: Vec<String>,
    #[serde(rename = "extensionDependencies", default)]
    pub extension_dependencies: Vec<String>,
    #[serde(
        rename = "extensionKind",
        default,
        deserialize_with = "deserialize_string_or_vec"
    )]
    pub extension_kind: Vec<String>,
    #[serde(default)]
    pub l10n: Option<String>,
    #[serde(default)]
    pub badges: Vec<ExtensionBadge>,
    #[serde(default)]
    pub categories: Vec<String>,
    #[serde(default)]
    pub keywords: Vec<String>,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub engines: std::collections::HashMap<String, String>,
    #[serde(default)]
    pub license: Option<String>,
    #[serde(default)]
    pub repository: Option<Value>,
    #[serde(default)]
    pub capabilities: Option<ExtensionCapabilities>,
    pub contributes: Option<Contributions>,
}

/// How an extension operates inside an untrusted workspace (`capabilities.untrustedWorkspaces`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UntrustedWorkspacesSupport {
    Supported,
    Limited,
    #[default]
    Unsupported,
}

impl Serialize for UntrustedWorkspacesSupport {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        match self {
            Self::Supported => serializer.serialize_bool(true),
            Self::Unsupported => serializer.serialize_bool(false),
            Self::Limited => serializer.serialize_str("limited"),
        }
    }
}

impl<'de> Deserialize<'de> for UntrustedWorkspacesSupport {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let val = Value::deserialize(deserializer)?;
        match val {
            Value::Bool(true) => Ok(Self::Supported),
            Value::Bool(false) => Ok(Self::Unsupported),
            Value::String(ref s) if s.eq_ignore_ascii_case("limited") => Ok(Self::Limited),
            Value::String(ref s) if s.eq_ignore_ascii_case("true") => Ok(Self::Supported),
            Value::String(ref s) if s.eq_ignore_ascii_case("false") => Ok(Self::Unsupported),
            _ => Err(serde::de::Error::custom(
                "expected boolean or \"limited\" for untrustedWorkspaces.supported",
            )),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct UntrustedWorkspacesCapability {
    #[serde(default)]
    pub supported: Option<UntrustedWorkspacesSupport>,
    #[serde(default)]
    pub restricted_configurations: Vec<String>,
    #[serde(default)]
    pub description: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionCapabilities {
    #[serde(default)]
    pub untrusted_workspaces: Option<UntrustedWorkspacesCapability>,
}

impl ExtensionManifest {
    /// Resolve untrusted-workspace compatibility from `capabilities.untrustedWorkspaces`.
    /// Extensions without executable `main` entry points (themes, grammars, language packs)
    /// are treated as supported in Restricted Mode when `capabilities.untrustedWorkspaces` is omitted.
    pub fn untrusted_workspace_support(&self) -> UntrustedWorkspacesSupport {
        if let Some(cap) = self
            .capabilities
            .as_ref()
            .and_then(|c| c.untrusted_workspaces.as_ref())
            .and_then(|u| u.supported)
        {
            return cap;
        }
        if self.main.as_deref().is_none_or(|m| m.trim().is_empty()) {
            UntrustedWorkspacesSupport::Supported
        } else {
            UntrustedWorkspacesSupport::Unsupported
        }
    }

    /// Returns `true` if this extension is permitted to activate in Restricted Mode (`true` or `"limited"`).
    pub fn is_supported_in_untrusted_workspace(&self) -> bool {
        !matches!(
            self.untrusted_workspace_support(),
            UntrustedWorkspacesSupport::Unsupported
        )
    }

    /// Collect all setting keys marked `"restricted": true` in `contributes.configuration`
    /// plus any `capabilities.untrustedWorkspaces.restrictedConfigurations`.
    pub fn restricted_configuration_keys(&self) -> Vec<String> {
        let mut out = Vec::new();
        let mut push_unique = |key: &str| {
            let trimmed = key.trim();
            if !trimmed.is_empty() && !out.iter().any(|k: &String| k == trimmed) {
                out.push(trimmed.to_string());
            }
        };

        if let Some(cap) = self
            .capabilities
            .as_ref()
            .and_then(|c| c.untrusted_workspaces.as_ref())
        {
            for k in &cap.restricted_configurations {
                push_unique(k);
            }
        }

        if let Some(cfg) = self.contributes.as_ref().and_then(|c| c.configuration.as_ref()) {
            let schemas: Vec<&Value> = match cfg {
                Value::Array(arr) => arr.iter().collect(),
                obj @ Value::Object(_) => vec![obj],
                _ => Vec::new(),
            };
            for schema in schemas {
                if let Some(props) = schema.get("properties").and_then(|v| v.as_object()) {
                    for (key, def) in props {
                        if def.get("restricted").and_then(|v| v.as_bool()) == Some(true) {
                            push_unique(key);
                        }
                    }
                }
            }
        }
        out
    }

    /// Parse the VS Code engine version requirement (`engines.vscode`) into `(major, minor, patch)`.
    /// Returns `None` for `"*"`, missing, or unparseable specs.
    pub fn vscode_engine_version(&self) -> Option<(u32, u32, u32)> {
        self.engines
            .get("vscode")
            .and_then(|spec| parse_vscode_engine_version(spec))
    }

    /// Returns `true` if VS Code 1.74+ implicit activation event derivation applies to this manifest.
    ///
    /// Applies when `engines.vscode` is `>= 1.74.0`, `"*"`, omitted, OR when `activationEvents`
    /// is empty (matching VS Code's implicit activation behavior).
    pub fn supports_implicit_activation_events(&self) -> bool {
        if self.activation_events.is_empty() {
            return true;
        }
        match self.engines.get("vscode").map(|s| s.trim()) {
            None | Some("") | Some("*") => true,
            Some(spec) => match parse_vscode_engine_version(spec) {
                Some((major, minor, _)) => (major, minor) >= (1, 74),
                None => true,
            },
        }
    }

    /// Derive VS Code 1.74+ implicit activation events from `contributes.*`.
    pub fn implicit_activation_events(&self) -> Vec<String> {
        let mut events = Vec::new();
        let mut push_unique = |ev: String| {
            if !ev.is_empty() && !events.contains(&ev) {
                events.push(ev);
            }
        };

        let Some(contributes) = self.contributes.as_ref() else {
            return events;
        };

        if let Some(commands) = contributes.commands.as_ref() {
            for cmd in commands {
                let id = cmd.command.trim();
                if !id.is_empty() {
                    push_unique(format!("onCommand:{id}"));
                }
            }
        }

        if let Some(languages) = contributes.languages.as_ref() {
            for lang in languages {
                let id = lang.id.trim();
                if !id.is_empty() {
                    push_unique(format!("onLanguage:{id}"));
                }
            }
        }

        if let Some(views) = contributes.views.as_ref() {
            for view_list in views.values() {
                for view in view_list {
                    let id = view.id.trim();
                    if !id.is_empty() {
                        push_unique(format!("onView:{id}"));
                    }
                }
            }
        }

        for ce in &contributes.custom_editors {
            let vt = ce.view_type.trim();
            if !vt.is_empty() {
                push_unique(format!("onCustomEditor:{vt}"));
            }
        }

        if let Some(debuggers) = contributes.debuggers.as_ref() {
            let mut has_debugger = false;
            for dbg in debuggers {
                let ty = dbg.debugger_type.trim();
                if !ty.is_empty() {
                    has_debugger = true;
                    push_unique(format!("onDebugResolve:{ty}"));
                    push_unique(format!("onDebugAdapterProtocolTracker:{ty}"));
                }
            }
            if has_debugger {
                push_unique("onDebug".to_string());
                push_unique("onDebugInitialConfigurations".to_string());
                push_unique("onDebugDynamicConfigurations".to_string());
            }
        }

        if let Some(task_defs) = contributes.task_definitions.as_ref() {
            for td in task_defs {
                let ty = td.task_type.trim();
                if !ty.is_empty() {
                    push_unique(format!("onTaskType:{ty}"));
                }
            }
        }

        if let Some(auths) = contributes.authentication.as_ref() {
            for auth in auths {
                let id = auth.id.trim();
                if !id.is_empty() {
                    push_unique(format!("onAuthenticationRequest:{id}"));
                }
            }
        }

        if let Some(localizations) = contributes.localizations.as_ref() {
            for loc in localizations {
                let lang = loc.language_id.trim();
                if !lang.is_empty() {
                    push_unique(format!("onLocalization:{lang}"));
                }
            }
        }

        if let Some(notebooks) = contributes.notebooks.as_ref() {
            for nb in notebooks {
                let ty = nb.notebook_type.trim();
                if !ty.is_empty() {
                    push_unique(format!("onNotebook:{ty}"));
                    push_unique(format!("onNotebookSerializer:{ty}"));
                }
            }
        }

        if let Some(terminal) = contributes.terminal.as_ref() {
            for profile in &terminal.profiles {
                let id = profile.id.trim();
                if !id.is_empty() {
                    push_unique(format!("onTerminalProfile:{id}"));
                }
            }
        }

        events
    }

    /// Return the combined deduplicated list of explicit `activationEvents` plus VS Code 1.74+
    /// implicit activation events derived from `contributes`.
    pub fn effective_activation_events(&self) -> Vec<String> {
        let mut events = Vec::new();
        for ev in &self.activation_events {
            let trimmed = ev.trim();
            if !trimmed.is_empty() && !events.iter().any(|e: &String| e == trimmed) {
                events.push(trimmed.to_string());
            }
        }
        if self.supports_implicit_activation_events() {
            for ev in self.implicit_activation_events() {
                if !events.contains(&ev) {
                    events.push(ev);
                }
            }
        }
        events
    }

    /// Return `true` if this extension should activate for `event` (including `*`, explicit
    /// activation events, VS Code 1.74+ implicit events, and `onDebug` parent hierarchy).
    pub fn matches_activation_event(&self, event: &str) -> bool {
        let query = event.trim();
        if query.is_empty() {
            return false;
        }
        let effective = self.effective_activation_events();
        effective.iter().any(|declared| activation_event_matches(declared, query))
    }

    /// Extract all `workspaceContains:<glob>` patterns from effective activation events.
    pub fn workspace_contains_patterns(&self) -> Vec<String> {
        self.effective_activation_events()
            .into_iter()
            .filter_map(|ev| ev.strip_prefix("workspaceContains:").map(str::to_string))
            .filter(|pat| !pat.trim().is_empty())
            .collect()
    }

    /// Return `true` if any `workspaceContains:<glob>` activation event matches `workspace_roots`.
    pub fn matches_workspace(&self, workspace_roots: &[PathBuf]) -> bool {
        let patterns = self.workspace_contains_patterns();
        if patterns.is_empty() || workspace_roots.is_empty() {
            return false;
        }
        patterns
            .iter()
            .any(|pat| workspace_roots.iter().any(|root| workspace_root_matches_glob(root, pat)))
    }

    /// Resolve numeric VS Code `ExtensionKind` (`1` = UI, `2` = Workspace).
    pub fn primary_extension_kind_code(&self) -> u8 {
        match self.extension_kind.first().map(|s| s.to_ascii_lowercase()).as_deref() {
            Some("workspace") => 2,
            _ => 1,
        }
    }
}

/// Typed representation of VS Code activation events.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ActivationEvent {
    Star,
    OnStartupFinished,
    WorkspaceContains(String),
    OnLanguage(String),
    OnCommand(String),
    OnView(String),
    OnUri,
    OnWebviewPanel(String),
    OnFileSystem(String),
    OnCustomEditor(String),
    OnDebug,
    OnDebugInitialConfigurations,
    OnDebugResolve(String),
    OnDebugDynamicConfigurations,
    OnDebugAdapterProtocolTracker(String),
    OnTaskType(String),
    OnAuthenticationRequest(String),
    OnNotebook(String),
    OnNotebookSerializer(String),
    OnTerminalProfile(String),
    OnLocalization(String),
    Other(String),
}

impl ActivationEvent {
    pub fn parse(raw: &str) -> Self {
        let s = raw.trim();
        match s {
            "*" => Self::Star,
            "onStartupFinished" => Self::OnStartupFinished,
            "onUri" => Self::OnUri,
            "onDebug" => Self::OnDebug,
            "onDebugInitialConfigurations" => Self::OnDebugInitialConfigurations,
            "onDebugDynamicConfigurations" => Self::OnDebugDynamicConfigurations,
            _ => {
                if let Some(rest) = s.strip_prefix("workspaceContains:") {
                    Self::WorkspaceContains(rest.to_string())
                } else if let Some(rest) = s.strip_prefix("onLanguage:") {
                    Self::OnLanguage(rest.to_string())
                } else if let Some(rest) = s.strip_prefix("onCommand:") {
                    Self::OnCommand(rest.to_string())
                } else if let Some(rest) = s.strip_prefix("onView:") {
                    Self::OnView(rest.to_string())
                } else if let Some(rest) = s.strip_prefix("onWebviewPanel:") {
                    Self::OnWebviewPanel(rest.to_string())
                } else if let Some(rest) = s.strip_prefix("onFileSystem:") {
                    Self::OnFileSystem(rest.to_string())
                } else if let Some(rest) = s.strip_prefix("onCustomEditor:") {
                    Self::OnCustomEditor(rest.to_string())
                } else if let Some(rest) = s.strip_prefix("onDebugResolve:") {
                    Self::OnDebugResolve(rest.to_string())
                } else if let Some(rest) = s.strip_prefix("onDebugAdapterProtocolTracker:") {
                    Self::OnDebugAdapterProtocolTracker(rest.to_string())
                } else if let Some(rest) = s.strip_prefix("onTaskType:") {
                    Self::OnTaskType(rest.to_string())
                } else if let Some(rest) = s.strip_prefix("onAuthenticationRequest:") {
                    Self::OnAuthenticationRequest(rest.to_string())
                } else if let Some(rest) = s.strip_prefix("onNotebook:") {
                    Self::OnNotebook(rest.to_string())
                } else if let Some(rest) = s.strip_prefix("onNotebookSerializer:") {
                    Self::OnNotebookSerializer(rest.to_string())
                } else if let Some(rest) = s.strip_prefix("onTerminalProfile:") {
                    Self::OnTerminalProfile(rest.to_string())
                } else if let Some(rest) = s.strip_prefix("onLocalization:") {
                    Self::OnLocalization(rest.to_string())
                } else {
                    Self::Other(s.to_string())
                }
            }
        }
    }

    pub fn as_event_string(&self) -> String {
        match self {
            Self::Star => "*".to_string(),
            Self::OnStartupFinished => "onStartupFinished".to_string(),
            Self::WorkspaceContains(g) => format!("workspaceContains:{g}"),
            Self::OnLanguage(id) => format!("onLanguage:{id}"),
            Self::OnCommand(cmd) => format!("onCommand:{cmd}"),
            Self::OnView(id) => format!("onView:{id}"),
            Self::OnUri => "onUri".to_string(),
            Self::OnWebviewPanel(t) => format!("onWebviewPanel:{t}"),
            Self::OnFileSystem(s) => format!("onFileSystem:{s}"),
            Self::OnCustomEditor(t) => format!("onCustomEditor:{t}"),
            Self::OnDebug => "onDebug".to_string(),
            Self::OnDebugInitialConfigurations => "onDebugInitialConfigurations".to_string(),
            Self::OnDebugResolve(t) => format!("onDebugResolve:{t}"),
            Self::OnDebugDynamicConfigurations => "onDebugDynamicConfigurations".to_string(),
            Self::OnDebugAdapterProtocolTracker(t) => {
                format!("onDebugAdapterProtocolTracker:{t}")
            }
            Self::OnTaskType(t) => format!("onTaskType:{t}"),
            Self::OnAuthenticationRequest(id) => format!("onAuthenticationRequest:{id}"),
            Self::OnNotebook(t) => format!("onNotebook:{t}"),
            Self::OnNotebookSerializer(t) => format!("onNotebookSerializer:{t}"),
            Self::OnTerminalProfile(id) => format!("onTerminalProfile:{id}"),
            Self::OnLocalization(id) => format!("onLocalization:{id}"),
            Self::Other(raw) => raw.clone(),
        }
    }
}

/// Parse a VS Code engine constraint such as `"^1.74.0"`, `">=1.85.0"`, `"1.90.2"` into `(major, minor, patch)`.
pub fn parse_vscode_engine_version(spec: &str) -> Option<(u32, u32, u32)> {
    let trimmed = spec.trim();
    if trimmed.is_empty() || trimmed == "*" {
        return None;
    }
    let digits_start = trimmed.find(|c: char| c.is_ascii_digit())?;
    let rest = &trimmed[digits_start..];
    let version_token = rest
        .split(|c: char| c.is_whitespace() || c == '-' || c == '+')
        .next()
        .unwrap_or(rest);
    let mut parts = version_token.split('.');
    let major = parts.next()?.parse::<u32>().ok()?;
    let minor = parts.next().and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
    let patch = parts.next().and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
    Some((major, minor, patch))
}

fn activation_event_matches(declared: &str, query: &str) -> bool {
    if declared == "*" || declared == query {
        return true;
    }
    // VS Code `onDebug` matches all specific debug activation triggers
    if declared == "onDebug"
        && (query == "onDebugInitialConfigurations"
            || query == "onDebugDynamicConfigurations"
            || query.starts_with("onDebugResolve:")
            || query.starts_with("onDebugAdapterProtocolTracker:"))
    {
        return true;
    }
    // Bare `onLanguage` matches `onLanguage:<id>` (and similarly for `onNotebook:*`)
    if declared == "onLanguage" && query.starts_with("onLanguage:") {
        return true;
    }
    if declared == "onNotebook:*" && query.starts_with("onNotebook:") {
        return true;
    }
    if declared == "onNotebookSerializer:*" && query.starts_with("onNotebookSerializer:") {
        return true;
    }
    if declared == "onUri" && query.starts_with("onUri:") {
        return true;
    }
    false
}

fn is_safe_workspace_relative_pattern(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return false;
    }
    if has_absolute_or_drive_prefix(trimmed) {
        return false;
    }
    let raw_path = Path::new(trimmed);
    if raw_path.is_absolute()
        || raw_path.components().any(|c| {
            matches!(
                c,
                std::path::Component::Prefix(_)
                    | std::path::Component::RootDir
                    | std::path::Component::ParentDir
            )
        })
    {
        return false;
    }
    let normalized = trimmed.replace('\\', "/");
    if normalized.split('/').any(|seg| seg == "..") {
        return false;
    }
    let stripped = strip_leading_dot_slashes(&normalized);
    if stripped.is_empty() || has_absolute_or_drive_prefix(stripped) {
        return false;
    }
    let norm_path = Path::new(stripped);
    !(norm_path.is_absolute()
        || norm_path.components().any(|c| {
            matches!(
                c,
                std::path::Component::Prefix(_)
                    | std::path::Component::RootDir
                    | std::path::Component::ParentDir
            )
        }))
}

fn has_absolute_or_drive_prefix(s: &str) -> bool {
    if s.starts_with('/') || s.starts_with('\\') {
        return true;
    }
    let bytes = s.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

fn strip_leading_dot_slashes(mut s: &str) -> &str {
    while let Some(rest) = s.strip_prefix("./") {
        s = rest;
    }
    s
}

fn workspace_root_matches_glob(root: &Path, raw_pattern: &str) -> bool {
    if !root.is_dir() || !is_safe_workspace_relative_pattern(raw_pattern) {
        return false;
    }
    let normalized = raw_pattern.trim().replace('\\', "/");
    let pattern = strip_leading_dot_slashes(&normalized).to_string();
    if pattern.is_empty() {
        return false;
    }
    if !pattern.contains('*') && !pattern.contains('?') {
        return root.join(&pattern).exists();
    }

    let allow_hidden_dirs = pattern.contains(".git") || pattern.contains("node_modules");
    let mut stack: Vec<(PathBuf, usize)> = vec![(root.to_path_buf(), 0)];
    let mut visited = 0usize;
    const MAX_DEPTH: usize = 6;
    const MAX_ENTRIES: usize = 4096;

    while let Some((dir, depth)) = stack.pop() {
        let Ok(read_dir) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in read_dir.flatten() {
            visited += 1;
            if visited > MAX_ENTRIES {
                return false;
            }
            let path = entry.path();
            let Ok(rel) = path.strip_prefix(root) else {
                continue;
            };
            let rel_str = rel.to_string_lossy().replace('\\', "/");
            if glob_match_path(&pattern, &rel_str) {
                return true;
            }
            if depth < MAX_DEPTH && path.is_dir() {
                let name = entry.file_name().to_string_lossy().to_string();
                if !allow_hidden_dirs
                    && (name == ".git" || name == "node_modules" || name == "target")
                {
                    continue;
                }
                stack.push((path, depth + 1));
            }
        }
    }
    false
}

pub(crate) fn glob_match_path(pattern: &str, path: &str) -> bool {
    let normalized_pat = pattern.replace('\\', "/");
    let normalized_path = path.replace('\\', "/");
    let file_name = normalized_path
        .rsplit('/')
        .next()
        .unwrap_or(&normalized_path);

    if let Some(rest) = normalized_pat.strip_prefix("**/") {
        if rest.contains('/') {
            glob_match(rest, &normalized_path)
                || normalized_path
                    .match_indices('/')
                    .any(|(idx, _)| glob_match(rest, &normalized_path[idx + 1..]))
        } else {
            glob_match(rest, file_name)
        }
    } else if normalized_pat.contains('/') {
        glob_match(&normalized_pat, &normalized_path)
    } else {
        glob_match(&normalized_pat, file_name)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Contributions {
    pub commands: Option<Vec<ContributedCommand>>,
    pub languages: Option<Vec<LanguageContribution>>,
    pub grammars: Option<Vec<GrammarContribution>>,
    pub themes: Option<Vec<ThemeContribution>>,
    pub keybindings: Option<Vec<KeybindingContribution>>,
    pub configuration: Option<Value>,
    pub views: Option<std::collections::HashMap<String, Vec<ViewContribution>>>,
    #[serde(rename = "viewsContainers", default)]
    pub views_containers: Option<std::collections::HashMap<String, Vec<ViewContainerContribution>>>,
    #[serde(rename = "viewsWelcome", default)]
    pub views_welcome: Option<Vec<ViewWelcomeContribution>>,
    #[serde(default)]
    pub debuggers: Option<Vec<DebuggerContribution>>,
    #[serde(rename = "taskDefinitions", default)]
    pub task_definitions: Option<Vec<TaskDefinitionContribution>>,
    #[serde(default)]
    pub authentication: Option<Vec<AuthenticationContribution>>,
    #[serde(rename = "customEditors", default)]
    pub custom_editors: Vec<CustomEditorContribution>,
    #[serde(default)]
    pub snippets: Option<Vec<SnippetContribution>>,
    #[serde(default)]
    pub menus: Option<std::collections::HashMap<String, Vec<MenuContribution>>>,
    #[serde(default)]
    pub submenus: Option<Vec<SubmenuContribution>>,
    #[serde(rename = "jsonValidation", default)]
    pub json_validation: Option<Vec<JsonValidationContribution>>,
    #[serde(rename = "problemMatchers", default)]
    pub problem_matchers: Option<Vec<crate::tasks::ProblemMatcherContribution>>,
    #[serde(rename = "iconThemes", default)]
    pub icon_themes: Option<Vec<IconThemeContribution>>,
    #[serde(rename = "productIconThemes", default)]
    pub product_icon_themes: Option<Vec<ProductIconThemeContribution>>,
    #[serde(default)]
    pub localizations: Option<Vec<LocalizationContribution>>,
    #[serde(rename = "configurationDefaults", default)]
    pub configuration_defaults: Option<Value>,
    #[serde(default)]
    pub colors: Option<Vec<ColorContribution>>,
    #[serde(default)]
    pub breakpoints: Option<Vec<BreakpointContribution>>,
    #[serde(default)]
    pub notebooks: Option<Vec<NotebookContribution>>,
    #[serde(rename = "notebookRenderer", default)]
    pub notebook_renderer: Option<Vec<NotebookRendererContribution>>,
    #[serde(rename = "notebookPreload", default)]
    pub notebook_preload: Option<Vec<NotebookPreloadContribution>>,
    #[serde(rename = "semanticTokenTypes", default)]
    pub semantic_token_types: Option<Vec<SemanticTokenTypeContribution>>,
    #[serde(rename = "semanticTokenModifiers", default)]
    pub semantic_token_modifiers: Option<Vec<SemanticTokenModifierContribution>>,
    #[serde(rename = "semanticTokenScopes", default)]
    pub semantic_token_scopes: Option<Vec<SemanticTokenScopeContribution>>,
    #[serde(rename = "typescriptServerPlugins", default)]
    pub typescript_server_plugins: Option<Vec<TypeScriptServerPluginContribution>>,
    #[serde(rename = "markdown.markdownItPlugins", default)]
    pub markdown_it_plugins: Option<bool>,
    #[serde(rename = "markdown.previewStyles", default)]
    pub markdown_preview_styles: Option<Vec<String>>,
    #[serde(rename = "markdown.previewScripts", default)]
    pub markdown_preview_scripts: Option<Vec<String>>,
    #[serde(default)]
    pub terminal: Option<TerminalContribution>,
    #[serde(default)]
    pub walkthroughs: Option<Vec<WalkthroughContribution>>,
    #[serde(rename = "resourceLabelFormatters", default)]
    pub resource_label_formatters: Option<Vec<ResourceLabelFormatterContribution>>,
    #[serde(rename = "html.customData", default)]
    pub html_custom_data: Option<Vec<String>>,
    #[serde(rename = "css.customData", default)]
    pub css_custom_data: Option<Vec<String>>,
    #[serde(rename = "problemPatterns", default)]
    pub problem_patterns: Option<Vec<crate::tasks::ProblemPattern>>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ColorDefaults {
    #[serde(default)]
    pub dark: Option<String>,
    #[serde(default)]
    pub light: Option<String>,
    #[serde(default)]
    pub high_contrast: Option<String>,
    #[serde(default)]
    pub high_contrast_light: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ColorContribution {
    #[serde(default)]
    pub id: String,
    #[serde(default, deserialize_with = "deserialize_string_or_localized")]
    pub description: String,
    #[serde(default)]
    pub defaults: ColorDefaults,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct BreakpointContribution {
    #[serde(default)]
    pub language: String,
    #[serde(default)]
    pub when: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct NotebookSelector {
    #[serde(default)]
    pub filename_pattern: String,
    #[serde(default)]
    pub exclude_file_name_pattern: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct NotebookContribution {
    #[serde(rename = "type", default)]
    pub notebook_type: String,
    #[serde(default, deserialize_with = "deserialize_string_or_localized")]
    pub display_name: String,
    #[serde(default)]
    pub selector: Vec<NotebookSelector>,
    #[serde(default)]
    pub priority: Option<String>,
}

impl NotebookContribution {
    pub fn matches_path(&self, path: &str) -> bool {
        let trimmed = path.trim();
        if trimmed.is_empty() {
            return false;
        }
        self.selector.iter().any(|sel| {
            let pat = sel.filename_pattern.trim();
            if pat.is_empty() {
                return false;
            }
            if !glob_match_path(pat, trimmed) {
                return false;
            }
            if let Some(excl) = sel.exclude_file_name_pattern.as_deref() {
                if !excl.trim().is_empty() && glob_match_path(excl.trim(), trimmed) {
                    return false;
                }
            }
            true
        })
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct NotebookRendererContribution {
    #[serde(default)]
    pub id: String,
    #[serde(default, deserialize_with = "deserialize_string_or_localized")]
    pub display_name: String,
    #[serde(default)]
    pub mime_types: Vec<String>,
    #[serde(default)]
    pub entrypoint: Option<Value>,
    #[serde(default)]
    pub dependencies: Vec<String>,
    #[serde(default)]
    pub optional_dependencies: Vec<String>,
    #[serde(default)]
    pub requires_messaging: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct NotebookPreloadContribution {
    #[serde(rename = "type", default)]
    pub notebook_type: String,
    #[serde(default)]
    pub entrypoint: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SemanticTokenTypeContribution {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub super_type: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SemanticTokenModifierContribution {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub description: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SemanticTokenScopeContribution {
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
    pub scopes: HashMap<String, Vec<String>>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TypeScriptServerPluginContribution {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub enable_for_workspace_type_script_versions: Option<bool>,
    #[serde(default)]
    pub languages: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TerminalProfileContribution {
    #[serde(default)]
    pub id: String,
    #[serde(default, deserialize_with = "deserialize_string_or_localized")]
    pub title: String,
    #[serde(default)]
    pub icon: Option<Value>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TerminalContribution {
    #[serde(default)]
    pub profiles: Vec<TerminalProfileContribution>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct WalkthroughStepContribution {
    #[serde(default)]
    pub id: String,
    #[serde(default, deserialize_with = "deserialize_string_or_localized")]
    pub title: String,
    #[serde(default, deserialize_with = "deserialize_opt_string_or_localized")]
    pub description: Option<String>,
    #[serde(default)]
    pub media: Option<Value>,
    #[serde(default)]
    pub completion_events: Vec<String>,
    #[serde(default)]
    pub when: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct WalkthroughContribution {
    #[serde(default)]
    pub id: String,
    #[serde(default, deserialize_with = "deserialize_string_or_localized")]
    pub title: String,
    #[serde(default, deserialize_with = "deserialize_opt_string_or_localized")]
    pub description: Option<String>,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub when: Option<String>,
    #[serde(default)]
    pub featured_for: Vec<String>,
    #[serde(default)]
    pub steps: Vec<WalkthroughStepContribution>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ResourceLabelFormatting {
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub separator: Option<String>,
    #[serde(default)]
    pub tildify: Option<bool>,
    #[serde(default)]
    pub normalize_drive_letter: Option<bool>,
    #[serde(default)]
    pub workspace_suffix: Option<String>,
    #[serde(default)]
    pub workspace_tooltip: Option<String>,
    #[serde(default)]
    pub authority_prefix: Option<String>,
    #[serde(default)]
    pub strip_path_starting_separator: Option<bool>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ResourceLabelFormatterContribution {
    #[serde(default)]
    pub scheme: String,
    #[serde(default)]
    pub authority: Option<String>,
    #[serde(default)]
    pub formatting: ResourceLabelFormatting,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LocalizationTranslation {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub path: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LocalizationContribution {
    #[serde(default)]
    pub language_id: String,
    #[serde(default)]
    pub language_name: Option<String>,
    #[serde(default)]
    pub localized_language_name: Option<String>,
    #[serde(default)]
    pub translations: Vec<LocalizationTranslation>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ViewContainerContribution {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub icon: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ViewWelcomeContribution {
    pub view: String,
    pub contents: String,
    #[serde(default)]
    pub when: Option<String>,
    #[serde(default)]
    pub group: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SubmenuContribution {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub icon: Option<Value>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct JsonValidationContribution {
    #[serde(default)]
    pub file_match: JsonValidationFileMatch,
    #[serde(default)]
    pub url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(untagged)]
pub enum JsonValidationFileMatch {
    Single(String),
    Multiple(Vec<String>),
}

impl Default for JsonValidationFileMatch {
    fn default() -> Self {
        Self::Multiple(Vec::new())
    }
}

impl JsonValidationFileMatch {
    pub fn patterns(&self) -> Vec<&str> {
        match self {
            Self::Single(s) => vec![s.as_str()],
            Self::Multiple(v) => v.iter().map(String::as_str).collect(),
        }
    }
}

/// Validates and maps `contributes.jsonValidation` file matchers to local or remote schemas.
#[derive(Debug, Clone, Default)]
pub struct JsonValidationRegistry {
    rules: Vec<JsonValidationEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct JsonValidationEntry {
    pub extension_id: String,
    pub patterns: Vec<String>,
    pub schema_url: String,
    pub resolved_path: Option<PathBuf>,
}

impl JsonValidationRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(
        &mut self,
        extension_id: &str,
        extension_root: &Path,
        contrib: &JsonValidationContribution,
    ) -> Result<(), String> {
        let raw_url = contrib.url.trim();
        if raw_url.is_empty() {
            return Err("jsonValidation url cannot be empty".to_string());
        }
        let resolved_path = if raw_url.starts_with("http://") || raw_url.starts_with("https://") {
            None
        } else {
            let rel = raw_url.trim_start_matches("./");
            if rel.contains("..") || Path::new(rel).is_absolute() {
                return Err(format!(
                    "Unsafe local jsonValidation schema path '{}'",
                    raw_url
                ));
            }
            Some(extension_root.join(rel))
        };
        let patterns: Vec<String> = contrib
            .file_match
            .patterns()
            .into_iter()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
        if patterns.is_empty() {
            return Ok(());
        }
        self.rules.push(JsonValidationEntry {
            extension_id: extension_id.to_string(),
            patterns,
            schema_url: raw_url.to_string(),
            resolved_path,
        });
        Ok(())
    }

    pub fn schemas_for_filename(&self, file_name: &str) -> Vec<&JsonValidationEntry> {
        let normalized = file_name.replace('\\', "/");
        let base = normalized.rsplit('/').next().unwrap_or(&normalized);
        self.rules
            .iter()
            .filter(|rule| {
                rule.patterns.iter().any(|pat| {
                    let p = pat.trim();
                    if p == base || p == normalized {
                        return true;
                    }
                    if let Some(sub) = p.strip_prefix('/') {
                        return normalized.ends_with(sub) || glob_match(sub, base);
                    }
                    if p.contains('/') {
                        return glob_match(p, &normalized);
                    }
                    glob_match(p, base)
                })
            })
            .collect()
    }

    pub fn len(&self) -> usize {
        self.rules.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    pub fn remove_extension(&mut self, extension_id: &str) {
        self.rules
            .retain(|r| !r.extension_id.eq_ignore_ascii_case(extension_id));
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct IconThemeContribution {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub path: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ProductIconThemeContribution {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub path: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct SnippetContribution {
    #[serde(default)]
    pub language: String,
    #[serde(default)]
    pub path: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct MenuContribution {
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub submenu: Option<String>,
    #[serde(default)]
    pub when: Option<String>,
    #[serde(default)]
    pub group: Option<String>,
    #[serde(default)]
    pub alt: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CustomEditorSelector {
    #[serde(default)]
    pub filename_pattern: String,
    #[serde(default)]
    pub scheme: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CustomEditorContribution {
    pub view_type: String,
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub selector: Vec<CustomEditorSelector>,
    #[serde(default)]
    pub priority: Option<String>,
}

impl CustomEditorContribution {
    pub fn matches_path(&self, path: &str) -> bool {
        self.matches_uri(path)
    }

    pub fn matches_uri(&self, uri_or_path: &str) -> bool {
        let trimmed = uri_or_path.trim();
        if trimmed.is_empty() {
            return false;
        }
        let (uri_scheme, path_part) = split_uri_scheme_and_path(trimmed);
        let normalized_path = path_part.replace('\\', "/");
        let file_name = normalized_path
            .rsplit('/')
            .next()
            .unwrap_or(&normalized_path);

        self.selector.iter().any(|sel| {
            if let Some(expected_scheme) = sel.scheme.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                let actual_scheme = uri_scheme.unwrap_or("file");
                if !expected_scheme.eq_ignore_ascii_case(actual_scheme) {
                    return false;
                }
                if sel.filename_pattern.trim().is_empty() {
                    return true;
                }
            }
            let pat = sel.filename_pattern.trim();
            if pat.is_empty() {
                return false;
            }
            let normalized_pat = pat.replace('\\', "/");
            if let Some(rest) = normalized_pat.strip_prefix("**/") {
                if rest.contains('/') {
                    glob_match(rest, &normalized_path)
                        || normalized_path
                            .match_indices('/')
                            .any(|(idx, _)| glob_match(rest, &normalized_path[idx + 1..]))
                } else {
                    glob_match(rest, file_name)
                }
            } else if normalized_pat.contains('/') {
                glob_match(&normalized_pat, &normalized_path)
            } else {
                glob_match(&normalized_pat, file_name)
            }
        })
    }
}

fn split_uri_scheme_and_path(input: &str) -> (Option<&str>, &str) {
    // Do not misinterpret Windows drive paths (`C:\foo` or `C:/foo`) as URI schemes.
    let bytes = input.as_bytes();
    if bytes.len() >= 2
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes.len() == 2 || bytes[2] == b'\\' || bytes[2] == b'/')
    {
        return (None, input);
    }
    if let Some(idx) = input.find("://") {
        let scheme = &input[..idx];
        if !scheme.is_empty()
            && scheme
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'-' || b == b'.')
        {
            return (Some(scheme), &input[idx + 3..]);
        }
    }
    if let Some(idx) = input.find(':') {
        let scheme = &input[..idx];
        if scheme.len() > 1
            && scheme
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'-' || b == b'.')
        {
            return (Some(scheme), &input[idx + 1..]);
        }
    }
    (None, input)
}

fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_pi: Option<usize> = None;
    let mut star_ti = 0usize;

    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_pi = Some(pi);
            star_ti = ti;
            pi += 1;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }

    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// Deserialize either a plain JSON string or a VS Code `LocalizedString` object
/// (`{ "value": "...", "original": "..." }`).
fn deserialize_string_or_localized<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let val = Value::deserialize(deserializer)?;
    Ok(match val {
        Value::String(s) => s,
        Value::Object(map) => map
            .get("value")
            .or_else(|| map.get("original"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        _ => String::new(),
    })
}

fn deserialize_opt_string_or_localized<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let val = Option::<Value>::deserialize(deserializer)?;
    Ok(val.and_then(|v| match v {
        Value::String(s) => Some(s),
        Value::Object(map) => map
            .get("value")
            .or_else(|| map.get("original"))
            .and_then(Value::as_str)
            .map(str::to_string),
        _ => None,
    }))
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DebuggerContribution {
    #[serde(rename = "type", default)]
    pub debugger_type: String,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub program: Option<String>,
    #[serde(default)]
    pub runtime: Option<String>,
    #[serde(default)]
    pub languages: Vec<String>,
    #[serde(rename = "configurationAttributes", default)]
    pub configuration_attributes: Option<Value>,
    #[serde(rename = "initialConfigurations", default)]
    pub initial_configurations: Option<Value>,
    #[serde(rename = "configurationSnippets", default)]
    pub configuration_snippets: Option<Vec<Value>>,
    #[serde(default)]
    pub variables: Option<HashMap<String, String>>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TaskDefinitionContribution {
    #[serde(rename = "type", default)]
    pub task_type: String,
    #[serde(default)]
    pub required: Vec<String>,
    #[serde(default)]
    pub properties: Option<Value>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AuthenticationContribution {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub label: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ViewContribution {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub when: Option<String>,
    #[serde(rename = "type", default)]
    pub view_type: Option<String>,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub contextual_title: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GrammarContribution {
    #[serde(default)]
    pub language: String,
    #[serde(rename = "scopeName", default)]
    pub scope_name: Option<String>,
    #[serde(default)]
    pub path: String,
    #[serde(rename = "injectTo", default)]
    pub inject_to: Vec<String>,
    #[serde(rename = "embeddedLanguages", default)]
    pub embedded_languages: HashMap<String, String>,
    #[serde(rename = "tokenTypes", default)]
    pub token_types: HashMap<String, String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ContributedCommand {
    #[serde(default)]
    pub command: String,
    #[serde(default, deserialize_with = "deserialize_string_or_localized")]
    pub title: String,
    #[serde(default, deserialize_with = "deserialize_opt_string_or_localized")]
    pub category: Option<String>,
    #[serde(default)]
    pub enablement: Option<String>,
    #[serde(default)]
    pub icon: Option<Value>,
    #[serde(
        rename = "shortTitle",
        default,
        deserialize_with = "deserialize_opt_string_or_localized"
    )]
    pub short_title: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LanguageContribution {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub extensions: Vec<String>,
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default)]
    pub filenames: Vec<String>,
    #[serde(rename = "filenamePatterns", default)]
    pub filename_patterns: Vec<String>,
    #[serde(rename = "firstLine", default)]
    pub first_line: Option<String>,
    #[serde(default)]
    pub mimetypes: Vec<String>,
    #[serde(default)]
    pub icon: Option<Value>,
    #[serde(default)]
    pub configuration: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ThemeContribution {
    #[serde(default)]
    pub label: String,
    #[serde(rename = "uiTheme", default)]
    pub ui_theme: String,
    #[serde(default)]
    pub path: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct KeybindingContribution {
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub key: String,
    #[serde(default)]
    pub mac: Option<String>,
    #[serde(default)]
    pub win: Option<String>,
    #[serde(default)]
    pub linux: Option<String>,
    #[serde(default)]
    pub when: Option<String>,
    #[serde(default)]
    pub args: Option<Value>,
}

#[derive(Debug, Clone)]
pub struct LoadedExtension {
    pub root_dir: PathBuf,
    pub manifest: ExtensionManifest,
    pub is_activated: bool,
}

impl LoadedExtension {
    pub fn id(&self) -> String {
        crate::marketplace::ExtensionInstaller::extension_id(
            &self.manifest.publisher,
            &self.manifest.name,
        )
    }

    pub fn matches_id(&self, id_or_name: &str) -> bool {
        let trimmed = id_or_name.trim();
        !trimmed.is_empty()
            && (self.id().eq_ignore_ascii_case(trimmed)
                || self.manifest.name.eq_ignore_ascii_case(trimmed))
    }

    pub fn is_supported_in_untrusted_workspace(&self) -> bool {
        self.manifest.is_supported_in_untrusted_workspace()
    }

    pub fn untrusted_workspace_support(&self) -> UntrustedWorkspacesSupport {
        self.manifest.untrusted_workspace_support()
    }

    pub fn restricted_configuration_keys(&self) -> Vec<String> {
        self.manifest.restricted_configuration_keys()
    }

    pub fn effective_activation_events(&self) -> Vec<String> {
        self.manifest.effective_activation_events()
    }

    pub fn matches_activation_event(&self, event: &str) -> bool {
        self.manifest.matches_activation_event(event)
    }

    pub fn matches_workspace(&self, workspace_roots: &[PathBuf]) -> bool {
        self.manifest.matches_workspace(workspace_roots)
    }

    /// Resolve the best matching `l10n` bundle file for `locale` inside this extension's `l10n` dir.
    pub fn resolve_l10n_bundle_path(&self, locale: &str) -> Option<PathBuf> {
        let rel = self.manifest.l10n.as_deref()?.trim();
        if rel.is_empty() {
            return None;
        }
        let l10n_dir = self
            .root_dir
            .join(rel.trim_start_matches("./").trim_start_matches(".\\"));
        if !l10n_dir.is_dir() {
            return None;
        }
        for loc in locale_fallback_chain(locale) {
            let candidate = l10n_dir.join(format!("bundle.l10n.{loc}.json"));
            if candidate.is_file() {
                return Some(candidate);
            }
        }
        let default_bundle = l10n_dir.join("bundle.l10n.json");
        if default_bundle.is_file() {
            return Some(default_bundle);
        }
        None
    }

    /// Extract contributed language packs from `contributes.localizations`.
    pub fn localization_packs(&self) -> Vec<RegisteredLanguagePack> {
        let Some(localizations) = self
            .manifest
            .contributes
            .as_ref()
            .and_then(|c| c.localizations.as_ref())
        else {
            return Vec::new();
        };
        let ext_id = self.id();
        localizations
            .iter()
            .filter_map(|loc| {
                let lang_id = normalize_locale_tag(&loc.language_id);
                if lang_id.is_empty() {
                    return None;
                }
                let vscode_path = loc
                    .translations
                    .iter()
                    .find(|t| t.id.eq_ignore_ascii_case("vscode"))
                    .map(|t| {
                        let rel = t.path.trim_start_matches("./").trim_start_matches(".\\");
                        self.root_dir.join(rel)
                    });
                Some(RegisteredLanguagePack {
                    language_id: lang_id.clone(),
                    language_name: loc
                        .language_name
                        .clone()
                        .unwrap_or_else(|| lang_id.clone()),
                    localized_language_name: loc
                        .localized_language_name
                        .clone()
                        .or_else(|| loc.language_name.clone())
                        .unwrap_or(lang_id),
                    extension_id: ext_id.clone(),
                    vscode_translation_path: vscode_path,
                })
            })
            .collect()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionSnapshot {
    pub id: String,
    pub extension_path: String,
    pub is_active: bool,
    #[serde(rename = "packageJSON")]
    pub package_json: Value,
    pub extension_kind: u8,
}

impl ExtensionSnapshot {
    pub fn from_loaded(ext: &LoadedExtension) -> Self {
        let id = crate::marketplace::ExtensionInstaller::extension_id(
            &ext.manifest.publisher,
            &ext.manifest.name,
        );
        let package_json = serde_json::to_value(&ext.manifest).unwrap_or_else(|_| {
            serde_json::json!({
                "name": ext.manifest.name,
                "publisher": ext.manifest.publisher,
                "version": ext.manifest.version,
            })
        });
        Self {
            id,
            extension_path: ext.root_dir.to_string_lossy().into_owned(),
            is_active: ext.is_activated,
            package_json,
            extension_kind: ext.manifest.primary_extension_kind_code(),
        }
    }
}

impl From<&LoadedExtension> for ExtensionSnapshot {
    fn from(ext: &LoadedExtension) -> Self {
        Self::from_loaded(ext)
    }
}

#[derive(Debug, Clone)]
pub struct ExtensionLoader {
    search_paths: Vec<PathBuf>,
    extensions: Vec<LoadedExtension>,
}

impl Default for ExtensionLoader {
    fn default() -> Self {
        Self::new()
    }
}

impl ExtensionLoader {
    pub fn new() -> Self {
        Self {
            search_paths: Vec::new(),
            extensions: Vec::new(),
        }
    }

    pub fn add_search_path<P: AsRef<Path>>(&mut self, path: P) {
        self.search_paths.push(path.as_ref().to_path_buf());
    }

    /// Parse manifest from JSON string.
    pub fn parse_manifest(json_str: &str) -> Result<ExtensionManifest, String> {
        serde_json::from_str(json_str).map_err(|e| format!("Failed to parse extension manifest: {}", e))
    }

    /// Parse manifest from JSON string and substitute `%key%` placeholders using `nls`.
    pub fn parse_manifest_with_nls(
        json_str: &str,
        nls: &HashMap<String, String>,
    ) -> Result<ExtensionManifest, String> {
        if nls.is_empty() {
            return Self::parse_manifest(json_str);
        }
        let mut root: Value = serde_json::from_str(json_str)
            .map_err(|e| format!("Failed to parse extension manifest: {}", e))?;
        apply_nls_to_manifest_value(&mut root, nls);
        serde_json::from_value(root)
            .map_err(|e| format!("Failed to parse extension manifest: {}", e))
    }

    /// Load extension from directory containing package.json using default English nls.
    pub fn load_from_dir<P: AsRef<Path>>(&mut self, dir: P) -> Result<&LoadedExtension, String> {
        self.load_from_dir_for_locale(dir, "en")
    }

    /// Load extension from directory and resolve `package.nls*.json` for `locale`.
    pub fn load_from_dir_for_locale<P: AsRef<Path>>(
        &mut self,
        dir: P,
        locale: &str,
    ) -> Result<&LoadedExtension, String> {
        let dir_path = dir.as_ref();
        let manifest_path = dir_path.join("package.json");
        let content = std::fs::read_to_string(&manifest_path)
            .map_err(|e| format!("Could not read {}: {}", manifest_path.display(), e))?;

        let nls = load_package_nls_table(dir_path, locale);
        let manifest = Self::parse_manifest_with_nls(&content, &nls)?;
        self.extensions.push(LoadedExtension {
            root_dir: dir_path.to_path_buf(),
            manifest,
            is_activated: false,
        });

        Ok(self.extensions.last().unwrap())
    }

    /// Find extensions that should activate for a given activation event (including explicit
    /// activation events, `*`, VS Code 1.74+ implicit activation events, and `onDebug` hierarchy).
    pub fn extensions_for_event(&self, event: &str) -> Vec<&LoadedExtension> {
        self.extensions
            .iter()
            .filter(|ext| ext.matches_activation_event(event))
            .collect()
    }

    /// Find extensions eligible to activate for `event` given current workspace trust.
    pub fn extensions_for_event_with_trust(
        &self,
        event: &str,
        is_workspace_trusted: bool,
    ) -> Vec<&LoadedExtension> {
        self.extensions_for_event(event)
            .into_iter()
            .filter(|ext| is_workspace_trusted || ext.is_supported_in_untrusted_workspace())
            .collect()
    }

    /// Find extensions whose `workspaceContains:<glob>` activation events match `workspace_roots`.
    pub fn extensions_for_workspace(&self, workspace_roots: &[PathBuf]) -> Vec<&LoadedExtension> {
        self.extensions
            .iter()
            .filter(|ext| ext.matches_workspace(workspace_roots))
            .collect()
    }

    /// Find extensions matching `workspaceContains:<glob>` that are permitted under `is_workspace_trusted`.
    pub fn extensions_for_workspace_with_trust(
        &self,
        workspace_roots: &[PathBuf],
        is_workspace_trusted: bool,
    ) -> Vec<&LoadedExtension> {
        self.extensions_for_workspace(workspace_roots)
            .into_iter()
            .filter(|ext| is_workspace_trusted || ext.is_supported_in_untrusted_workspace())
            .collect()
    }

    /// Build a complete `ExtensionContributionRegistry` from all currently loaded extensions.
    pub fn contribution_registry(&self) -> ExtensionContributionRegistry {
        ExtensionContributionRegistry::from_loader(self)
    }

    /// Insert an already-loaded extension directly (useful for testing or programmatic registration).
    pub fn add_loaded_extension(&mut self, ext: LoadedExtension) {
        self.extensions.push(ext);
    }

    /// Remove an extension from the loader by ID or name (e.g., on uninstall).
    pub fn remove_extension(&mut self, id_or_name: &str) -> Option<LoadedExtension> {
        let idx = self.find_index_by_id(id_or_name)?;
        Some(self.extensions.remove(idx))
    }

    /// Collect all restricted configuration keys contributed by loaded extensions.
    pub fn restricted_configuration_keys(&self) -> Vec<String> {
        let mut keys = Vec::new();
        for ext in &self.extensions {
            for k in ext.restricted_configuration_keys() {
                if !keys.contains(&k) {
                    keys.push(k);
                }
            }
        }
        keys
    }

    pub fn loaded_extensions(&self) -> &[LoadedExtension] {
        &self.extensions
    }

    fn find_index_by_id(&self, id_or_name: &str) -> Option<usize> {
        let target = id_or_name.trim();
        if target.is_empty() {
            return None;
        }
        self.extensions
            .iter()
            .position(|e| e.id().eq_ignore_ascii_case(target))
            .or_else(|| {
                self.extensions
                    .iter()
                    .position(|e| e.manifest.name.eq_ignore_ascii_case(target))
            })
    }

    pub fn loaded_extension(&self, id_or_name: &str) -> Option<&LoadedExtension> {
        self.find_index_by_id(id_or_name)
            .and_then(|idx| self.extensions.get(idx))
    }

    pub fn loaded_extension_mut(&mut self, id_or_name: &str) -> Option<&mut LoadedExtension> {
        self.find_index_by_id(id_or_name)
            .and_then(|idx| self.extensions.get_mut(idx))
    }

    /// Mark an extension as activated by its canonical `publisher.name` ID or manifest name (case-insensitive). Returns true if found.
    pub fn activate(&mut self, id_or_name: &str) -> bool {
        if let Some(ext) = self.loaded_extension_mut(id_or_name) {
            ext.is_activated = true;
            true
        } else {
            false
        }
    }

    /// Mark an extension as deactivated by its canonical `publisher.name` ID or manifest name (case-insensitive). Returns true if found.
    pub fn deactivate(&mut self, id_or_name: &str) -> bool {
        if let Some(ext) = self.loaded_extension_mut(id_or_name) {
            ext.is_activated = false;
            true
        } else {
            false
        }
    }

    /// Check if an extension is activated by its canonical `publisher.name` ID or manifest name (case-insensitive).
    pub fn is_activated(&self, id_or_name: &str) -> bool {
        self.loaded_extension(id_or_name)
            .is_some_and(|e| e.is_activated)
    }

    /// Return serializable snapshots of all loaded extensions.
    pub fn snapshots(&self) -> Vec<ExtensionSnapshot> {
        self.extensions
            .iter()
            .map(ExtensionSnapshot::from_loaded)
            .collect()
    }

    /// Look up a loaded extension snapshot by canonical ID or manifest name (case-insensitive).
    pub fn snapshot_for(&self, extension_id: &str) -> Option<ExtensionSnapshot> {
        self.loaded_extension(extension_id)
            .map(ExtensionSnapshot::from_loaded)
    }
}

/// Load and merge `package.nls.json` + locale-chain `package.nls.<locale>.json` files from `dir`.
pub fn load_package_nls_table(dir: &Path, locale: &str) -> HashMap<String, String> {
    let mut table = HashMap::new();
    let dir_entries: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok().map(|entry| entry.path()))
        .collect();

    let load_matching_file = |filename: &str, out: &mut HashMap<String, String>| {
        let matched = dir_entries.iter().find(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.eq_ignore_ascii_case(filename))
        });
        if let Some(path) = matched {
            if let Ok(raw) = std::fs::read_to_string(path) {
                if let Ok(parsed) = parse_nls_bundle_json(&raw) {
                    out.extend(parsed);
                }
            }
        }
    };

    load_matching_file("package.nls.json", &mut table);
    for loc in locale_fallback_chain(locale).into_iter().rev() {
        load_matching_file(&format!("package.nls.{loc}.json"), &mut table);
    }
    table
}

/// Replace `%key%` tokens inside a string using `nls`, leaving unknown placeholders untouched.
pub fn substitute_nls_placeholders(input: &str, nls: &HashMap<String, String>) -> String {
    if nls.is_empty() || !input.contains('%') {
        return input.to_string();
    }
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if let Some(rel_end) = input[i + 1..].find('%') {
                let key = &input[i + 1..i + 1 + rel_end];
                if !key.is_empty() && !key.contains('\n') {
                    if let Some(replacement) = nls.get(key) {
                        out.push_str(replacement);
                        i += 2 + rel_end;
                        continue;
                    }
                }
            }
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn substitute_nls_in_json_value(value: &mut Value, nls: &HashMap<String, String>) {
    match value {
        Value::String(s) => {
            *s = substitute_nls_placeholders(s, nls);
        }
        Value::Array(arr) => {
            for item in arr {
                substitute_nls_in_json_value(item, nls);
            }
        }
        Value::Object(map) => {
            for v in map.values_mut() {
                substitute_nls_in_json_value(v, nls);
            }
        }
        _ => {}
    }
}

/// Apply `%key%` localization to `displayName`, `description`, and all nested strings under
/// `contributes` in a parsed extension `package.json` value.
pub fn apply_nls_to_manifest_value(root: &mut Value, nls: &HashMap<String, String>) {
    if nls.is_empty() {
        return;
    }
    let Some(obj) = root.as_object_mut() else {
        return;
    };
    for top_field in ["displayName", "description"] {
        if let Some(val @ Value::String(_)) = obj.get_mut(top_field) {
            substitute_nls_in_json_value(val, nls);
        }
    }
    if let Some(contributes) = obj.get_mut("contributes") {
        substitute_nls_in_json_value(contributes, nls);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_manifest() {
        let json = r#"{
            "name": "rustcode-sample",
            "publisher": "rustcode",
            "version": "1.0.0",
            "main": "./out/extension.js",
            "activationEvents": [
                "onLanguage:rust",
                "onCommand:sample.helloWorld"
            ],
            "contributes": {
                "commands": [
                    {
                        "command": "sample.helloWorld",
                        "title": "Hello World",
                        "category": "Sample"
                    }
                ],
                "languages": [
                    {
                        "id": "rust",
                        "extensions": [".rs"],
                        "aliases": ["Rust", "rust"]
                    }
                ]
            }
        }"#;

        let manifest = ExtensionLoader::parse_manifest(json).unwrap();
        assert_eq!(manifest.name, "rustcode-sample");
        assert_eq!(manifest.publisher, "rustcode");
        assert_eq!(manifest.activation_events.len(), 2);

        let contributes = manifest.contributes.unwrap();
        let commands = contributes.commands.unwrap();
        assert_eq!(commands.len(), 1);
        assert_eq!(commands[0].command, "sample.helloWorld");

        let languages = contributes.languages.unwrap();
        assert_eq!(languages[0].id, "rust");
        assert_eq!(languages[0].extensions, vec![".rs"]);
        assert!(contributes.debuggers.is_none());
        assert!(contributes.task_definitions.is_none());
        assert!(contributes.authentication.is_none());
    }

    #[test]
    fn test_parse_manifest_m2_contributions() {
        let json = r#"{
            "name": "rustcode-m2-ext",
            "publisher": "rustcode",
            "version": "1.0.0",
            "contributes": {
                "debuggers": [
                    {
                        "type": "lldb",
                        "label": "LLDB",
                        "languages": ["rust", "cpp"]
                    }
                ],
                "taskDefinitions": [
                    {
                        "type": "cargo",
                        "required": ["command"]
                    }
                ],
                "authentication": [
                    {
                        "id": "github",
                        "label": "GitHub"
                    }
                ]
            }
        }"#;

        let manifest = ExtensionLoader::parse_manifest(json).unwrap();
        let contributes = manifest.contributes.unwrap();
        let debuggers = contributes.debuggers.unwrap();
        assert_eq!(debuggers.len(), 1);
        assert_eq!(debuggers[0].debugger_type, "lldb");
        assert_eq!(debuggers[0].languages, vec!["rust", "cpp"]);

        let task_defs = contributes.task_definitions.unwrap();
        assert_eq!(task_defs.len(), 1);
        assert_eq!(task_defs[0].task_type, "cargo");
        assert_eq!(task_defs[0].required, vec!["command"]);

        let auth = contributes.authentication.unwrap();
        assert_eq!(auth.len(), 1);
        assert_eq!(auth[0].id, "github");
        assert_eq!(auth[0].label, "GitHub");
    }

    #[test]
    fn test_parse_manifest_custom_editors_and_selector_matching() {
        let json = r#"{
            "name": "cat-scratch",
            "publisher": "rustcode",
            "version": "1.0.0",
            "contributes": {
                "customEditors": [
                    {
                        "viewType": "catEdit.catScratch",
                        "displayName": "Cat Scratch",
                        "selector": [
                            { "filenamePattern": "*.cscratch" },
                            { "filenamePattern": "**/notes-*.txt" }
                        ],
                        "priority": "default"
                    }
                ]
            }
        }"#;

        let manifest = ExtensionLoader::parse_manifest(json).unwrap();
        let contributes = manifest.contributes.unwrap();
        assert_eq!(contributes.custom_editors.len(), 1);
        let ce = &contributes.custom_editors[0];
        assert_eq!(ce.view_type, "catEdit.catScratch");
        assert_eq!(ce.display_name, "Cat Scratch");
        assert_eq!(ce.priority.as_deref(), Some("default"));
        assert!(ce.matches_path("file:///workspace/demo.cscratch"));
        assert!(ce.matches_path("/workspace/sub/notes-alpha.txt"));
        assert!(!ce.matches_path("file:///workspace/main.rs"));
    }

    #[test]
    fn test_custom_editor_selector_nested_paths_and_separators() {
        let nested_ce = CustomEditorContribution {
            view_type: "catEdit.nested".to_string(),
            display_name: "Nested".to_string(),
            selector: vec![CustomEditorSelector {
                filename_pattern: "**/sub/*.cscratch".to_string(),
                scheme: None,
            }],
            priority: None,
        };
        assert!(nested_ce.matches_path("/a/sub/demo.cscratch"));
        assert!(nested_ce.matches_path("file:///a/sub/demo.cscratch"));
        assert!(nested_ce.matches_path("sub/demo.cscratch"));
        assert!(nested_ce.matches_path("C:\\a\\sub\\demo.cscratch"));
        assert!(!nested_ce.matches_path("/a/xsub/demo.cscratch"));
        assert!(!nested_ce.matches_path("/a/demo.cscratch"));

        let win_ce = CustomEditorContribution {
            view_type: "hex.win".to_string(),
            display_name: "Win".to_string(),
            selector: vec![CustomEditorSelector {
                filename_pattern: "sub\\*.bin".to_string(),
                scheme: None,
            }],
            priority: None,
        };
        assert!(win_ce.matches_path("sub\\demo.bin"));
        assert!(win_ce.matches_path("sub/demo.bin"));
        assert!(!win_ce.matches_path("demo.bin"));

        let ext_ce = CustomEditorContribution {
            view_type: "hex.ext".to_string(),
            display_name: "Ext".to_string(),
            selector: vec![CustomEditorSelector {
                filename_pattern: "*.bin".to_string(),
                scheme: None,
            }],
            priority: None,
        };
        assert!(!ext_ce.matches_path("foo.bin.txt"));
        assert!(ext_ce.matches_path("C:\\dir\\foo.bin"));
    }

    #[test]
    fn test_extension_snapshot_from_loaded_and_loader_snapshots() {
        let dir = std::env::temp_dir().join(format!(
            "rustcode_manifest_snap_{}",
            std::process::id()
        ));
        let ext_a = dir.join("ext-a");
        let ext_b = dir.join("ext-b");
        std::fs::create_dir_all(&ext_a).unwrap();
        std::fs::create_dir_all(&ext_b).unwrap();
        std::fs::write(
            ext_a.join("package.json"),
            r#"{"name": "hello-world", "publisher": "RustCode", "version": "0.1.0"}"#,
        )
        .unwrap();
        std::fs::write(
            ext_b.join("package.json"),
            r#"{"name": "local-only", "publisher": "", "version": "0.2.0"}"#,
        )
        .unwrap();

        let mut loader = ExtensionLoader::new();
        loader.load_from_dir(&ext_a).unwrap();
        loader.load_from_dir(&ext_b).unwrap();
        assert!(loader.activate("hello-world"));

        let snaps = loader.snapshots();
        assert_eq!(snaps.len(), 2);
        assert_eq!(snaps[0].id, "RustCode.hello-world");
        assert!(snaps[0].is_active);
        assert_eq!(snaps[0].package_json["name"], "hello-world");
        assert_eq!(snaps[0].extension_kind, 1);
        assert_eq!(snaps[1].id, "local-only");
        assert!(!snaps[1].is_active);

        let found = loader.snapshot_for("rustcode.hello-world").unwrap();
        assert_eq!(found.id, "RustCode.hello-world");
        assert!(loader.snapshot_for("missing.ext").is_none());

        // Case-insensitive canonical ID and short manifest name matching
        assert!(loader.is_activated("rustcode.hello-world"));
        assert!(loader.is_activated("HELLO-WORLD"));
        assert_eq!(
            loader.snapshot_for("hello-world").unwrap().id,
            "RustCode.hello-world"
        );
        assert!(loader.deactivate("RustCode.hello-world"));
        assert!(!loader.is_activated("hello-world"));
        assert!(loader.activate("RUSTCODE.hello-world"));
        assert!(loader.is_activated("rustcode.hello-world"));

        let cloned = loader.clone();
        assert_eq!(cloned.snapshots().len(), 2);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_manifest_package_nls_placeholder_substitution_and_fallback() {
        let dir = std::env::temp_dir().join(format!("rustcode_nls_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        std::fs::write(
            dir.join("package.json"),
            r#"{
                "name": "nls-sample",
                "publisher": "rustcode",
                "version": "1.0.0",
                "displayName": "%ext.displayName%",
                "description": "%ext.description%",
                "contributes": {
                    "commands": [
                        { "command": "sample.run", "title": "%cmd.run.title%", "category": "%cmd.cat%" }
                    ],
                    "views": {
                        "explorer": [
                            { "id": "sample.view", "name": "%view.name%" }
                        ]
                    },
                    "menus": {
                        "editor/context": [
                            { "command": "sample.run", "title": "%cmd.run.title%" }
                        ]
                    },
                    "configuration": {
                        "title": "%cfg.title%",
                        "properties": {
                            "sample.flag": {
                                "type": "boolean",
                                "description": "%cfg.flag.desc%"
                            }
                        }
                    }
                }
            }"#,
        )
        .unwrap();

        std::fs::write(
            dir.join("package.nls.json"),
            r#"{
                "ext.displayName": "Sample Extension",
                "ext.description": { "message": "Default EN description", "comment": ["desc"] },
                "cmd.run.title": "Run Sample",
                "cmd.cat": "Sample",
                "view.name": "Sample Tree",
                "cfg.title": "Sample Config",
                "cfg.flag.desc": { "message": "Enable flag", "comment": ["config"] }
            }"#,
        )
        .unwrap();
        std::fs::write(
            dir.join("package.nls.zh.json"),
            r#"{
                "ext.displayName": "示例扩展",
                "cmd.run.title": "运行示例"
            }"#,
        )
        .unwrap();
        std::fs::write(
            dir.join("package.nls.zh-tw.json"),
            r#"{
                "cmd.run.title": "執行範例"
            }"#,
        )
        .unwrap();

        let mut loader = ExtensionLoader::new();
        let ext = loader.load_from_dir_for_locale(&dir, "zh-TW").unwrap();
        assert_eq!(ext.manifest.display_name.as_deref(), Some("示例扩展"));
        assert_eq!(
            ext.manifest.description.as_deref(),
            Some("Default EN description")
        );
        let contrib = ext.manifest.contributes.as_ref().unwrap();
        assert_eq!(
            contrib.commands.as_ref().unwrap()[0].title,
            "執行範例"
        );
        assert_eq!(
            contrib.commands.as_ref().unwrap()[0].category.as_deref(),
            Some("Sample")
        );
        assert_eq!(
            contrib.views.as_ref().unwrap()["explorer"][0].name,
            "Sample Tree"
        );
        assert_eq!(
            contrib.configuration.as_ref().unwrap()["properties"]["sample.flag"]["description"],
            "Enable flag"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_manifest_contributes_localizations_and_language_pack_discovery() {
        let manifest_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let pack_dir = manifest_dir
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("resources/language-packs/de");

        let mut loader = ExtensionLoader::new();
        let ext = loader.load_from_dir_for_locale(&pack_dir, "de").unwrap();
        let packs = ext.localization_packs();
        assert_eq!(packs.len(), 1);
        assert_eq!(packs[0].language_id, "de");
        assert_eq!(packs[0].language_name, "German");
        assert_eq!(packs[0].localized_language_name, "Deutsch");
        assert!(packs[0]
            .vscode_translation_path
            .as_ref()
            .unwrap()
            .exists());
    }

    #[test]
    fn test_manifest_untrusted_workspaces_and_restricted_configuration_parsing() {
        let limited_json = r#"{
            "name": "limited-ext",
            "publisher": "pub",
            "version": "1.0.0",
            "main": "./dist/ext.js",
            "capabilities": {
                "untrustedWorkspaces": {
                    "supported": "limited",
                    "description": "Server path disabled when untrusted",
                    "restrictedConfigurations": ["limitedExt.binaryPath"]
                }
            },
            "contributes": {
                "configuration": {
                    "title": "Limited Ext",
                    "properties": {
                        "limitedExt.enable": { "type": "boolean", "default": true },
                        "limitedExt.secretToolPath": { "type": "string", "restricted": true }
                    }
                }
            }
        }"#;
        let limited = ExtensionLoader::parse_manifest(limited_json).unwrap();
        assert_eq!(
            limited.untrusted_workspace_support(),
            UntrustedWorkspacesSupport::Limited
        );
        assert!(limited.is_supported_in_untrusted_workspace());
        let restricted = limited.restricted_configuration_keys();
        assert!(restricted.contains(&"limitedExt.binaryPath".to_string()));
        assert!(restricted.contains(&"limitedExt.secretToolPath".to_string()));
        assert!(!restricted.contains(&"limitedExt.enable".to_string()));

        let blocked = ExtensionLoader::parse_manifest(
            r#"{
                "name": "blocked-ext",
                "publisher": "pub",
                "version": "1.0.0",
                "main": "./ext.js",
                "capabilities": { "untrustedWorkspaces": { "supported": false } }
            }"#,
        )
        .unwrap();
        assert_eq!(
            blocked.untrusted_workspace_support(),
            UntrustedWorkspacesSupport::Unsupported
        );
        assert!(!blocked.is_supported_in_untrusted_workspace());

        let allowed = ExtensionLoader::parse_manifest(
            r#"{
                "name": "safe-ext",
                "publisher": "pub",
                "version": "1.0.0",
                "main": "./ext.js",
                "capabilities": { "untrustedWorkspaces": { "supported": true } }
            }"#,
        )
        .unwrap();
        assert_eq!(
            allowed.untrusted_workspace_support(),
            UntrustedWorkspacesSupport::Supported
        );
        assert!(allowed.is_supported_in_untrusted_workspace());

        // Theme/declarative extension without main is always supported even without capabilities field
        let declarative = ExtensionLoader::parse_manifest(
            r#"{ "name": "theme-only", "publisher": "pub", "version": "1.0.0" }"#,
        )
        .unwrap();
        assert!(declarative.is_supported_in_untrusted_workspace());
    }
}
