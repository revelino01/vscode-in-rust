//! Workspace Trust & Restricted Mode management (VS Code parity).
//!
//! Tracks trusted local folders and `vscode-remote://` authority+path URIs,
//! persists trusted-folder grants atomically to `trusted-folders.json` under [`AppPaths`]
//! (with `0o600` permissions on Unix), performs symlink-safe canonicalization with lexical
//! normalization fallback for non-existent paths, provides a schema-driven
//! [`RestrictedSettingsRegistry`], evaluates `security.workspace.trust.untrustedFiles`
//! decisions, supports non-destructive parent revoke, and emits trust state change events
//! via [`Emitter`].

use crate::configuration::ConfigurationService;
use crate::fs::{
    file_uri_to_path, is_file_uri, path_starts_with, paths_equivalent,
    strip_windows_verbatim_prefix,
};
use crate::os_ux::AppPaths;
use parking_lot::RwLock;
use rustcode_base::event::Emitter;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

static PERSIST_TMP_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Workspace-scoped storage key matching VS Code's `BANNER_RESTRICTED_MODE_DISMISSED_KEY`
/// (`src/vs/workbench/contrib/workspace/browser/workspace.contribution.ts`).
pub const BANNER_RESTRICTED_MODE_DISMISSED_KEY: &str =
    "workbench.banner.restrictedMode.dismissed";

// ============================================================================
// Comprehensive Schema-Driven Restricted Settings Registry
// ============================================================================

/// Metadata entry describing a built-in restricted setting (or dotted prefix) whose
/// workspace/folder overrides are blocked in Restricted Mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RestrictedSettingEntry {
    pub key: &'static str,
    pub category: &'static str,
    pub reason: &'static str,
    pub is_prefix: bool,
}

/// Comprehensive built-in catalog of settings restricted in untrusted workspaces
/// (matching VS Code core + popular language/toolchain extensions).
pub const BUILTIN_RESTRICTED_SETTINGS: &[RestrictedSettingEntry] = &[
    // Terminal shells, profiles, arguments, and environment injection
    RestrictedSettingEntry {
        key: "terminal.integrated.shell.",
        category: "terminal",
        reason: "Defines an executable shell path launched by the integrated terminal",
        is_prefix: true,
    },
    RestrictedSettingEntry {
        key: "terminal.integrated.shellArgs.",
        category: "terminal",
        reason: "Passes arbitrary arguments when launching the integrated terminal shell",
        is_prefix: true,
    },
    RestrictedSettingEntry {
        key: "terminal.integrated.profiles.",
        category: "terminal",
        reason: "Defines custom executable terminal profiles",
        is_prefix: true,
    },
    RestrictedSettingEntry {
        key: "terminal.integrated.defaultProfile.",
        category: "terminal",
        reason: "Selects the default executable terminal profile",
        is_prefix: true,
    },
    RestrictedSettingEntry {
        key: "terminal.integrated.automationProfile.",
        category: "terminal",
        reason: "Defines the shell profile used for task and debug automation",
        is_prefix: true,
    },
    RestrictedSettingEntry {
        key: "terminal.integrated.automationShell.",
        category: "terminal",
        reason: "Defines the shell executable used for task and debug automation",
        is_prefix: true,
    },
    RestrictedSettingEntry {
        key: "terminal.integrated.env.",
        category: "terminal",
        reason: "Injects environment variables (e.g. PATH, LD_PRELOAD) into terminal shells",
        is_prefix: true,
    },
    RestrictedSettingEntry {
        key: "terminal.integrated.cwd",
        category: "terminal",
        reason: "Overrides the initial working directory for integrated terminals",
        is_prefix: false,
    },
    RestrictedSettingEntry {
        key: "terminal.integrated.splitCwd",
        category: "terminal",
        reason: "Controls working directory resolution for split terminals",
        is_prefix: false,
    },
    RestrictedSettingEntry {
        key: "terminal.external.linuxExec",
        category: "terminal",
        reason: "Defines external terminal executable on Linux",
        is_prefix: false,
    },
    RestrictedSettingEntry {
        key: "terminal.external.osxExec",
        category: "terminal",
        reason: "Defines external terminal application on macOS",
        is_prefix: false,
    },
    RestrictedSettingEntry {
        key: "terminal.external.windowsExec",
        category: "terminal",
        reason: "Defines external terminal executable on Windows",
        is_prefix: false,
    },
    // Task execution & build script auto-detection
    RestrictedSettingEntry {
        key: "task.allowAutomaticTasks",
        category: "tasks",
        reason: "Controls automatic execution of folder tasks when opening a workspace",
        is_prefix: false,
    },
    RestrictedSettingEntry {
        key: "task.autoDetect",
        category: "tasks",
        reason: "Runs task providers that may invoke workspace build tools",
        is_prefix: false,
    },
    RestrictedSettingEntry {
        key: "task.problemMatchers.neverPrompt",
        category: "tasks",
        reason: "Suppresses task execution prompts",
        is_prefix: false,
    },
    RestrictedSettingEntry {
        key: "npm.autoDetect",
        category: "tasks",
        reason: "Auto-detects npm scripts from workspace package.json",
        is_prefix: false,
    },
    RestrictedSettingEntry {
        key: "npm.packageManager",
        category: "tasks",
        reason: "Selects the executable package manager used to run scripts",
        is_prefix: false,
    },
    RestrictedSettingEntry {
        key: "npm.scriptRunner",
        category: "tasks",
        reason: "Selects the executable script runner for npm tasks",
        is_prefix: false,
    },
    RestrictedSettingEntry {
        key: "gulp.autoDetect",
        category: "tasks",
        reason: "Invokes Gulp in the workspace to discover tasks",
        is_prefix: false,
    },
    RestrictedSettingEntry {
        key: "grunt.autoDetect",
        category: "tasks",
        reason: "Invokes Grunt in the workspace to discover tasks",
        is_prefix: false,
    },
    RestrictedSettingEntry {
        key: "jake.autoDetect",
        category: "tasks",
        reason: "Invokes Jake in the workspace to discover tasks",
        is_prefix: false,
    },
    // Debug adapters & runtimes
    RestrictedSettingEntry {
        key: "debug.javascript.defaultRuntimeExecutable",
        category: "debug",
        reason: "Defines the runtime executable launched during JS/TS debugging",
        is_prefix: false,
    },
    RestrictedSettingEntry {
        key: "debug.javascript.terminalOptions",
        category: "debug",
        reason: "Configures shell/env options for debug terminals",
        is_prefix: false,
    },
    RestrictedSettingEntry {
        key: "debug.javascript.debugByLinkOptions",
        category: "debug",
        reason: "Controls auto-launching debugger on clicked links",
        is_prefix: false,
    },
    RestrictedSettingEntry {
        key: "debug.node.autoAttach",
        category: "debug",
        reason: "Controls automatic debugger attachment to Node.js processes",
        is_prefix: false,
    },
    RestrictedSettingEntry {
        key: "lldb.executable",
        category: "debug",
        reason: "Defines LLDB debugger executable path",
        is_prefix: false,
    },
    RestrictedSettingEntry {
        key: "lldb.library",
        category: "debug",
        reason: "Loads a native shared library into the LLDB debug adapter",
        is_prefix: false,
    },
    // Git & SCM binaries / auth
    RestrictedSettingEntry {
        key: "git.path",
        category: "git",
        reason: "Defines the Git executable invoked by source control",
        is_prefix: false,
    },
    RestrictedSettingEntry {
        key: "git.enabled",
        category: "git",
        reason: "Controls Git repository command execution",
        is_prefix: false,
    },
    RestrictedSettingEntry {
        key: "git.autoRepositoryDetection",
        category: "git",
        reason: "Controls automatic discovery and inspection of Git repositories",
        is_prefix: false,
    },
    RestrictedSettingEntry {
        key: "git.autofetch",
        category: "git",
        reason: "Automatically executes Git fetch against remote repositories",
        is_prefix: false,
    },
    RestrictedSettingEntry {
        key: "git.terminalAuthentication",
        category: "git",
        reason: "Configures Git credential helper integration in terminals",
        is_prefix: false,
    },
    RestrictedSettingEntry {
        key: "git.scanRepositories",
        category: "git",
        reason: "Specifies paths scanned for Git repositories",
        is_prefix: false,
    },
    RestrictedSettingEntry {
        key: "git.allowForcePush",
        category: "git",
        reason: "Allows destructive force-push operations",
        is_prefix: false,
    },
    RestrictedSettingEntry {
        key: "git.allowNoVerifyCommit",
        category: "git",
        reason: "Allows bypassing Git pre-commit/commit-msg hooks",
        is_prefix: false,
    },
    RestrictedSettingEntry {
        key: "git.hooksPath",
        category: "git",
        reason: "Redirects Git hook scripts to an arbitrary path",
        is_prefix: false,
    },
    RestrictedSettingEntry {
        key: "git.sshCommand",
        category: "git",
        reason: "Overrides SSH executable invoked by Git",
        is_prefix: false,
    },
    // Language servers & toolchains
    RestrictedSettingEntry {
        key: "typescript.tsdk",
        category: "lsp",
        reason: "Loads workspace-local JavaScript code as the TypeScript language server",
        is_prefix: false,
    },
    RestrictedSettingEntry {
        key: "typescript.tsserver.nodePath",
        category: "lsp",
        reason: "Defines the Node.js executable for tsserver",
        is_prefix: false,
    },
    RestrictedSettingEntry {
        key: "typescript.tsserver.pluginPaths",
        category: "lsp",
        reason: "Loads external JavaScript plugins into tsserver",
        is_prefix: false,
    },
    RestrictedSettingEntry {
        key: "typescript.npm",
        category: "lsp",
        reason: "Defines the npm binary path used for automatic type acquisition",
        is_prefix: false,
    },
    RestrictedSettingEntry {
        key: "python.defaultInterpreterPath",
        category: "lsp",
        reason: "Defines the Python interpreter executable executed for analysis and tests",
        is_prefix: false,
    },
    RestrictedSettingEntry {
        key: "python.pythonPath",
        category: "lsp",
        reason: "Legacy Python interpreter executable path",
        is_prefix: false,
    },
    RestrictedSettingEntry {
        key: "python.condaPath",
        category: "lsp",
        reason: "Defines the conda executable path",
        is_prefix: false,
    },
    RestrictedSettingEntry {
        key: "python.poetryPath",
        category: "lsp",
        reason: "Defines the poetry executable path",
        is_prefix: false,
    },
    RestrictedSettingEntry {
        key: "python.pipenvPath",
        category: "lsp",
        reason: "Defines the pipenv executable path",
        is_prefix: false,
    },
    RestrictedSettingEntry {
        key: "rust-analyzer.server.path",
        category: "lsp",
        reason: "Defines the rust-analyzer language server executable",
        is_prefix: false,
    },
    RestrictedSettingEntry {
        key: "rust-analyzer.procMacro.server",
        category: "lsp",
        reason: "Defines the proc-macro expander executable",
        is_prefix: false,
    },
    RestrictedSettingEntry {
        key: "rust-analyzer.procMacro.enable",
        category: "lsp",
        reason: "Executes compiled workspace procedural macro code",
        is_prefix: false,
    },
    RestrictedSettingEntry {
        key: "rust-analyzer.cargo.buildScripts.overrideCommand",
        category: "lsp",
        reason: "Executes an arbitrary command for Cargo build script evaluation",
        is_prefix: false,
    },
    RestrictedSettingEntry {
        key: "rust-analyzer.check.overrideCommand",
        category: "lsp",
        reason: "Executes an arbitrary command for rust-analyzer check",
        is_prefix: false,
    },
    RestrictedSettingEntry {
        key: "rust-analyzer.cargo.extraEnv",
        category: "lsp",
        reason: "Injects environment variables into Cargo subprocesses",
        is_prefix: false,
    },
    RestrictedSettingEntry {
        key: "rust-analyzer.runnables.command",
        category: "lsp",
        reason: "Overrides runnable command executable",
        is_prefix: false,
    },
    RestrictedSettingEntry {
        key: "eslint.nodePath",
        category: "lsp",
        reason: "Loads ESLint JavaScript code from a custom path",
        is_prefix: false,
    },
    RestrictedSettingEntry {
        key: "eslint.runtime",
        category: "lsp",
        reason: "Defines the Node.js runtime executable used by ESLint",
        is_prefix: false,
    },
    RestrictedSettingEntry {
        key: "prettier.prettierPath",
        category: "lsp",
        reason: "Loads Prettier JavaScript code from a custom path",
        is_prefix: false,
    },
    RestrictedSettingEntry {
        key: "clangd.path",
        category: "lsp",
        reason: "Defines the clangd language server executable",
        is_prefix: false,
    },
    RestrictedSettingEntry {
        key: "clangd.arguments",
        category: "lsp",
        reason: "Passes custom arguments (e.g. --query-driver) to clangd",
        is_prefix: false,
    },
    RestrictedSettingEntry {
        key: "cmake.cmakePath",
        category: "lsp",
        reason: "Defines the CMake executable path",
        is_prefix: false,
    },
    RestrictedSettingEntry {
        key: "go.alternateTools",
        category: "lsp",
        reason: "Overrides Go toolchain executable paths",
        is_prefix: false,
    },
    RestrictedSettingEntry {
        key: "go.toolsEnvVars",
        category: "lsp",
        reason: "Injects environment variables into Go tools",
        is_prefix: false,
    },
    RestrictedSettingEntry {
        key: "go.goroot",
        category: "lsp",
        reason: "Overrides GOROOT toolchain directory",
        is_prefix: false,
    },
    RestrictedSettingEntry {
        key: "java.jdt.ls.java.home",
        category: "lsp",
        reason: "Defines JDK runtime used for Java language server",
        is_prefix: false,
    },
    RestrictedSettingEntry {
        key: "php.validate.executablePath",
        category: "lsp",
        reason: "Defines PHP executable used for syntax validation",
        is_prefix: false,
    },
    RestrictedSettingEntry {
        key: "php.executablePath",
        category: "lsp",
        reason: "Defines PHP executable path",
        is_prefix: false,
    },
    RestrictedSettingEntry {
        key: "dotnet.dotnetPath",
        category: "lsp",
        reason: "Defines .NET runtime executable path",
        is_prefix: false,
    },
    // Network & HTTP proxy
    RestrictedSettingEntry {
        key: "http.proxy",
        category: "network",
        reason: "Routes outbound HTTP/HTTPS traffic through a custom proxy server",
        is_prefix: false,
    },
    RestrictedSettingEntry {
        key: "http.proxyAuthorization",
        category: "network",
        reason: "Sets outbound HTTP Proxy-Authorization header",
        is_prefix: false,
    },
    RestrictedSettingEntry {
        key: "http.proxyStrictSSL",
        category: "network",
        reason: "Can disable TLS certificate validation for proxied requests",
        is_prefix: false,
    },
    RestrictedSettingEntry {
        key: "http.proxySupport",
        category: "network",
        reason: "Alters HTTP proxy resolution behavior",
        is_prefix: false,
    },
    RestrictedSettingEntry {
        key: "http.systemCertificates",
        category: "network",
        reason: "Alters TLS root certificate loading",
        is_prefix: false,
    },
    RestrictedSettingEntry {
        key: "http.noProxy",
        category: "network",
        reason: "Overrides proxy bypass rules",
        is_prefix: false,
    },
    // Security & trust settings themselves
    RestrictedSettingEntry {
        key: "security.",
        category: "security",
        reason: "Security and Workspace Trust settings cannot be weakened by a workspace",
        is_prefix: true,
    },
    // Extensions, updater & remote binaries
    RestrictedSettingEntry {
        key: "extensions.autoUpdate",
        category: "extensions",
        reason: "Controls automatic extension update policy",
        is_prefix: false,
    },
    RestrictedSettingEntry {
        key: "extensions.autoCheckUpdates",
        category: "extensions",
        reason: "Controls automatic extension update checks",
        is_prefix: false,
    },
    RestrictedSettingEntry {
        key: "extensions.supportUntrustedWorkspaces",
        category: "extensions",
        reason: "Overrides extension Restricted Mode compatibility policy",
        is_prefix: false,
    },
    RestrictedSettingEntry {
        key: "extensions.gallery",
        category: "extensions",
        reason: "Overrides marketplace endpoint URLs",
        is_prefix: false,
    },
    RestrictedSettingEntry {
        key: "update.",
        category: "updater",
        reason: "Prevents workspaces from tampering with auto-updater channel or feed URL",
        is_prefix: true,
    },
    RestrictedSettingEntry {
        key: "remote.SSH.path",
        category: "remote",
        reason: "Defines the SSH executable path for Remote-SSH",
        is_prefix: false,
    },
    RestrictedSettingEntry {
        key: "remote.SSH.configFile",
        category: "remote",
        reason: "Defines SSH config file (which may contain ProxyCommand directives)",
        is_prefix: false,
    },
    RestrictedSettingEntry {
        key: "remote.containers.dockerPath",
        category: "remote",
        reason: "Defines the container engine binary invoked by Dev Containers",
        is_prefix: false,
    },
    RestrictedSettingEntry {
        key: "remote.containers.dockerComposePath",
        category: "remote",
        reason: "Defines the Docker Compose binary invoked by Dev Containers",
        is_prefix: false,
    },
];

/// Schema-driven registry determining which settings are blocked at workspace/folder scope
/// in Restricted Mode. Combines [`BUILTIN_RESTRICTED_SETTINGS`] with extension-contributed
/// `"restricted": true` configuration schema declarations.
#[derive(Debug, Clone)]
pub struct RestrictedSettingsRegistry {
    exact_keys: BTreeMap<String, String>,
    prefixes: Vec<(String, String)>,
}

impl Default for RestrictedSettingsRegistry {
    fn default() -> Self {
        Self::with_builtins()
    }
}

impl RestrictedSettingsRegistry {
    /// Create a registry pre-populated with all [`BUILTIN_RESTRICTED_SETTINGS`].
    pub fn with_builtins() -> Self {
        let mut exact_keys = BTreeMap::new();
        let mut prefixes = Vec::new();
        for entry in BUILTIN_RESTRICTED_SETTINGS {
            if entry.is_prefix {
                prefixes.push((entry.key.to_ascii_lowercase(), entry.reason.to_string()));
            } else {
                exact_keys.insert(entry.key.to_ascii_lowercase(), entry.reason.to_string());
            }
        }
        Self {
            exact_keys,
            prefixes,
        }
    }

    /// Register a single restricted setting key (ignores `files.associations`, which is always safe).
    pub fn register_key(&mut self, key: &str, reason: impl Into<String>) -> bool {
        let norm = key.trim().to_ascii_lowercase();
        if norm.is_empty() || norm == "files.associations" {
            return false;
        }
        self.exact_keys.insert(norm, reason.into()).is_none()
    }

    /// Register a restricted setting key prefix (e.g. `"myext.server."`).
    pub fn register_prefix(&mut self, prefix: &str, reason: impl Into<String>) {
        let norm = prefix.trim().to_ascii_lowercase();
        if norm.is_empty() {
            return;
        }
        if !self.prefixes.iter().any(|(p, _)| p == &norm) {
            self.prefixes.push((norm, reason.into()));
        }
    }

    /// Ingest a VS Code `contributes.configuration` JSON object (or array of configuration
    /// sections) and register every property declaring `"restricted": true` (or
    /// `"scope": "application"` / `"scope": "machine"`).
    pub fn register_from_vscode_schema(&mut self, schema: &Value) -> usize {
        let mut added = 0;
        let sections: Vec<&Value> = match schema {
            Value::Array(arr) => arr.iter().collect(),
            obj @ Value::Object(_) => vec![obj],
            _ => return 0,
        };
        for section in sections {
            let props = section
                .get("properties")
                .and_then(Value::as_object)
                .or_else(|| section.as_object());
            let Some(props) = props else {
                continue;
            };
            for (key, prop_val) in props {
                let Some(prop_obj) = prop_val.as_object() else {
                    continue;
                };
                let is_explicit = prop_obj
                    .get("restricted")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let is_machine_scope = prop_obj
                    .get("scope")
                    .and_then(Value::as_str)
                    .is_some_and(|s| matches!(s, "application" | "machine"));
                if is_explicit || is_machine_scope {
                    let reason = prop_obj
                        .get("description")
                        .or_else(|| prop_obj.get("markdownDescription"))
                        .and_then(Value::as_str)
                        .unwrap_or("Declared restricted by extension configuration schema");
                    if self.register_key(key, reason) {
                        added += 1;
                    }
                }
            }
        }
        added
    }

    /// Return `true` when `key` (or any dotted ancestor prefix) is restricted in Restricted Mode.
    pub fn is_restricted(&self, key: &str) -> bool {
        self.reason_for(key).is_some()
    }

    /// Return the human-readable restriction reason for `key`, if restricted.
    pub fn reason_for(&self, key: &str) -> Option<&str> {
        let trimmed = key.trim();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("files.associations") {
            return None;
        }
        let lower = trimmed.to_ascii_lowercase();
        if let Some(reason) = self.exact_keys.get(&lower) {
            return Some(reason.as_str());
        }
        for (prefix, reason) in &self.prefixes {
            if lower.starts_with(prefix) {
                return Some(reason.as_str());
            }
        }
        // Also match sub-keys beneath an exact restricted object key (e.g. `git.path.foo`).
        for (exact, reason) in &self.exact_keys {
            if lower.len() > exact.len()
                && lower.starts_with(exact.as_str())
                && lower.as_bytes()[exact.len()] == b'.'
            {
                return Some(reason.as_str());
            }
        }
        None
    }

    /// Return all registered exact restricted setting keys (sorted).
    pub fn exact_keys(&self) -> Vec<String> {
        self.exact_keys.keys().cloned().collect()
    }

    /// Push all registered exact restricted keys into a [`ConfigurationService`].
    pub fn apply_to_config(&self, config: &ConfigurationService) {
        config.add_restricted_settings(self.exact_keys.keys().cloned());
    }
}

/// When to display the startup Workspace Trust prompt modal (`security.workspace.trust.startupPrompt`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum StartupPromptMode {
    #[default]
    Once,
    Always,
    Never,
}

impl StartupPromptMode {
    pub fn from_str_lossy(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "always" => Self::Always,
            "never" => Self::Never,
            _ => Self::Once,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Once => "once",
            Self::Always => "always",
            Self::Never => "never",
        }
    }
}

/// When to show the Restricted Mode banner (`security.workspace.trust.banner`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WorkspaceTrustBannerMode {
    Always,
    #[default]
    UntilDismissed,
    Never,
}

impl WorkspaceTrustBannerMode {
    pub fn from_str_lossy(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "always" => Self::Always,
            "never" => Self::Never,
            _ => Self::UntilDismissed,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Always => "always",
            Self::UntilDismissed => "untilDismissed",
            Self::Never => "never",
        }
    }
}

/// Handling of untrusted files opened outside the trusted workspace (`security.workspace.trust.untrustedFiles`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum UntrustedFilesMode {
    #[default]
    Prompt,
    Open,
    NewWindow,
}

impl UntrustedFilesMode {
    pub fn from_str_lossy(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "open" => Self::Open,
            "newwindow" => Self::NewWindow,
            _ => Self::Prompt,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Prompt => "prompt",
            Self::Open => "open",
            Self::NewWindow => "newWindow",
        }
    }
}

/// Decision returned by [`WorkspaceTrustService::evaluate_untrusted_file`] when opening a
/// single file or resource URI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UntrustedFileDecision {
    /// Resource lies under a trusted folder (or Workspace Trust is disabled).
    AllowTrusted,
    /// Open inside the current window without escalating trust (either window is already
    /// restricted, or `security.workspace.trust.untrustedFiles == "open"`).
    AllowUntrusted,
    /// Prompt the user whether to trust the file's folder or open in Restricted Mode.
    PromptUser,
    /// Open the resource in a new Restricted Mode window (`untrustedFiles == "newWindow"`).
    OpenInNewRestrictedWindow,
}

/// Kind of trusted folder entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TrustUriKind {
    #[default]
    Local,
    Remote,
}

/// Persisted trusted folder or `vscode-remote://` entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrustedFolderEntry {
    pub uri: String,
    #[serde(default)]
    pub kind: TrustUriKind,
    #[serde(default)]
    pub trusted_at_epoch_secs: u64,
}

/// Snapshot of resolved `security.workspace.trust.*` settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustSettings {
    pub enabled: bool,
    pub startup_prompt: StartupPromptMode,
    pub banner: WorkspaceTrustBannerMode,
    pub untrusted_files: UntrustedFilesMode,
    pub empty_window: bool,
}

impl Default for TrustSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            startup_prompt: StartupPromptMode::Once,
            banner: WorkspaceTrustBannerMode::UntilDismissed,
            untrusted_files: UntrustedFilesMode::Prompt,
            empty_window: true,
        }
    }
}

impl TrustSettings {
    pub fn from_config(config: &ConfigurationService) -> Self {
        Self {
            enabled: config
                .get::<bool>("security.workspace.trust.enabled")
                .unwrap_or(true),
            startup_prompt: config
                .get::<String>("security.workspace.trust.startupPrompt")
                .map(|s| StartupPromptMode::from_str_lossy(&s))
                .unwrap_or(StartupPromptMode::Once),
            banner: config
                .get::<String>("security.workspace.trust.banner")
                .map(|s| WorkspaceTrustBannerMode::from_str_lossy(&s))
                .unwrap_or(WorkspaceTrustBannerMode::UntilDismissed),
            untrusted_files: config
                .get::<String>("security.workspace.trust.untrustedFiles")
                .map(|s| UntrustedFilesMode::from_str_lossy(&s))
                .unwrap_or(UntrustedFilesMode::Prompt),
            empty_window: config
                .get::<bool>("security.workspace.trust.emptyWindow")
                .unwrap_or(true),
        }
    }
}

/// Event emitted when workspace trust status or trusted-folder list changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustChangeEvent {
    pub is_trusted: bool,
    pub trusted_folders: Vec<TrustedFolderEntry>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PersistedTrustStore {
    #[serde(default = "default_store_version")]
    version: u32,
    #[serde(default)]
    folders: Vec<TrustedFolderEntry>,
    #[serde(default)]
    prompted_workspaces: Vec<String>,
}

fn default_store_version() -> u32 {
    1
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum NormalizedTarget {
    Local(PathBuf),
    Remote {
        authority: String,
        segments: Vec<String>,
        canonical_uri: String,
    },
}

fn is_vscode_remote_uri(raw: &str) -> bool {
    raw.get(..16)
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("vscode-remote://"))
}

fn is_untitled_uri(raw: &str) -> bool {
    raw.get(..9)
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("untitled:"))
}

fn strip_extended_windows_prefix(path: PathBuf) -> PathBuf {
    let stripped = strip_windows_verbatim_prefix(path);
    if let Some(s) = stripped.to_str() {
        if let Some(unc_tail) = s
            .strip_prefix(r"\\?\UNC\")
            .or_else(|| s.strip_prefix(r"\\?\unc\"))
        {
            return PathBuf::from(format!(r"\\{unc_tail}"));
        }
        if let Some(rest) = s.strip_prefix(r"\\?\") {
            return PathBuf::from(rest);
        }
    }
    stripped
}

fn lexical_normalize_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => out.push(normalize_prefix_component(p.as_os_str())),
            Component::RootDir => out.push(Component::RootDir.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(out.components().next_back(), Some(Component::Normal(_))) {
                    out.pop();
                } else if !out.has_root() {
                    out.push(Component::ParentDir.as_os_str());
                }
            }
            Component::Normal(s) => out.push(s),
        }
    }
    out
}

/// Symlink-safe path canonicalization that resolves existing symlinks along the path
/// (or along its longest existing ancestor when the leaf does not yet exist on disk),
/// normalizes `..` / `.`, and strips Windows `\\?\` and `\\?\UNC\` long-path prefixes.
pub fn symlink_safe_canonicalize(path: &Path) -> PathBuf {
    let cleaned = strip_extended_windows_prefix(path.to_path_buf());
    let abs = if cleaned.is_absolute() {
        cleaned
    } else {
        std::env::current_dir()
            .map(|cwd| strip_extended_windows_prefix(cwd).join(&cleaned))
            .unwrap_or(cleaned)
    };

    if let Ok(canon) = std::fs::canonicalize(&abs) {
        return lexical_normalize_path(&strip_extended_windows_prefix(canon));
    }

    // Walk component-by-component so `symlink/..` resolves relative to the symlink target
    // when the symlink exists, and fall back to lexical normalization once a missing segment
    // is reached.
    let mut resolved = PathBuf::new();
    let mut missing_tail = false;
    for comp in abs.components() {
        match comp {
            Component::Prefix(p) => resolved.push(normalize_prefix_component(p.as_os_str())),
            Component::RootDir => resolved.push(Component::RootDir.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if !missing_tail {
                    if let Ok(canon) = std::fs::canonicalize(&resolved) {
                        resolved = strip_extended_windows_prefix(canon);
                    }
                }
                if matches!(resolved.components().next_back(), Some(Component::Normal(_))) {
                    resolved.pop();
                } else if !resolved.has_root() {
                    resolved.push(Component::ParentDir.as_os_str());
                }
            }
            Component::Normal(seg) => {
                resolved.push(seg);
                if !missing_tail {
                    match std::fs::canonicalize(&resolved) {
                        Ok(canon) => resolved = strip_extended_windows_prefix(canon),
                        Err(_) => missing_tail = true,
                    }
                }
            }
        }
    }
    lexical_normalize_path(&resolved)
}

fn normalize_prefix_component(raw: &std::ffi::OsStr) -> std::ffi::OsString {
    #[cfg(windows)]
    {
        if let Some(s) = raw.to_str() {
            if s.len() == 2 && s.as_bytes()[1] == b':' {
                let upper = format!("{}:", (s.as_bytes()[0] as char).to_ascii_uppercase());
                return std::ffi::OsString::from(upper);
            }
        }
    }
    raw.to_os_string()
}

fn normalize_remote_uri(raw: &str) -> Option<(String, Vec<String>, String)> {
    if !is_vscode_remote_uri(raw) {
        return None;
    }
    let rest = &raw[16..];
    let without_query = rest.split(['?', '#']).next().unwrap_or(rest);
    let (raw_auth, raw_path) = match without_query.find('/') {
        Some(idx) => (&without_query[..idx], &without_query[idx..]),
        None => (without_query, "/"),
    };
    let authority = raw_auth.trim().to_ascii_lowercase();
    if authority.is_empty() {
        return None;
    }
    let mut segments: Vec<String> = Vec::new();
    for seg in raw_path.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                let _ = segments.pop();
            }
            other => segments.push(other.to_string()),
        }
    }
    let path_str = if segments.is_empty() {
        "/".to_string()
    } else {
        format!("/{}", segments.join("/"))
    };
    let canonical_uri = format!("vscode-remote://{authority}{path_str}");
    Some((authority, segments, canonical_uri))
}

fn normalize_target(raw: &str) -> Result<NormalizedTarget, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err("Trust target cannot be empty or contain NUL bytes".to_string());
    }
    if is_vscode_remote_uri(trimmed) {
        let (authority, segments, canonical_uri) = normalize_remote_uri(trimmed)
            .ok_or_else(|| format!("Invalid vscode-remote URI '{trimmed}'"))?;
        return Ok(NormalizedTarget::Remote {
            authority,
            segments,
            canonical_uri,
        });
    }
    let raw_path = if is_file_uri(trimmed) {
        file_uri_to_path(trimmed)
    } else {
        PathBuf::from(trimmed)
    };
    Ok(NormalizedTarget::Local(symlink_safe_canonicalize(&raw_path)))
}

fn target_covers(trusted: &NormalizedTarget, candidate: &NormalizedTarget) -> bool {
    match (trusted, candidate) {
        (NormalizedTarget::Local(parent), NormalizedTarget::Local(child)) => {
            path_starts_with(child, parent)
        }
        (
            NormalizedTarget::Remote {
                authority: t_auth,
                segments: t_segs,
                ..
            },
            NormalizedTarget::Remote {
                authority: c_auth,
                segments: c_segs,
                ..
            },
        ) => {
            t_auth == c_auth
                && t_segs.len() <= c_segs.len()
                && t_segs.iter().zip(c_segs.iter()).all(|(a, b)| a == b)
        }
        _ => false,
    }
}

fn targets_equal(a: &NormalizedTarget, b: &NormalizedTarget) -> bool {
    match (a, b) {
        (NormalizedTarget::Local(pa), NormalizedTarget::Local(pb)) => paths_equivalent(pa, pb),
        (
            NormalizedTarget::Remote {
                authority: aa,
                segments: sa,
                ..
            },
            NormalizedTarget::Remote {
                authority: ab,
                segments: sb,
                ..
            },
        ) => aa == ab && sa == sb,
        _ => false,
    }
}

fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Normalizes a local folder path or `vscode-remote://` URI for trust comparisons
/// (resolving existing symlinks safely while still handling non-existent paths).
pub fn normalize_trust_folder_identifier(raw: &str) -> Result<String, String> {
    match normalize_target(raw)? {
        NormalizedTarget::Local(p) => Ok(p.to_string_lossy().into_owned()),
        NormalizedTarget::Remote { canonical_uri, .. } => Ok(canonical_uri),
    }
}

/// Manages Workspace Trust state, trusted folders persistence (`trusted-folders.json`),
/// schema-driven restricted settings, parent-folder inheritance, `vscode-remote://` trust,
/// untrusted-file handling, and trust change events.
#[derive(Clone)]
pub struct WorkspaceTrustService {
    store_file: Option<PathBuf>,
    trusted_folders: Arc<RwLock<Vec<TrustedFolderEntry>>>,
    prompted_workspaces: Arc<RwLock<HashSet<String>>>,
    active_folders: Arc<RwLock<Vec<String>>>,
    settings: Arc<RwLock<TrustSettings>>,
    restricted_registry: Arc<RwLock<RestrictedSettingsRegistry>>,
    current_trusted: Arc<AtomicBool>,
    /// When set, every folder counts as trusted regardless of the trusted-folder list
    /// (headless/embedded windows that never installed an enforcing service).
    assume_trusted: bool,
    pub on_did_change_trust: Emitter<TrustChangeEvent>,
}

impl Default for WorkspaceTrustService {
    fn default() -> Self {
        Self::in_memory()
    }
}

impl WorkspaceTrustService {
    /// Construct a new service optionally backed by a JSON file on disk (loads if present).
    pub fn new(store_file: Option<PathBuf>) -> Self {
        let mut initial_folders = Vec::new();
        let mut initial_prompted = HashSet::new();
        if let Some(ref path) = store_file {
            if let Ok(raw) = std::fs::read_to_string(path) {
                if let Ok(parsed) = serde_json::from_str::<PersistedTrustStore>(&raw) {
                    initial_folders = parsed.folders;
                    initial_prompted = parsed.prompted_workspaces.into_iter().collect();
                }
            }
        }
        let settings = TrustSettings::default();
        let empty_trusted = !settings.enabled || settings.empty_window;
        Self {
            store_file,
            trusted_folders: Arc::new(RwLock::new(initial_folders)),
            prompted_workspaces: Arc::new(RwLock::new(initial_prompted)),
            active_folders: Arc::new(RwLock::new(Vec::new())),
            settings: Arc::new(RwLock::new(settings)),
            restricted_registry: Arc::new(RwLock::new(RestrictedSettingsRegistry::with_builtins())),
            current_trusted: Arc::new(AtomicBool::new(empty_trusted)),
            assume_trusted: false,
            on_did_change_trust: Emitter::new(),
        }
    }

    /// A service for another window: shares trusted folders and restricted settings registry,
    /// with its own active workspace folders.
    pub fn for_new_window(&self) -> Self {
        let settings = self.settings();
        let empty_trusted = !settings.enabled || settings.empty_window;
        Self {
            store_file: self.store_file.clone(),
            trusted_folders: Arc::clone(&self.trusted_folders),
            prompted_workspaces: Arc::clone(&self.prompted_workspaces),
            active_folders: Arc::new(RwLock::new(Vec::new())),
            settings: Arc::new(RwLock::new(settings)),
            restricted_registry: Arc::clone(&self.restricted_registry),
            current_trusted: Arc::new(AtomicBool::new(empty_trusted || self.assume_trusted)),
            assume_trusted: self.assume_trusted,
            on_did_change_trust: Emitter::new(),
        }
    }

    /// A non-enforcing service: every workspace is trusted.
    pub fn assume_trusted() -> Self {
        let mut svc = Self::new(None);
        svc.assume_trusted = true;
        svc.current_trusted.store(true, Ordering::SeqCst);
        svc
    }

    /// Whether this service enforces Restricted Mode (`false` for [`Self::assume_trusted`]).
    pub fn is_enforcing(&self) -> bool {
        !self.assume_trusted
    }

    pub fn in_memory() -> Self {
        Self::new(None)
    }

    pub fn from_app_paths(paths: &AppPaths) -> Self {
        Self::new(Some(paths.trusted_folders_file()))
    }

    pub fn store_file(&self) -> Option<&Path> {
        self.store_file.as_deref()
    }

    pub fn settings(&self) -> TrustSettings {
        self.settings.read().clone()
    }

    /// Query whether `key` is restricted in Restricted Mode according to the built-in catalog
    /// and any registered extension configuration schemas.
    pub fn is_setting_restricted(&self, key: &str) -> bool {
        self.restricted_registry.read().is_restricted(key)
    }

    /// Return the human-readable restriction explanation for `key`, if restricted.
    pub fn setting_restriction_reason(&self, key: &str) -> Option<String> {
        self.restricted_registry
            .read()
            .reason_for(key)
            .map(str::to_string)
    }

    /// Register restricted settings from a VS Code `contributes.configuration` JSON schema.
    pub fn register_restricted_schema(&self, schema: &Value) -> usize {
        self.restricted_registry
            .write()
            .register_from_vscode_schema(schema)
    }

    /// Return a snapshot copy of the [`RestrictedSettingsRegistry`].
    pub fn restricted_settings_registry(&self) -> RestrictedSettingsRegistry {
        self.restricted_registry.read().clone()
    }

    /// Push all registered restricted settings and current trust status into `config`.
    pub fn sync_restricted_settings_to_config(&self, config: &ConfigurationService) {
        self.restricted_registry.read().apply_to_config(config);
        config.set_workspace_trusted(self.is_workspace_trusted());
    }

    /// Synchronize `security.workspace.trust.*` settings from [`ConfigurationService`],
    /// register comprehensive restricted settings, and re-evaluate current workspace trust.
    pub fn sync_from_config(&self, config: &ConfigurationService) -> bool {
        let next_settings = TrustSettings::from_config(config);
        *self.settings.write() = next_settings;
        let trusted = self.recompute_and_emit(false);
        self.restricted_registry.read().apply_to_config(config);
        config.set_workspace_trusted(trusted);
        trusted
    }

    /// Update trust settings directly (primarily for unit tests or programmatic overrides).
    pub fn update_settings(&self, settings: TrustSettings) -> bool {
        *self.settings.write() = settings;
        self.recompute_and_emit(false)
    }

    /// Set the active local workspace folders and/or `vscode-remote://` URIs,
    /// re-evaluating workspace trust. Returns `true` if the active workspace is trusted.
    pub fn set_active_workspace<I, S>(&self, folders: I) -> bool
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let normalized: Vec<String> = folders
            .into_iter()
            .filter_map(|item| normalize_trust_folder_identifier(item.as_ref()).ok())
            .collect();
        *self.active_folders.write() = normalized;
        self.recompute_and_emit(false)
    }

    pub fn active_folders(&self) -> Vec<String> {
        self.active_folders.read().clone()
    }

    /// Current effective Workspace Trust status for the active workspace (or empty window).
    pub fn is_workspace_trusted(&self) -> bool {
        self.current_trusted.load(Ordering::SeqCst)
    }

    /// Check whether a specific folder path or `vscode-remote://` URI is trusted,
    /// respecting `security.workspace.trust.enabled`, symlink-safe canonicalization,
    /// parent-folder inheritance, Windows case-insensitivity, and per-authority+path remote matching.
    pub fn is_folder_trusted(&self, folder_or_uri: &str) -> bool {
        if self.assume_trusted || !self.settings.read().enabled {
            return true;
        }
        let Ok(candidate) = normalize_target(folder_or_uri) else {
            return false;
        };
        let list = self.trusted_folders.read();
        list.iter().any(|entry| {
            normalize_target(&entry.uri)
                .map(|trusted| target_covers(&trusted, &candidate))
                .unwrap_or(false)
        })
    }

    /// Check whether a given resource path or URI (`file://`, `vscode-remote://`, `untitled:`,
    /// or plain filesystem path) is trusted. Resolves symlinks so a link inside a trusted folder
    /// pointing to an untrusted location outside returns `false`.
    pub fn is_resource_trusted(&self, resource: &str) -> bool {
        let settings = self.settings.read().clone();
        if self.assume_trusted || !settings.enabled {
            return true;
        }
        let trimmed = resource.trim();
        if trimmed.is_empty() {
            return false;
        }
        if is_untitled_uri(trimmed) {
            return self.is_workspace_trusted();
        }
        self.is_folder_trusted(trimmed)
    }

    /// Convenience wrapper around [`Self::is_resource_trusted`] taking a [`Path`].
    pub fn is_resource_path_trusted(&self, path: &Path) -> bool {
        self.is_resource_trusted(&path.to_string_lossy())
    }

    /// Determine how opening `resource` should proceed according to `is_resource_trusted`
    /// and `security.workspace.trust.untrustedFiles` (`prompt` | `open` | `newWindow`).
    pub fn evaluate_untrusted_file(&self, resource: &str) -> UntrustedFileDecision {
        if self.is_resource_trusted(resource) {
            return UntrustedFileDecision::AllowTrusted;
        }
        if !self.is_workspace_trusted() {
            return UntrustedFileDecision::AllowUntrusted;
        }
        match self.settings.read().untrusted_files {
            UntrustedFilesMode::Open => UntrustedFileDecision::AllowUntrusted,
            UntrustedFilesMode::Prompt => UntrustedFileDecision::PromptUser,
            UntrustedFilesMode::NewWindow => UntrustedFileDecision::OpenInNewRestrictedWindow,
        }
    }

    /// Compute trust across a list of folders without mutating active workspace state.
    pub fn evaluate_workspace_trust(&self, folders: &[String]) -> bool {
        let settings = self.settings.read().clone();
        if self.assume_trusted || !settings.enabled {
            return true;
        }
        if folders.is_empty() {
            return settings.empty_window;
        }
        folders.iter().all(|f| self.is_folder_trusted(f))
    }

    /// List all persisted trusted folder entries.
    pub fn trusted_folders(&self) -> Vec<TrustedFolderEntry> {
        self.trusted_folders.read().clone()
    }

    /// Trust a local folder path or `vscode-remote://` URI, persist atomically to disk, and
    /// emit change notification. Returns `Ok(true)` if newly added, `Ok(false)` if already present.
    pub fn trust_folder(&self, folder_or_uri: &str) -> Result<bool, String> {
        let target = normalize_target(folder_or_uri)?;
        let (canonical_uri, kind) = match &target {
            NormalizedTarget::Local(p) => (p.to_string_lossy().into_owned(), TrustUriKind::Local),
            NormalizedTarget::Remote { canonical_uri, .. } => {
                (canonical_uri.clone(), TrustUriKind::Remote)
            }
        };

        let added = {
            let mut list = self.trusted_folders.write();
            let already_present = list.iter().any(|existing| {
                normalize_target(&existing.uri)
                    .map(|ex| targets_equal(&ex, &target))
                    .unwrap_or(false)
            });
            if already_present {
                false
            } else {
                list.push(TrustedFolderEntry {
                    uri: canonical_uri,
                    kind,
                    trusted_at_epoch_secs: now_epoch_secs(),
                });
                true
            }
        };

        if added {
            self.persist()?;
            self.recompute_and_emit(true);
        } else {
            self.recompute_and_emit(false);
        }
        Ok(added)
    }

    /// Non-destructively revoke a specific trusted folder entry (`cascade_children = false`
    /// removes ONLY that exact entry, preserving explicitly trusted child and sibling folders).
    /// When `cascade_children = true`, also removes explicitly trusted descendants under it.
    /// Returns the number of entries removed.
    pub fn revoke_folder_trust(
        &self,
        folder_or_uri: &str,
        cascade_children: bool,
    ) -> Result<usize, String> {
        let target = normalize_target(folder_or_uri)?;
        let removed = {
            let mut list = self.trusted_folders.write();
            let before = list.len();
            list.retain(|entry| {
                let Ok(existing) = normalize_target(&entry.uri) else {
                    return true;
                };
                if cascade_children {
                    !target_covers(&target, &existing)
                } else {
                    !targets_equal(&existing, &target)
                }
            });
            before - list.len()
        };
        if removed > 0 {
            self.persist()?;
            self.recompute_and_emit(true);
        }
        Ok(removed)
    }

    /// Remove a specific trusted folder entry from the list without wiping children/siblings
    /// (returns `true` if removed).
    pub fn remove_trusted_folder(&self, folder_or_uri: &str) -> Result<bool, String> {
        Ok(self.revoke_folder_trust(folder_or_uri, false)? > 0)
    }

    /// Trust all currently active workspace folders (grant trust to workspace).
    pub fn grant_active_workspace_trust(&self) -> Result<bool, String> {
        let folders = self.active_folders();
        let mut any_added = false;
        for f in folders {
            if self.trust_folder(&f)? {
                any_added = true;
            }
        }
        Ok(any_added)
    }

    /// Non-destructively revoke trust for the currently active workspace by removing only the
    /// trusted entries that cover the active folders (preserving explicitly trusted sibling and
    /// child entries unless `revoke_active_workspace_trust_with_options(true)` is used).
    pub fn revoke_active_workspace_trust(&self) -> Result<bool, String> {
        self.revoke_active_workspace_trust_with_options(false)
    }

    /// Revoke trust for the currently active workspace with explicit control over whether
    /// explicitly trusted child folders beneath the active folders are also removed.
    pub fn revoke_active_workspace_trust_with_options(
        &self,
        cascade_children: bool,
    ) -> Result<bool, String> {
        let active = self.active_folders();
        let mut active_targets = Vec::new();
        for f in &active {
            if let Ok(t) = normalize_target(f) {
                active_targets.push(t);
            }
        }
        let removed = {
            let mut list = self.trusted_folders.write();
            let before = list.len();
            list.retain(|entry| {
                let Ok(trusted) = normalize_target(&entry.uri) else {
                    return true;
                };
                !active_targets.iter().any(|cand| {
                    target_covers(&trusted, cand)
                        || (cascade_children && target_covers(cand, &trusted))
                })
            });
            list.len() != before
        };
        if removed {
            self.persist()?;
            self.recompute_and_emit(true);
        } else {
            self.recompute_and_emit(false);
        }
        Ok(removed)
    }

    /// Check whether the startup trust prompt modal should be shown for the current untrusted
    /// workspace according to `security.workspace.trust.startupPrompt`.
    pub fn should_show_startup_prompt(&self) -> bool {
        if self.is_workspace_trusted() {
            return false;
        }
        let active = self.active_folders.read();
        if active.is_empty() {
            return false;
        }
        let mode = self.settings.read().startup_prompt;
        match mode {
            StartupPromptMode::Never => false,
            StartupPromptMode::Always => true,
            StartupPromptMode::Once => {
                let key = active.join("|");
                !self.prompted_workspaces.read().contains(&key)
            }
        }
    }

    /// Mark the current workspace as having shown the startup prompt (for `startupPrompt: "once"`).
    pub fn mark_startup_prompt_shown(&self) {
        let active = self.active_folders.read();
        if active.is_empty() {
            return;
        }
        let key = active.join("|");
        if self.prompted_workspaces.write().insert(key) {
            let _ = self.persist();
        }
    }

    fn recompute_and_emit(&self, force_list_emit: bool) -> bool {
        let active = self.active_folders.read().clone();
        let next = self.evaluate_workspace_trust(&active);
        let prev = self.current_trusted.swap(next, Ordering::SeqCst);
        if prev != next || force_list_emit {
            let folders = self.trusted_folders.read().clone();
            self.on_did_change_trust.fire(TrustChangeEvent {
                is_trusted: next,
                trusted_folders: folders,
            });
        }
        next
    }

    fn persist(&self) -> Result<(), String> {
        let Some(ref path) = self.store_file else {
            return Ok(());
        };
        let parent = path
            .parent()
            .ok_or_else(|| format!("Trust store '{}' has no parent directory", path.display()))?;
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        let mut prompted: Vec<String> = self.prompted_workspaces.read().iter().cloned().collect();
        prompted.sort();
        let payload = PersistedTrustStore {
            version: 1,
            folders: self.trusted_folders.read().clone(),
            prompted_workspaces: prompted,
        };
        let mut json = serde_json::to_string_pretty(&payload).map_err(|e| e.to_string())?;
        json.push('\n');

        let seq = PERSIST_TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("trusted-folders.json");
        let tmp = parent.join(format!(".{file_name}.tmp.{}.{seq}", std::process::id()));

        let write_result = (|| -> std::io::Result<()> {
            let mut opts = std::fs::OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            let mut file = opts.open(&tmp)?;
            file.write_all(json.as_bytes())?;
            file.sync_all()?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
            }
            Ok(())
        })();
        if let Err(err) = write_result {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("Failed writing temp trust store: {err}"));
        }

        match std::fs::rename(&tmp, path) {
            Ok(()) => Ok(()),
            Err(err) => {
                if path.exists() {
                    let _ = std::fs::remove_file(path);
                    if std::fs::rename(&tmp, path).is_ok() {
                        return Ok(());
                    }
                }
                let _ = std::fs::remove_file(&tmp);
                Err(format!("Failed replacing trust store: {err}"))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tempfile::tempdir;

    #[test]
    fn test_trust_parent_inheritance_nonexistent_paths_and_persistence() {
        let dir = tempdir().unwrap();
        let paths = AppPaths::for_user_data_dir(dir.path());
        let svc = WorkspaceTrustService::from_app_paths(&paths);

        assert!(svc.is_workspace_trusted());

        #[cfg(windows)]
        let (parent, child, sibling) = (
            r"Z:\nonexistent\Code",
            r"z:\nonexistent\code\sub\..\app",
            r"Z:\nonexistent\CodeExtra\app",
        );
        #[cfg(not(windows))]
        let (parent, child, sibling) = (
            "/nonexistent/Code",
            "/nonexistent/Code/sub/../app",
            "/nonexistent/CodeExtra/app",
        );

        let changes = Arc::new(AtomicUsize::new(0));
        let changes_clone = Arc::clone(&changes);
        let _disp = svc.on_did_change_trust.event().attach(move |_| {
            changes_clone.fetch_add(1, Ordering::SeqCst);
        });

        assert!(!svc.set_active_workspace([child]));
        assert!(!svc.is_workspace_trusted());
        assert!(svc.should_show_startup_prompt());

        assert!(svc.trust_folder(parent).unwrap());
        assert!(svc.is_workspace_trusted());
        assert!(svc.is_folder_trusted(child));
        assert!(!svc.is_folder_trusted(sibling));
        assert!(changes.load(Ordering::SeqCst) >= 2);

        // Atomic save created trusted-folders.json with no lingering temp file.
        assert!(paths.trusted_folders_file().is_file());
        let leftovers: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp."))
            .collect();
        assert!(leftovers.is_empty());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(paths.trusted_folders_file())
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }

        // Reload from persisted trusted-folders.json under AppPaths
        let reloaded = WorkspaceTrustService::from_app_paths(&paths);
        assert!(reloaded.is_folder_trusted(child));
        assert!(!reloaded.is_folder_trusted(sibling));

        // Revoke active workspace trust removes covering parent
        reloaded.set_active_workspace([child]);
        assert!(reloaded.is_workspace_trusted());
        assert!(reloaded.revoke_active_workspace_trust().unwrap());
        assert!(!reloaded.is_workspace_trusted());
    }

    #[test]
    fn test_non_destructive_parent_revoke_and_cascade() {
        let svc = WorkspaceTrustService::in_memory();
        #[cfg(windows)]
        let (parent, child_trusted, child_other, sibling) = (
            r"Z:\ws_revoke\org",
            r"Z:\ws_revoke\org\trusted_repo",
            r"Z:\ws_revoke\org\random_repo",
            r"Z:\ws_revoke\other_org",
        );
        #[cfg(not(windows))]
        let (parent, child_trusted, child_other, sibling) = (
            "/ws_revoke/org",
            "/ws_revoke/org/trusted_repo",
            "/ws_revoke/org/random_repo",
            "/ws_revoke/other_org",
        );

        svc.trust_folder(parent).unwrap();
        svc.trust_folder(child_trusted).unwrap();
        svc.trust_folder(sibling).unwrap();

        // Non-destructive revoke of parent keeps explicitly trusted child & sibling intact.
        assert_eq!(svc.revoke_folder_trust(parent, false).unwrap(), 1);
        assert!(!svc.is_folder_trusted(parent));
        assert!(!svc.is_folder_trusted(child_other));
        assert!(svc.is_folder_trusted(child_trusted));
        assert!(svc.is_folder_trusted(sibling));

        // Non-destructive revoke_active_workspace_trust on parent also preserves child_trusted.
        svc.trust_folder(parent).unwrap();
        svc.set_active_workspace([parent]);
        assert!(svc.revoke_active_workspace_trust().unwrap());
        assert!(!svc.is_workspace_trusted());
        assert!(svc.is_folder_trusted(child_trusted));
        assert!(svc.is_folder_trusted(sibling));

        // Cascade revoke removes parent AND child_trusted, still keeping sibling.
        svc.trust_folder(parent).unwrap();
        assert_eq!(svc.revoke_folder_trust(parent, true).unwrap(), 2);
        assert!(!svc.is_folder_trusted(child_trusted));
        assert!(svc.is_folder_trusted(sibling));
    }

    #[test]
    fn test_restricted_settings_registry_and_schema_ingestion() {
        let mut reg = RestrictedSettingsRegistry::with_builtins();
        for expected in [
            "terminal.integrated.shell.linux",
            "terminal.integrated.shellArgs.windows",
            "terminal.integrated.profiles.osx",
            "terminal.integrated.env.linux",
            "task.allowAutomaticTasks",
            "debug.javascript.defaultRuntimeExecutable",
            "git.path",
            "rust-analyzer.server.path",
            "typescript.tsdk",
            "python.defaultInterpreterPath",
            "http.proxy",
            "security.workspace.trust.enabled",
            "extensions.autoUpdate",
            "update.feedUrl",
            "remote.SSH.configFile",
        ] {
            assert!(reg.is_restricted(expected), "{expected} must be restricted");
        }
        assert!(!reg.is_restricted("editor.fontSize"));
        assert!(!reg.is_restricted("files.associations"));

        let ext_schema = json!({
            "properties": {
                "acme.server.binary": {
                    "type": "string",
                    "restricted": true,
                    "description": "Custom binary executed by Acme LSP"
                },
                "acme.machineToken": {
                    "type": "string",
                    "scope": "machine"
                },
                "acme.color": {
                    "type": "string"
                },
                "files.associations": {
                    "type": "object",
                    "restricted": true
                }
            }
        });
        assert_eq!(reg.register_from_vscode_schema(&ext_schema), 2);
        assert!(reg.is_restricted("acme.server.binary"));
        assert!(reg.is_restricted("acme.machineToken"));
        assert!(!reg.is_restricted("acme.color"));
        assert!(!reg.is_restricted("files.associations"));

        // Wires into ConfigurationService cleanly.
        let cfg = ConfigurationService::new();
        let svc = WorkspaceTrustService::in_memory();
        svc.register_restricted_schema(&ext_schema);
        svc.set_active_workspace(["/nonexistent/untrusted_proj"]);
        assert!(!svc.sync_from_config(&cfg));
        assert!(cfg.is_setting_restricted("acme.server.binary"));
        assert!(cfg.is_setting_restricted("typescript.tsdk"));
        assert!(cfg.is_setting_restricted("python.defaultInterpreterPath"));
    }

    #[test]
    fn test_untrusted_files_modes_and_resource_trust() {
        let svc = WorkspaceTrustService::in_memory();
        #[cfg(windows)]
        let (trusted_dir, inside_file, outside_file) = (
            r"Z:\trust_eval\safe",
            r"Z:\trust_eval\safe\src\main.rs",
            r"Z:\trust_eval\outside\evil.rs",
        );
        #[cfg(not(windows))]
        let (trusted_dir, inside_file, outside_file) = (
            "/trust_eval/safe",
            "/trust_eval/safe/src/main.rs",
            "/trust_eval/outside/evil.rs",
        );

        svc.trust_folder(trusted_dir).unwrap();
        svc.set_active_workspace([trusted_dir]);
        assert!(svc.is_resource_trusted(inside_file));
        assert!(svc.is_resource_path_trusted(Path::new(inside_file)));
        assert!(!svc.is_resource_trusted(outside_file));
        assert!(svc.is_resource_trusted("untitled:Untitled-1"));

        assert_eq!(
            svc.evaluate_untrusted_file(inside_file),
            UntrustedFileDecision::AllowTrusted
        );
        assert_eq!(
            svc.evaluate_untrusted_file(outside_file),
            UntrustedFileDecision::PromptUser
        );

        svc.update_settings(TrustSettings {
            untrusted_files: UntrustedFilesMode::Open,
            ..TrustSettings::default()
        });
        assert_eq!(
            svc.evaluate_untrusted_file(outside_file),
            UntrustedFileDecision::AllowUntrusted
        );

        svc.update_settings(TrustSettings {
            untrusted_files: UntrustedFilesMode::NewWindow,
            ..TrustSettings::default()
        });
        assert_eq!(
            svc.evaluate_untrusted_file(outside_file),
            UntrustedFileDecision::OpenInNewRestrictedWindow
        );

        // assume_trusted makes is_resource_trusted always true.
        let relaxed = WorkspaceTrustService::assume_trusted();
        assert!(relaxed.is_resource_trusted(outside_file));
    }

    #[test]
    fn test_windows_long_and_unc_prefix_normalization() {
        let unc = strip_extended_windows_prefix(PathBuf::from(r"\\?\UNC\server\share\repo"));
        assert_eq!(unc, PathBuf::from(r"\\server\share\repo"));
        let disk = strip_extended_windows_prefix(PathBuf::from(r"\\?\C:\dev\repo"));
        assert_eq!(disk, PathBuf::from(r"C:\dev\repo"));
    }

    #[cfg(unix)]
    #[test]
    fn test_symlink_escape_does_not_inherit_trust() {
        let tmp = tempdir().unwrap();
        let trusted = tmp.path().join("trusted");
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(&trusted).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let link = trusted.join("escape");
        std::os::unix::fs::symlink(&outside, &link).unwrap();

        let svc = WorkspaceTrustService::in_memory();
        svc.trust_folder(&trusted.to_string_lossy()).unwrap();
        assert!(svc.is_resource_path_trusted(&trusted.join("safe.rs")));
        // Existing symlink target and non-existent child beneath symlink are both untrusted!
        assert!(!svc.is_resource_path_trusted(&link));
        assert!(!svc.is_resource_path_trusted(&link.join("new_child.rs")));
    }

    #[test]
    fn test_remote_trust_authority_and_settings() {
        let svc = WorkspaceTrustService::in_memory();
        let remote_parent = "vscode-remote://ssh-remote+devbox/home/alice";
        let remote_child = "vscode-remote://SSH-REMOTE+DEVBOX/home/alice/repo/../app";
        let remote_other_auth = "vscode-remote://ssh-remote+other/home/alice/app";

        svc.trust_folder(remote_parent).unwrap();
        assert!(svc.is_folder_trusted(remote_child));
        assert!(!svc.is_folder_trusted(remote_other_auth));

        svc.set_active_workspace(["/untrusted/project"]);
        assert!(svc.should_show_startup_prompt());
        svc.mark_startup_prompt_shown();
        assert!(!svc.should_show_startup_prompt());

        svc.update_settings(TrustSettings {
            enabled: true,
            startup_prompt: StartupPromptMode::Always,
            untrusted_files: UntrustedFilesMode::Prompt,
            empty_window: false,
            ..TrustSettings::default()
        });
        assert!(svc.should_show_startup_prompt());

        svc.set_active_workspace::<[&str; 0], &str>([]);
        assert!(!svc.is_workspace_trusted());

        svc.update_settings(TrustSettings {
            enabled: false,
            ..TrustSettings::default()
        });
        assert!(svc.is_workspace_trusted());
        assert!(svc.is_folder_trusted(remote_other_auth));
    }

    #[test]
    fn test_workspace_trust_banner_mode_parsing_and_config_sync() {
        assert_eq!(
            WorkspaceTrustBannerMode::default(),
            WorkspaceTrustBannerMode::UntilDismissed
        );
        assert_eq!(
            WorkspaceTrustBannerMode::from_str_lossy("always"),
            WorkspaceTrustBannerMode::Always
        );
        assert_eq!(
            WorkspaceTrustBannerMode::from_str_lossy(" ALWAYS "),
            WorkspaceTrustBannerMode::Always
        );
        assert_eq!(
            WorkspaceTrustBannerMode::from_str_lossy("untilDismissed"),
            WorkspaceTrustBannerMode::UntilDismissed
        );
        assert_eq!(
            WorkspaceTrustBannerMode::from_str_lossy("never"),
            WorkspaceTrustBannerMode::Never
        );
        assert_eq!(
            WorkspaceTrustBannerMode::from_str_lossy("NEVER"),
            WorkspaceTrustBannerMode::Never
        );
        // Invalid values safely default to UntilDismissed.
        assert_eq!(
            WorkspaceTrustBannerMode::from_str_lossy(""),
            WorkspaceTrustBannerMode::UntilDismissed
        );
        assert_eq!(
            WorkspaceTrustBannerMode::from_str_lossy("sometimes"),
            WorkspaceTrustBannerMode::UntilDismissed
        );
        assert_eq!(WorkspaceTrustBannerMode::Always.as_str(), "always");
        assert_eq!(
            WorkspaceTrustBannerMode::UntilDismissed.as_str(),
            "untilDismissed"
        );
        assert_eq!(WorkspaceTrustBannerMode::Never.as_str(), "never");

        let cfg = ConfigurationService::new();
        let svc = WorkspaceTrustService::in_memory();
        assert!(svc.is_setting_restricted("security.workspace.trust.banner"));
        assert_eq!(
            TrustSettings::from_config(&cfg).banner,
            WorkspaceTrustBannerMode::UntilDismissed
        );

        cfg.update(
            "security.workspace.trust.banner",
            json!("never"),
            crate::configuration::ConfigurationTarget::User,
        )
        .unwrap();
        svc.sync_from_config(&cfg);
        assert_eq!(svc.settings().banner, WorkspaceTrustBannerMode::Never);

        cfg.update(
            "security.workspace.trust.banner",
            json!("always"),
            crate::configuration::ConfigurationTarget::User,
        )
        .unwrap();
        svc.sync_from_config(&cfg);
        assert_eq!(svc.settings().banner, WorkspaceTrustBannerMode::Always);

        // Invalid configured value falls back cleanly to UntilDismissed.
        cfg.update(
            "security.workspace.trust.banner",
            json!("not-a-valid-mode"),
            crate::configuration::ConfigurationTarget::User,
        )
        .unwrap();
        svc.sync_from_config(&cfg);
        assert_eq!(
            svc.settings().banner,
            WorkspaceTrustBannerMode::UntilDismissed
        );

        // Untrusted workspace cannot override security.workspace.trust.banner to "never".
        cfg.update(
            "security.workspace.trust.banner",
            json!("untilDismissed"),
            crate::configuration::ConfigurationTarget::User,
        )
        .unwrap();
        svc.set_active_workspace(["/untrusted/repo"]);
        svc.sync_from_config(&cfg);
        cfg.load_workspace_settings(r#"{ "security.workspace.trust.banner": "never" }"#)
            .unwrap();
        svc.sync_from_config(&cfg);
        assert_eq!(
            svc.settings().banner,
            WorkspaceTrustBannerMode::UntilDismissed
        );
    }
}
