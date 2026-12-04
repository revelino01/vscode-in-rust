//! Extension Host Environment & Extensions Registry (`vscode.env`, `vscode.extensions`).

use crate::manifest::{ExtensionLoader, ExtensionSnapshot};
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum ExtEnvEvent {
    ClipboardWritten { text: String },
    ExternalUriOpened { uri: String },
    ExtensionsUpdated { count: usize },
    EnvironmentVariablesUpdated { extension_id: String, scope: Option<String> },
    LogLevelChanged { log_level: u8 },
    ShellChanged { shell: String },
}

pub type ExternalUriMapper = Arc<dyn Fn(&str) -> Result<String, String> + Send + Sync>;

/// VS Code `EnvironmentVariableMutatorType` wire codes (`1=Replace, 2=Append, 3=Prepend`).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum EnvVarMutatorType {
    Replace = 1,
    Append = 2,
    Prepend = 3,
}

impl EnvVarMutatorType {
    pub fn from_wire(val: &Value) -> Option<Self> {
        if let Some(n) = val.as_u64() {
            return match n {
                1 => Some(Self::Replace),
                2 => Some(Self::Append),
                3 => Some(Self::Prepend),
                _ => None,
            };
        }
        if let Some(s) = val.as_str() {
            return match s.trim().to_ascii_lowercase().as_str() {
                "replace" => Some(Self::Replace),
                "append" => Some(Self::Append),
                "prepend" => Some(Self::Prepend),
                _ => None,
            };
        }
        None
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct EnvVarMutatorOptions {
    #[serde(default = "default_true")]
    pub apply_at_process_creation: bool,
    #[serde(default)]
    pub apply_at_shell_integration: bool,
}

fn default_true() -> bool {
    true
}

impl Default for EnvVarMutatorOptions {
    fn default() -> Self {
        Self {
            apply_at_process_creation: true,
            apply_at_shell_integration: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct EnvVarMutator {
    pub variable: String,
    pub mutator_type: EnvVarMutatorType,
    pub value: String,
    #[serde(default)]
    pub options: EnvVarMutatorOptions,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ExtEnvVarCollectionEntry {
    pub extension_id: String,
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(default = "default_true")]
    pub persistent: bool,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub mutators: Vec<EnvVarMutator>,
}

/// Manages extension `EnvironmentVariableCollection` mutations (`env.updateEnvironmentVariables`)
/// and applies them deterministically to spawned PTY/subprocess environments.
#[derive(Clone, Default)]
pub struct ExtHostEnvVarManager {
    /// Ordered list of `(extension_id, scope)` collections preserving registration order.
    collections: Arc<RwLock<Vec<ExtEnvVarCollectionEntry>>>,
    revision: Arc<AtomicU64>,
}

impl ExtHostEnvVarManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn revision(&self) -> u64 {
        self.revision.load(Ordering::SeqCst)
    }

    /// Replace or remove the collection snapshot for `(entry.extension_id, entry.scope)`.
    pub fn update_collection(&self, entry: ExtEnvVarCollectionEntry) {
        let mut guard = self.collections.write();
        if let Some(pos) = guard.iter().position(|c| {
            c.extension_id.eq_ignore_ascii_case(&entry.extension_id) && c.scope == entry.scope
        }) {
            if entry.mutators.is_empty() {
                guard.remove(pos);
            } else {
                guard[pos] = entry;
            }
        } else if !entry.mutators.is_empty() {
            guard.push(entry);
        }
        self.revision.fetch_add(1, Ordering::SeqCst);
    }

    pub fn upsert_mutator(
        &self,
        extension_id: &str,
        scope: Option<String>,
        persistent: bool,
        mutator: EnvVarMutator,
    ) {
        let mut guard = self.collections.write();
        if let Some(coll) = guard.iter_mut().find(|c| {
            c.extension_id.eq_ignore_ascii_case(extension_id) && c.scope == scope
        }) {
            coll.persistent = persistent;
            if let Some(existing) = coll
                .mutators
                .iter_mut()
                .find(|m| env_var_key_eq(&m.variable, &mutator.variable))
            {
                *existing = mutator;
            } else {
                coll.mutators.push(mutator);
            }
        } else {
            guard.push(ExtEnvVarCollectionEntry {
                extension_id: extension_id.to_string(),
                scope,
                persistent,
                description: None,
                mutators: vec![mutator],
            });
        }
        self.revision.fetch_add(1, Ordering::SeqCst);
    }

    pub fn delete_variable(&self, extension_id: &str, scope: Option<&str>, variable: &str) {
        let mut guard = self.collections.write();
        if let Some(pos) = guard.iter().position(|c| {
            c.extension_id.eq_ignore_ascii_case(extension_id) && c.scope.as_deref() == scope
        }) {
            guard[pos]
                .mutators
                .retain(|m| !env_var_key_eq(&m.variable, variable));
            if guard[pos].mutators.is_empty() {
                guard.remove(pos);
            }
            self.revision.fetch_add(1, Ordering::SeqCst);
        }
    }

    pub fn clear_scope(&self, extension_id: &str, scope: Option<&str>) {
        let mut guard = self.collections.write();
        let before = guard.len();
        guard.retain(|c| {
            !(c.extension_id.eq_ignore_ascii_case(extension_id) && c.scope.as_deref() == scope)
        });
        if guard.len() != before {
            self.revision.fetch_add(1, Ordering::SeqCst);
        }
    }

    pub fn clear_extension(&self, extension_id: &str) {
        let mut guard = self.collections.write();
        let before = guard.len();
        guard.retain(|c| !c.extension_id.eq_ignore_ascii_case(extension_id));
        if guard.len() != before {
            self.revision.fetch_add(1, Ordering::SeqCst);
        }
    }

    pub fn clear_non_persistent(&self) {
        let mut guard = self.collections.write();
        let before = guard.len();
        guard.retain(|c| c.persistent);
        if guard.len() != before {
            self.revision.fetch_add(1, Ordering::SeqCst);
        }
    }

    pub fn collections(&self) -> Vec<ExtEnvVarCollectionEntry> {
        self.collections.read().clone()
    }

    pub fn collections_for_extension(&self, extension_id: &str) -> Vec<ExtEnvVarCollectionEntry> {
        self.collections
            .read()
            .iter()
            .filter(|c| c.extension_id.eq_ignore_ascii_case(extension_id))
            .cloned()
            .collect()
    }

    /// Apply all unscoped extension environment variable mutators to `env` (for PTY/process spawn).
    pub fn apply_to_env(&self, env: &mut HashMap<String, String>) {
        self.apply_to_env_for_scope(None, env);
    }

    /// Apply unscoped mutators followed by mutators matching `scope` (e.g. workspace folder URI)
    /// to `env`. Respects `options.apply_at_process_creation` and case-insensitive key lookup on Windows.
    pub fn apply_to_env_for_scope(&self, scope: Option<&str>, env: &mut HashMap<String, String>) {
        let guard = self.collections.read();
        // Pass 1: global (unscoped) collections
        for coll in guard.iter().filter(|c| c.scope.is_none()) {
            apply_mutators_to_map(&coll.mutators, env);
        }
        // Pass 2: scoped collections matching `scope`
        if let Some(target_scope) = scope.map(str::trim).filter(|s| !s.is_empty()) {
            for coll in guard
                .iter()
                .filter(|c| c.scope.as_deref().is_some_and(|s| s == target_scope))
            {
                apply_mutators_to_map(&coll.mutators, env);
            }
        }
    }

    pub fn handle_rpc_call(&self, method: &str, params: &Value) -> Result<Value, String> {
        match method {
            "env.updateEnvironmentVariables" => {
                let extension_id = params
                    .get("extensionId")
                    .or_else(|| params.get("id"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| "Missing 'extensionId' parameter".to_string())?
                    .to_string();
                let scope = params
                    .get("scope")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                let persistent = params
                    .get("persistent")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                let description = params
                    .get("description")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                if params.get("clear").and_then(Value::as_bool) == Some(true) {
                    self.clear_scope(&extension_id, scope.as_deref());
                    return Ok(json!({ "updated": true, "count": 0 }));
                }
                if let Some(del_var) = params.get("deleteVariable").and_then(Value::as_str) {
                    self.delete_variable(&extension_id, scope.as_deref(), del_var);
                    return Ok(json!({ "updated": true }));
                }
                let mut mutators = Vec::new();
                if let Some(arr) = params.get("mutators").and_then(Value::as_array) {
                    for item in arr {
                        let Some(variable) = item
                            .get("variable")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        else {
                            continue;
                        };
                        let Some(mutator_type) = item
                            .get("type")
                            .or_else(|| item.get("mutatorType"))
                            .and_then(EnvVarMutatorType::from_wire)
                        else {
                            continue;
                        };
                        let value = item
                            .get("value")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        let opts_val = item.get("options");
                        let options = EnvVarMutatorOptions {
                            apply_at_process_creation: opts_val
                                .and_then(|o| o.get("applyAtProcessCreation"))
                                .and_then(Value::as_bool)
                                .unwrap_or(true),
                            apply_at_shell_integration: opts_val
                                .and_then(|o| o.get("applyAtShellIntegration"))
                                .and_then(Value::as_bool)
                                .unwrap_or(false),
                        };
                        mutators.push(EnvVarMutator {
                            variable: variable.to_string(),
                            mutator_type,
                            value,
                            options,
                        });
                    }
                }
                let count = mutators.len();
                self.update_collection(ExtEnvVarCollectionEntry {
                    extension_id,
                    scope,
                    persistent,
                    description,
                    mutators,
                });
                Ok(json!({ "updated": true, "count": count }))
            }
            _ => Err(format!("Unsupported envVar RPC method: {method}")),
        }
    }
}

fn env_var_key_eq(a: &str, b: &str) -> bool {
    if cfg!(windows) {
        a.eq_ignore_ascii_case(b)
    } else {
        a == b
    }
}

fn find_env_key(env: &HashMap<String, String>, variable: &str) -> Option<String> {
    if env.contains_key(variable) {
        return Some(variable.to_string());
    }
    if cfg!(windows) {
        env.keys()
            .find(|k| k.eq_ignore_ascii_case(variable))
            .cloned()
    } else {
        None
    }
}

fn apply_mutators_to_map(mutators: &[EnvVarMutator], env: &mut HashMap<String, String>) {
    for m in mutators {
        if !m.options.apply_at_process_creation {
            continue;
        }
        let existing_key = find_env_key(env, &m.variable);
        match m.mutator_type {
            EnvVarMutatorType::Replace => {
                let key = existing_key.unwrap_or_else(|| m.variable.clone());
                env.insert(key, m.value.clone());
            }
            EnvVarMutatorType::Append => {
                let key = existing_key.unwrap_or_else(|| m.variable.clone());
                let cur = env.get(&key).cloned().unwrap_or_default();
                env.insert(key, format!("{cur}{}", m.value));
            }
            EnvVarMutatorType::Prepend => {
                let key = existing_key.unwrap_or_else(|| m.variable.clone());
                let cur = env.get(&key).cloned().unwrap_or_default();
                env.insert(key, format!("{}{cur}", m.value));
            }
        }
    }
}

pub type EnvEventListener = Arc<dyn Fn(&ExtEnvEvent) + Send + Sync>;

pub trait ClipboardBackend: Send + Sync {
    fn read_text(&self) -> Result<String, String>;
    fn write_text(&self, text: &str) -> Result<(), String>;
}

#[derive(Debug, Clone, Default)]
pub struct InMemoryClipboardBackend {
    text: Arc<RwLock<String>>,
}

impl InMemoryClipboardBackend {
    pub fn new() -> Self {
        Self::default()
    }
}

impl ClipboardBackend for InMemoryClipboardBackend {
    fn read_text(&self) -> Result<String, String> {
        Ok(self.text.read().clone())
    }

    fn write_text(&self, text: &str) -> Result<(), String> {
        *self.text.write() = text.to_string();
        Ok(())
    }
}

/// Adapter bridging a shared `rustcode_platform::os_ux::ClipboardBackend` into
/// `rustcode_ext_host::env::ClipboardBackend`.
#[derive(Clone)]
pub struct PlatformClipboardAdapter {
    backend: Arc<dyn rustcode_platform::os_ux::ClipboardBackend>,
}

impl std::fmt::Debug for PlatformClipboardAdapter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PlatformClipboardAdapter").finish()
    }
}

impl PlatformClipboardAdapter {
    pub fn new(backend: Arc<dyn rustcode_platform::os_ux::ClipboardBackend>) -> Self {
        Self { backend }
    }

    pub fn inner(&self) -> &Arc<dyn rustcode_platform::os_ux::ClipboardBackend> {
        &self.backend
    }
}

impl From<Arc<dyn rustcode_platform::os_ux::ClipboardBackend>> for PlatformClipboardAdapter {
    fn from(backend: Arc<dyn rustcode_platform::os_ux::ClipboardBackend>) -> Self {
        Self::new(backend)
    }
}

impl ClipboardBackend for PlatformClipboardAdapter {
    fn read_text(&self) -> Result<String, String> {
        self.backend.read_text()
    }

    fn write_text(&self, text: &str) -> Result<(), String> {
        self.backend.write_text(text)
    }
}

#[derive(Debug, Clone)]
pub struct OsClipboardBackend {
    inner: Arc<rustcode_platform::os_ux::ArboardClipboardBackend>,
    fallback: InMemoryClipboardBackend,
    fallback_on_unavailable: bool,
}

impl Default for OsClipboardBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl OsClipboardBackend {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(rustcode_platform::os_ux::ArboardClipboardBackend::new()),
            fallback: InMemoryClipboardBackend::new(),
            fallback_on_unavailable: true,
        }
    }

    pub fn with_fallback(fallback_on_unavailable: bool) -> Self {
        Self {
            inner: Arc::new(rustcode_platform::os_ux::ArboardClipboardBackend::new()),
            fallback: InMemoryClipboardBackend::new(),
            fallback_on_unavailable,
        }
    }
}

impl ClipboardBackend for OsClipboardBackend {
    fn read_text(&self) -> Result<String, String> {
        match rustcode_platform::os_ux::ClipboardBackend::read_text(&*self.inner) {
            Ok(text) => {
                let _ = self.fallback.write_text(&text);
                Ok(text)
            }
            Err(err) => {
                if self.fallback_on_unavailable {
                    self.fallback.read_text()
                } else {
                    Err(err)
                }
            }
        }
    }

    fn write_text(&self, text: &str) -> Result<(), String> {
        match rustcode_platform::os_ux::ClipboardBackend::write_text(&*self.inner, text) {
            Ok(()) => {
                let _ = self.fallback.write_text(text);
                Ok(())
            }
            Err(err) => {
                if self.fallback_on_unavailable {
                    self.fallback.write_text(text)
                } else {
                    Err(err)
                }
            }
        }
    }
}

pub trait ExternalUriOpener: Send + Sync {
    fn open_uri(&self, uri: &str) -> Result<bool, String>;
}

#[derive(Debug, Clone, Default)]
pub struct RecordingExternalUriOpener {
    uris: Arc<RwLock<Vec<String>>>,
}

impl RecordingExternalUriOpener {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn opened_uris(&self) -> Vec<String> {
        self.uris.read().clone()
    }

    pub fn clear(&self) {
        self.uris.write().clear();
    }
}

impl ExternalUriOpener for RecordingExternalUriOpener {
    fn open_uri(&self, uri: &str) -> Result<bool, String> {
        self.uris.write().push(uri.to_string());
        Ok(true)
    }
}

#[derive(Debug, Clone)]
pub struct OsExternalUriOpener {
    enabled: bool,
    fallback_on_unavailable: bool,
    fallback_recorder: RecordingExternalUriOpener,
}

impl Default for OsExternalUriOpener {
    fn default() -> Self {
        Self::new(true)
    }
}

impl OsExternalUriOpener {
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled,
            fallback_on_unavailable: true,
            fallback_recorder: RecordingExternalUriOpener::new(),
        }
    }

    pub fn with_fallback(enabled: bool, fallback_on_unavailable: bool) -> Self {
        Self {
            enabled,
            fallback_on_unavailable,
            fallback_recorder: RecordingExternalUriOpener::new(),
        }
    }

    pub fn fallback_recorded_uris(&self) -> Vec<String> {
        self.fallback_recorder.opened_uris()
    }

    #[cfg(windows)]
    fn build_windows_open_command(uri: &str) -> Command {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let mut cmd = Command::new("powershell.exe");
        // Pass URI via environment variable so neither cmd.exe (%VAR%) nor PowerShell
        // (-Command string parsing of &, $, #, etc.) can expand or split the URI.
        cmd.env("RUSTCODE_OPEN_URI", uri)
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-WindowStyle",
                "Hidden",
                "-Command",
                "Start-Process -FilePath $env:RUSTCODE_OPEN_URI",
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        cmd
    }

    fn spawn_os_open(&self, uri: &str) -> Result<(), String> {
        if uri.contains('"') || uri.contains('`') {
            return Err("URI contains unsafe quote or backtick characters".to_string());
        }

        #[cfg(windows)]
        {
            Self::build_windows_open_command(uri)
                .spawn()
                .map(|_| ())
                .map_err(|e| format!("Failed to spawn powershell.exe Start-Process: {}", e))
        }

        #[cfg(target_os = "macos")]
        {
            Command::new("open")
                .arg(uri)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map(|_| ())
                .map_err(|e| format!("Failed to spawn open: {}", e))
        }

        #[cfg(all(not(windows), not(target_os = "macos")))]
        {
            let has_wayland = std::env::var_os("WAYLAND_DISPLAY")
                .is_some_and(|v| !v.is_empty());
            let has_x11 = std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty());
            if !has_wayland && !has_x11 {
                return Err("No display server (WAYLAND_DISPLAY/DISPLAY) available".to_string());
            }
            Command::new("xdg-open")
                .arg(uri)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map(|_| ())
                .map_err(|e| format!("Failed to spawn xdg-open: {}", e))
        }
    }
}

impl ExternalUriOpener for OsExternalUriOpener {
    fn open_uri(&self, uri: &str) -> Result<bool, String> {
        if !self.enabled {
            return self.fallback_recorder.open_uri(uri);
        }
        match self.spawn_os_open(uri) {
            Ok(()) => Ok(true),
            Err(err) => {
                if self.fallback_on_unavailable {
                    self.fallback_recorder.open_uri(uri)
                } else {
                    Err(err)
                }
            }
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ExtEnvironmentInfo {
    pub app_name: String,
    pub app_root: String,
    pub app_host: String,
    pub language: String,
    pub machine_id: String,
    pub session_id: String,
    pub shell: String,
    pub uri_scheme: String,
    pub ui_kind: u8,
    #[serde(default = "default_env_log_level")]
    pub log_level: u8,
    #[serde(default)]
    pub is_new_app_install: bool,
    #[serde(default)]
    pub is_telemetry_enabled: bool,
    #[serde(default)]
    pub global_storage_root: Option<String>,
    #[serde(default)]
    pub workspace_storage_root: Option<String>,
    #[serde(default)]
    pub logs_root: Option<String>,
}

fn default_env_log_level() -> u8 {
    3
}

impl Default for ExtEnvironmentInfo {
    fn default() -> Self {
        let app_root = std::env::current_dir()
            .map(rustcode_platform::strip_windows_verbatim_prefix)
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|_| ".".to_string());

        #[cfg(windows)]
        let shell = std::env::var("COMSPEC")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "cmd.exe".to_string());

        #[cfg(not(windows))]
        let shell = std::env::var("SHELL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| {
                if Path::new("/bin/bash").exists() {
                    "/bin/bash".to_string()
                } else {
                    "/bin/sh".to_string()
                }
            });

        let pid = std::process::id();
        Self {
            app_name: "RustCode".to_string(),
            app_root,
            app_host: "desktop".to_string(),
            language: "en".to_string(),
            machine_id: format!("rustcode-machine-{}", pid),
            session_id: format!("rustcode-session-{}", pid),
            shell,
            uri_scheme: "rustcode".to_string(),
            ui_kind: 1,
            log_level: default_env_log_level(),
            is_new_app_install: false,
            is_telemetry_enabled: false,
            global_storage_root: None,
            workspace_storage_root: None,
            logs_root: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ExtOsInfo {
    pub platform: String,
    pub arch: String,
    pub eol: String,
    pub homedir: String,
    pub tmpdir: String,
    #[serde(rename = "type")]
    pub os_type: String,
    pub release: String,
    pub machine: String,
    pub hostname: String,
    pub endianness: String,
    pub cpus: usize,
    pub username: String,
}

impl ExtOsInfo {
    pub fn detect() -> Self {
        let platform = match std::env::consts::OS {
            "windows" => "win32",
            "macos" => "darwin",
            "linux" => "linux",
            other => other,
        }
        .to_string();

        let arch = match std::env::consts::ARCH {
            "x86_64" => "x64",
            "aarch64" => "arm64",
            "x86" => "ia32",
            other => other,
        }
        .to_string();

        let os_type = match std::env::consts::OS {
            "windows" => "Windows_NT",
            "macos" => "Darwin",
            "linux" => "Linux",
            other => other,
        }
        .to_string();

        let eol = if cfg!(windows) { "\r\n" } else { "\n" }.to_string();
        let endianness = if cfg!(target_endian = "big") {
            "BE"
        } else {
            "LE"
        }
        .to_string();

        let cpus = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
            .max(1);

        Self {
            platform,
            arch,
            eol,
            homedir: detect_homedir(),
            tmpdir: detect_tmpdir(),
            os_type,
            release: detect_os_release(),
            machine: std::env::consts::ARCH.to_string(),
            hostname: detect_hostname(),
            endianness,
            cpus,
            username: detect_username(),
        }
    }
}

impl Default for ExtOsInfo {
    fn default() -> Self {
        Self::detect()
    }
}

fn detect_homedir() -> String {
    #[cfg(windows)]
    {
        if let Some(up) = std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()) {
            let cleaned =
                rustcode_platform::strip_windows_verbatim_prefix(std::path::PathBuf::from(up));
            let s = cleaned.to_string_lossy().into_owned();
            if !s.trim().is_empty() {
                return s;
            }
        }
        if let (Some(hd), Some(hp)) = (
            std::env::var_os("HOMEDRIVE").filter(|v| !v.is_empty()),
            std::env::var_os("HOMEPATH").filter(|v| !v.is_empty()),
        ) {
            let mut combined = hd.to_string_lossy().into_owned();
            combined.push_str(&hp.to_string_lossy());
            if !combined.trim().is_empty() {
                return combined;
            }
        }
        if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
            let s = home.to_string_lossy().into_owned();
            if !s.trim().is_empty() {
                return s;
            }
        }
        "C:\\Users\\user".to_string()
    }
    #[cfg(not(windows))]
    {
        std::env::var("HOME")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "/home/user".to_string())
    }
}

fn detect_tmpdir() -> String {
    let tmp = rustcode_platform::strip_windows_verbatim_prefix(std::env::temp_dir());
    let s = tmp.to_string_lossy().into_owned();
    if !s.trim().is_empty() {
        s
    } else if cfg!(windows) {
        "C:\\Windows\\Temp".to_string()
    } else {
        "/tmp".to_string()
    }
}

fn detect_os_release() -> String {
    #[cfg(target_os = "linux")]
    {
        if let Ok(content) = std::fs::read_to_string("/proc/sys/kernel/osrelease") {
            let trimmed = content.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }
    if cfg!(windows) {
        "10.0.0".to_string()
    } else {
        "0.0.0".to_string()
    }
}

fn detect_hostname() -> String {
    for key in ["COMPUTERNAME", "HOSTNAME"] {
        if let Ok(val) = std::env::var(key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }
    #[cfg(unix)]
    if let Ok(content) = std::fs::read_to_string("/etc/hostname") {
        let trimmed = content.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    "localhost".to_string()
}

fn detect_username() -> String {
    for key in ["USERNAME", "USER", "LOGNAME"] {
        if let Ok(val) = std::env::var(key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }
    "user".to_string()
}

#[derive(Clone)]
pub struct ExtHostEnvManager {
    clipboard_backend: Arc<RwLock<Arc<dyn ClipboardBackend>>>,
    external_uri_opener: Arc<RwLock<Arc<dyn ExternalUriOpener>>>,
    external_uri_mapper: Arc<RwLock<Option<ExternalUriMapper>>>,
    opened_external_uris: Arc<RwLock<Vec<String>>>,
    extensions: Arc<RwLock<Vec<ExtensionSnapshot>>>,
    extension_loader: Arc<RwLock<Option<Arc<RwLock<ExtensionLoader>>>>>,
    environment: Arc<RwLock<ExtEnvironmentInfo>>,
    env_var_manager: ExtHostEnvVarManager,
    pending_events: Arc<RwLock<Vec<ExtEnvEvent>>>,
    listeners: Arc<RwLock<Vec<EnvEventListener>>>,
    workspace_trusted: Arc<std::sync::atomic::AtomicBool>,
    revision: Arc<AtomicU64>,
}

impl Default for ExtHostEnvManager {
    fn default() -> Self {
        Self::new()
    }
}

impl ExtHostEnvManager {
    pub fn new() -> Self {
        Self {
            clipboard_backend: Arc::new(RwLock::new(Arc::new(InMemoryClipboardBackend::new()))),
            external_uri_opener: Arc::new(RwLock::new(Arc::new(
                RecordingExternalUriOpener::new(),
            ))),
            external_uri_mapper: Arc::new(RwLock::new(None)),
            opened_external_uris: Arc::new(RwLock::new(Vec::new())),
            extensions: Arc::new(RwLock::new(Vec::new())),
            extension_loader: Arc::new(RwLock::new(None)),
            environment: Arc::new(RwLock::new(ExtEnvironmentInfo::default())),
            env_var_manager: ExtHostEnvVarManager::new(),
            pending_events: Arc::new(RwLock::new(Vec::new())),
            listeners: Arc::new(RwLock::new(Vec::new())),
            workspace_trusted: Arc::new(std::sync::atomic::AtomicBool::new(true)),
            revision: Arc::new(AtomicU64::new(0)),
        }
    }

    pub fn env_var_manager(&self) -> &ExtHostEnvVarManager {
        &self.env_var_manager
    }

    pub fn set_external_uri_mapper(&self, mapper: Option<ExternalUriMapper>) {
        *self.external_uri_mapper.write() = mapper;
    }

    pub fn set_log_level(&self, log_level: u8) {
        self.environment.write().log_level = log_level;
        self.emit(ExtEnvEvent::LogLevelChanged { log_level });
    }

    pub fn set_shell(&self, shell: impl Into<String>) {
        let s = shell.into();
        self.environment.write().shell = s.clone();
        self.emit(ExtEnvEvent::ShellChanged { shell: s });
    }

    pub fn set_storage_roots(&self, roots: &crate::storage::ExtStorageRoots) {
        let mut env = self.environment.write();
        env.global_storage_root = roots
            .global_storage_root
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned());
        env.workspace_storage_root = roots
            .workspace_storage_root
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned());
        env.logs_root = roots
            .logs_root
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned());
    }

    pub fn as_external_uri(&self, raw_uri: &str) -> Result<String, String> {
        let trimmed = raw_uri.trim();
        if trimmed.is_empty() {
            return Err("INVALID_PARAMS: uri cannot be empty".to_string());
        }
        if let Some(mapper) = self.external_uri_mapper.read().clone() {
            return mapper(trimmed);
        }
        Ok(trimmed.to_string())
    }

    pub fn with_os_backends() -> Self {
        Self::new()
            .with_clipboard_backend(Arc::new(OsClipboardBackend::new()))
            .with_external_uri_opener(Arc::new(OsExternalUriOpener::new(true)))
    }

    pub fn with_clipboard_backend(self, backend: Arc<dyn ClipboardBackend>) -> Self {
        *self.clipboard_backend.write() = backend;
        self
    }

    pub fn set_clipboard_backend(&self, backend: Arc<dyn ClipboardBackend>) {
        *self.clipboard_backend.write() = backend;
    }

    pub fn with_platform_clipboard(
        self,
        backend: Arc<dyn rustcode_platform::os_ux::ClipboardBackend>,
    ) -> Self {
        self.set_platform_clipboard(backend);
        self
    }

    pub fn set_platform_clipboard(
        &self,
        backend: Arc<dyn rustcode_platform::os_ux::ClipboardBackend>,
    ) {
        self.set_clipboard_backend(Arc::new(PlatformClipboardAdapter::new(backend)));
    }

    pub fn with_external_uri_opener(self, opener: Arc<dyn ExternalUriOpener>) -> Self {
        *self.external_uri_opener.write() = opener;
        self
    }

    pub fn set_external_uri_opener(&self, opener: Arc<dyn ExternalUriOpener>) {
        *self.external_uri_opener.write() = opener;
    }

    pub fn with_environment(self, env: ExtEnvironmentInfo) -> Self {
        *self.environment.write() = env;
        self
    }

    pub fn set_environment(&self, env: ExtEnvironmentInfo) {
        *self.environment.write() = env;
    }

    pub fn environment(&self) -> ExtEnvironmentInfo {
        self.environment.read().clone()
    }

    pub fn os_info(&self) -> ExtOsInfo {
        ExtOsInfo::detect()
    }

    pub fn with_app_root(self, root: impl AsRef<Path>) -> Self {
        self.set_app_root(root);
        self
    }

    pub fn set_app_root(&self, root: impl AsRef<Path>) {
        let cleaned = rustcode_platform::strip_windows_verbatim_prefix(root.as_ref().to_path_buf());
        self.environment.write().app_root = cleaned.to_string_lossy().into_owned();
    }

    pub fn with_shared_extension_loader(self, loader: Arc<RwLock<ExtensionLoader>>) -> Self {
        self.set_extension_loader(loader);
        self
    }

    pub fn set_extension_loader(&self, loader: Arc<RwLock<ExtensionLoader>>) {
        let snaps = loader.read().snapshots();
        *self.extension_loader.write() = Some(loader);
        self.set_extensions(snaps);
    }

    pub fn revision(&self) -> u64 {
        self.revision.load(Ordering::SeqCst)
    }

    pub fn set_workspace_trusted(&self, trusted: bool) {
        self.workspace_trusted.store(trusted, Ordering::SeqCst);
    }

    pub fn is_workspace_trusted(&self) -> bool {
        self.workspace_trusted.load(Ordering::SeqCst)
    }

    pub fn is_extension_supported_in_current_workspace(&self, id: &str) -> bool {
        if self.is_workspace_trusted() {
            return true;
        }
        if let Some(loader) = self.extension_loader.read().as_ref() {
            if let Some(ext) = loader.read().loaded_extension(id) {
                return ext.is_supported_in_untrusted_workspace();
            }
        }
        let guard = self.extensions.read();
        let Some(snap) = find_snapshot_by_id(&guard, id) else {
            return true;
        };
        let cap = snap
            .package_json
            .get("capabilities")
            .and_then(|c| c.get("untrustedWorkspaces"))
            .and_then(|u| u.get("supported"));
        match cap {
            Some(Value::Bool(true)) => true,
            Some(Value::Bool(false)) => false,
            Some(Value::String(s)) if s.eq_ignore_ascii_case("limited") => true,
            Some(Value::String(s)) if s.eq_ignore_ascii_case("true") => true,
            Some(Value::String(s)) if s.eq_ignore_ascii_case("false") => false,
            _ => snap
                .package_json
                .get("main")
                .and_then(|m| m.as_str())
                .is_none_or(|s| s.trim().is_empty()),
        }
    }

    pub fn take_pending_events(&self) -> Vec<ExtEnvEvent> {
        std::mem::take(&mut *self.pending_events.write())
    }

    pub fn on_env_event<F>(&self, listener: F)
    where
        F: Fn(&ExtEnvEvent) + Send + Sync + 'static,
    {
        self.listeners.write().push(Arc::new(listener));
    }

    fn emit(&self, event: ExtEnvEvent) {
        self.revision.fetch_add(1, Ordering::SeqCst);
        self.pending_events.write().push(event.clone());
        let listeners = self.listeners.read().clone();
        for listener in listeners {
            listener(&event);
        }
    }

    pub fn try_clipboard_read(&self) -> Result<String, String> {
        let backend = self.clipboard_backend.read().clone();
        backend.read_text()
    }

    pub fn clipboard_read(&self) -> String {
        self.try_clipboard_read().unwrap_or_default()
    }

    pub fn try_clipboard_write(&self, value: impl Into<String>) -> Result<(), String> {
        let text = value.into();
        let backend = self.clipboard_backend.read().clone();
        backend.write_text(&text)?;
        self.emit(ExtEnvEvent::ClipboardWritten { text });
        Ok(())
    }

    pub fn clipboard_write(&self, value: impl Into<String>) {
        let _ = self.try_clipboard_write(value);
    }

    /// Validate and open an external URI via the configured `ExternalUriOpener`.
    pub fn open_external(&self, raw_uri: &str) -> bool {
        if raw_uri.is_empty()
            || raw_uri
                .chars()
                .any(|c| c.is_ascii_control() || c.is_whitespace())
            || raw_uri.contains('"')
            || raw_uri.contains('`')
        {
            return false;
        }
        if !is_valid_external_uri(raw_uri) {
            return false;
        }
        let opener = self.external_uri_opener.read().clone();
        match opener.open_uri(raw_uri) {
            Ok(true) => {
                let normalized = raw_uri.to_string();
                self.opened_external_uris.write().push(normalized.clone());
                self.emit(ExtEnvEvent::ExternalUriOpened { uri: normalized });
                true
            }
            _ => false,
        }
    }

    pub fn opened_external_uris(&self) -> Vec<String> {
        self.opened_external_uris.read().clone()
    }

    pub fn clear_opened_external_uris(&self) {
        self.opened_external_uris.write().clear();
    }

    pub fn set_extensions(&self, snapshots: Vec<ExtensionSnapshot>) {
        let count = snapshots.len();
        *self.extensions.write() = snapshots;
        self.emit(ExtEnvEvent::ExtensionsUpdated { count });
    }

    pub fn hydrate_from_loader(&self, loader: &ExtensionLoader) {
        self.set_extensions(loader.snapshots());
    }

    pub fn list_extensions(&self) -> Vec<ExtensionSnapshot> {
        if let Some(loader) = self.extension_loader.read().as_ref() {
            let snaps = loader.read().snapshots();
            *self.extensions.write() = snaps.clone();
            return snaps;
        }
        self.extensions.read().clone()
    }

    pub fn get_extension(&self, id: &str) -> Option<ExtensionSnapshot> {
        let target = id.trim();
        if target.is_empty() {
            return None;
        }
        if let Some(loader) = self.extension_loader.read().as_ref() {
            return loader.read().snapshot_for(target);
        }
        let guard = self.extensions.read();
        find_snapshot_by_id(&guard, target).cloned()
    }

    pub fn activate_extension(&self, id: &str) -> Option<ExtensionSnapshot> {
        let target = id.trim();
        if target.is_empty() {
            return None;
        }
        if let Some(loader_arc) = self.extension_loader.read().clone() {
            let (was_active, snap, snaps) = {
                let mut loader = loader_arc.write();
                let before = loader.snapshot_for(target).map(|s| s.is_active);
                if !loader.activate(target) {
                    return None;
                }
                let snap = loader.snapshot_for(target)?;
                let snaps = loader.snapshots();
                (before.unwrap_or(false), snap, snaps)
            };
            let count = snaps.len();
            *self.extensions.write() = snaps;
            if !was_active {
                self.emit(ExtEnvEvent::ExtensionsUpdated { count });
            }
            return Some(snap);
        }

        let (result, count, transitioned) = {
            let mut guard = self.extensions.write();
            let count = guard.len();
            let snap = find_snapshot_by_id_mut(&mut guard, target)?;
            let transitioned = !snap.is_active;
            snap.is_active = true;
            (snap.clone(), count, transitioned)
        };
        if transitioned {
            self.emit(ExtEnvEvent::ExtensionsUpdated { count });
        }
        Some(result)
    }

    pub fn deactivate_extension(&self, id: &str) -> Option<ExtensionSnapshot> {
        let target = id.trim();
        if target.is_empty() {
            return None;
        }
        if let Some(loader_arc) = self.extension_loader.read().clone() {
            let (was_active, snap, snaps) = {
                let mut loader = loader_arc.write();
                let before = loader.snapshot_for(target).map(|s| s.is_active);
                if !loader.deactivate(target) {
                    return None;
                }
                let snap = loader.snapshot_for(target)?;
                let snaps = loader.snapshots();
                (before.unwrap_or(false), snap, snaps)
            };
            let count = snaps.len();
            *self.extensions.write() = snaps;
            if was_active {
                self.emit(ExtEnvEvent::ExtensionsUpdated { count });
            }
            return Some(snap);
        }

        let (result, count, transitioned) = {
            let mut guard = self.extensions.write();
            let count = guard.len();
            let snap = find_snapshot_by_id_mut(&mut guard, target)?;
            let transitioned = snap.is_active;
            snap.is_active = false;
            (snap.clone(), count, transitioned)
        };
        if transitioned {
            self.emit(ExtEnvEvent::ExtensionsUpdated { count });
        }
        Some(result)
    }

    pub fn handle_rpc_call(&self, method: &str, params: &Value) -> Result<Value, String> {
        match method {
            "env.getEnvironment" => Ok(serde_json::to_value(self.environment()).unwrap_or_else(|_| json!({}))),
            "env.getOsInfo" => Ok(serde_json::to_value(self.os_info()).unwrap_or_else(|_| json!({}))),
            "env.clipboardRead" => self
                .try_clipboard_read()
                .map(|v| json!(v))
                .map_err(|e| format!("CLIPBOARD_ERROR: {}", e)),
            "env.clipboardWrite" => {
                let value = params
                    .get("value")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "Missing string 'value' parameter".to_string())?;
                self.try_clipboard_write(value)
                    .map_err(|e| format!("CLIPBOARD_ERROR: {}", e))?;
                Ok(json!({ "written": true }))
            }
            "env.openExternal" => {
                let uri = params
                    .get("uri")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "Missing string 'uri' parameter".to_string())?;
                let ok = self.open_external(uri);
                Ok(json!(ok))
            }
            "env.asExternalUri" => {
                let uri = params
                    .get("uri")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "Missing string 'uri' parameter".to_string())?;
                let mapped = self.as_external_uri(uri)?;
                Ok(json!({ "uri": mapped }))
            }
            "env.updateEnvironmentVariables" => {
                let res = self.env_var_manager.handle_rpc_call(method, params)?;
                let ext_id = params
                    .get("extensionId")
                    .or_else(|| params.get("id"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let scope = params
                    .get("scope")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                self.emit(ExtEnvEvent::EnvironmentVariablesUpdated {
                    extension_id: ext_id,
                    scope,
                });
                Ok(res)
            }
            "extensions.getAll" => {
                Ok(serde_json::to_value(self.list_extensions()).unwrap_or_else(|_| json!([])))
            }
            "extensions.getExtension" => {
                let id = params
                    .get("id")
                    .or_else(|| params.get("extensionId"))
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "Missing string 'id' parameter".to_string())?;
                Ok(self
                    .get_extension(id)
                    .and_then(|snap| serde_json::to_value(snap).ok())
                    .unwrap_or(Value::Null))
            }
            "extensions.activate" => {
                let id = params
                    .get("id")
                    .or_else(|| params.get("extensionId"))
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "Missing string 'id' parameter".to_string())?;
                if !self.is_extension_supported_in_current_workspace(id) {
                    return Err(format!(
                        "WORKSPACE_UNTRUSTED: Extension '{}' cannot be activated in an untrusted workspace",
                        id
                    ));
                }
                let snap = self.activate_extension(id);
                let activated = snap.is_some();
                let resolved_id = snap
                    .as_ref()
                    .map(|s| s.id.clone())
                    .unwrap_or_else(|| id.to_string());
                Ok(json!({
                    "activated": activated,
                    "id": resolved_id,
                    "extension": snap,
                }))
            }
            _ => Err(format!("Unsupported env/extensions RPC method: {}", method)),
        }
    }
}

fn snapshot_matches_short_name(snap: &ExtensionSnapshot, target: &str) -> bool {
    snap.package_json
        .get("name")
        .and_then(|v| v.as_str())
        .is_some_and(|n| n.eq_ignore_ascii_case(target))
}

fn find_snapshot_by_id<'a>(
    snapshots: &'a [ExtensionSnapshot],
    target: &str,
) -> Option<&'a ExtensionSnapshot> {
    snapshots
        .iter()
        .find(|snap| snap.id.eq_ignore_ascii_case(target))
        .or_else(|| {
            snapshots
                .iter()
                .find(|snap| snapshot_matches_short_name(snap, target))
        })
}

fn find_snapshot_by_id_mut<'a>(
    snapshots: &'a mut [ExtensionSnapshot],
    target: &str,
) -> Option<&'a mut ExtensionSnapshot> {
    if let Some(idx) = snapshots
        .iter()
        .position(|snap| snap.id.eq_ignore_ascii_case(target))
    {
        return snapshots.get_mut(idx);
    }
    if let Some(idx) = snapshots
        .iter()
        .position(|snap| snapshot_matches_short_name(snap, target))
    {
        return snapshots.get_mut(idx);
    }
    None
}

pub fn is_valid_external_uri(uri: &str) -> bool {
    if uri.is_empty() {
        return false;
    }
    if uri.chars().any(|c| c.is_ascii_control() || c.is_whitespace()) {
        return false;
    }
    let Some(colon_idx) = uri.find(':') else {
        return false;
    };
    let scheme = &uri[..colon_idx];
    if scheme.is_empty()
        || !scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    {
        return false;
    }
    let scheme_lower = scheme.to_ascii_lowercase();
    let rest = &uri[colon_idx + 1..];
    match scheme_lower.as_str() {
        "http" | "https" => {
            let Some(after_slashes) = rest.strip_prefix("//") else {
                return false;
            };
            let host = after_slashes
                .split(['/', '?', '#'])
                .next()
                .unwrap_or("");
            !host.is_empty()
        }
        "file" | "vscode" | "rustcode" => {
            let Some(after_slashes) = rest.strip_prefix("//") else {
                return false;
            };
            !after_slashes.is_empty()
        }
        "mailto" => !rest.is_empty() && rest.contains('@') && !rest.starts_with('@') && !rest.ends_with('@'),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_env_clipboard_and_open_external_validation() {
        let mgr = ExtHostEnvManager::new();
        assert_eq!(
            mgr.handle_rpc_call("env.clipboardRead", &json!({})).unwrap(),
            json!("")
        );

        assert!(mgr
            .handle_rpc_call("env.clipboardWrite", &json!({}))
            .is_err());

        let wr = mgr
            .handle_rpc_call("env.clipboardWrite", &json!({ "value": "rustcode-clip" }))
            .unwrap();
        assert_eq!(wr, json!({ "written": true }));
        assert_eq!(
            mgr.handle_rpc_call("env.clipboardRead", &json!({})).unwrap(),
            json!("rustcode-clip")
        );

        // Allowlisted schemes succeed offline without spawning any process
        for valid in [
            "https://example.com/docs?q=1",
            "http://localhost:8080/health",
            "mailto:dev@rustcode.dev",
            "file:///workspace/README.md",
            "vscode://settings/editor.fontSize",
            "rustcode://extension/demo",
        ] {
            assert_eq!(
                mgr.handle_rpc_call("env.openExternal", &json!({ "uri": valid }))
                    .unwrap(),
                json!(true),
                "expected valid URI: {}",
                valid
            );
        }

        // Unsafe / malformed URIs return false and are NOT recorded
        for invalid in [
            "",
            "   ",
            "javascript:alert(1)",
            "data:text/html,<script>1</script>",
            "vbscript:msgbox",
            "not-a-uri",
            "https://example.com/has space",
            "https://example.com/\nnewline",
            "https://example.com\r\n",
            "https://example.com\n",
            "\thttps://example.com",
            "\u{000b}https://example.com",
            " https://example.com ",
            "https://",
            "mailto:invalid-email",
        ] {
            assert_eq!(
                mgr.handle_rpc_call("env.openExternal", &json!({ "uri": invalid }))
                    .unwrap(),
                json!(false),
                "expected invalid URI to be rejected: {:?}",
                invalid
            );
        }

        assert_eq!(mgr.opened_external_uris().len(), 6);
    }

    #[test]
    fn test_env_extensions_get_all_and_get_extension() {
        let mgr = ExtHostEnvManager::new();
        mgr.set_extensions(vec![ExtensionSnapshot {
            id: "RustCode.sample-ext".to_string(),
            extension_path: "/ext/sample".to_string(),
            is_active: false,
            package_json: json!({ "name": "sample-ext", "publisher": "RustCode" }),
            extension_kind: 1,
        }]);

        let all = mgr
            .handle_rpc_call("extensions.getAll", &json!({}))
            .unwrap();
        assert_eq!(all.as_array().unwrap().len(), 1);
        assert_eq!(all[0]["id"], "RustCode.sample-ext");

        // Case-insensitive lookup
        let found = mgr
            .handle_rpc_call(
                "extensions.getExtension",
                &json!({ "id": "rustcode.sample-ext" }),
            )
            .unwrap();
        assert_eq!(found["id"], "RustCode.sample-ext");
        assert_eq!(found["isActive"], false);

        // Activate extension
        let act = mgr
            .handle_rpc_call(
                "extensions.activate",
                &json!({ "extensionId": "rustcode.sample-ext" }),
            )
            .unwrap();
        assert_eq!(act["activated"], true);
        assert!(mgr.get_extension("RustCode.sample-ext").unwrap().is_active);

        // Missing extension returns Null
        let missing = mgr
            .handle_rpc_call("extensions.getExtension", &json!({ "id": "no.such.ext" }))
            .unwrap();
        assert_eq!(missing, Value::Null);

        // Missing param returns Err
        assert!(mgr
            .handle_rpc_call("extensions.getExtension", &json!({}))
            .is_err());
    }

    struct FailingClipboardBackend;
    impl ClipboardBackend for FailingClipboardBackend {
        fn read_text(&self) -> Result<String, String> {
            Err("clipboard unavailable".to_string())
        }
        fn write_text(&self, _text: &str) -> Result<(), String> {
            Err("clipboard read-only".to_string())
        }
    }

    #[test]
    fn test_env_pluggable_backends_environment_and_shared_loader() {
        let recorder = Arc::new(RecordingExternalUriOpener::new());
        let mgr = ExtHostEnvManager::new()
            .with_external_uri_opener(recorder.clone())
            .with_app_root("/opt/rustcode-app");

        let env_val = mgr
            .handle_rpc_call("env.getEnvironment", &json!({}))
            .unwrap();
        assert_eq!(env_val["appName"], "RustCode");
        assert_eq!(env_val["appRoot"], "/opt/rustcode-app");
        assert_eq!(env_val["uriScheme"], "rustcode");
        assert_eq!(env_val["appHost"], "desktop");
        assert_eq!(env_val["uiKind"], 1);
        assert_eq!(env_val["language"], "en");
        assert!(!env_val["shell"].as_str().unwrap().is_empty());
        assert!(!env_val["machineId"].as_str().unwrap().is_empty());
        assert!(!env_val["sessionId"].as_str().unwrap().is_empty());

        // Quotes and backticks rejected even with valid scheme
        assert!(!mgr.open_external("https://example.com/\"quote\""));
        assert!(!mgr.open_external("https://example.com/`cmd`"));
        assert!(mgr.open_external("https://rustcode.dev/docs"));
        assert_eq!(
            recorder.opened_uris(),
            vec!["https://rustcode.dev/docs".to_string()]
        );

        // OsExternalUriOpener disabled mode falls back to recording safely
        let os_opener_disabled = OsExternalUriOpener::new(false);
        assert!(os_opener_disabled
            .open_uri("https://rustcode.dev/offline")
            .unwrap());
        assert_eq!(
            os_opener_disabled.fallback_recorded_uris(),
            vec!["https://rustcode.dev/offline".to_string()]
        );

        // Strict failing clipboard backend propagates CLIPBOARD_ERROR
        let strict_mgr = ExtHostEnvManager::new()
            .with_clipboard_backend(Arc::new(FailingClipboardBackend));
        assert!(strict_mgr
            .handle_rpc_call("env.clipboardRead", &json!({}))
            .unwrap_err()
            .starts_with("CLIPBOARD_ERROR:"));
        assert!(strict_mgr
            .handle_rpc_call("env.clipboardWrite", &json!({ "value": "x" }))
            .unwrap_err()
            .starts_with("CLIPBOARD_ERROR:"));

        // Shared ExtensionLoader synchronization + short-name lookup + ExtensionsUpdated event
        let dir = std::env::temp_dir().join(format!(
            "rustcode_env_shared_loader_{}",
            std::process::id()
        ));
        let ext_dir = dir.join("my-ext");
        std::fs::create_dir_all(&ext_dir).unwrap();
        std::fs::write(
            ext_dir.join("package.json"),
            r#"{"name": "my-ext", "publisher": "RustCode", "version": "1.0.0"}"#,
        )
        .unwrap();

        let mut loader = ExtensionLoader::new();
        loader.load_from_dir(&ext_dir).unwrap();
        let shared = Arc::new(RwLock::new(loader));
        let loader_mgr = ExtHostEnvManager::new().with_shared_extension_loader(shared.clone());
        let _ = loader_mgr.take_pending_events();

        // Lookup & activate via short manifest name case-insensitively
        assert!(loader_mgr.get_extension("MY-EXT").is_some());
        let act = loader_mgr
            .handle_rpc_call("extensions.activate", &json!({ "id": "MY-EXT" }))
            .unwrap();
        assert_eq!(act["activated"], true);
        assert_eq!(act["id"], "RustCode.my-ext");
        assert!(shared.read().is_activated("rustcode.my-ext"));
        assert!(loader_mgr
            .take_pending_events()
            .iter()
            .any(|e| matches!(e, ExtEnvEvent::ExtensionsUpdated { count: 1 })));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn test_windows_os_open_command_preserves_env_vars_and_special_chars() {
        let uri = "https://example.com/%TEMP%/foo?q=1&b=2#top%20bar";
        let cmd = OsExternalUriOpener::build_windows_open_command(uri);
        assert_eq!(cmd.get_program(), "powershell.exe");
        let args: Vec<_> = cmd.get_args().collect();
        assert!(args.iter().any(|a| *a == "-NoProfile"));
        assert!(args.iter().any(|a| *a == "-NonInteractive"));
        assert!(args
            .iter()
            .any(|a| *a == "Start-Process -FilePath $env:RUSTCODE_OPEN_URI"));
        let envs: Vec<_> = cmd.get_envs().collect();
        assert!(envs.iter().any(|(k, v)| {
            *k == "RUSTCODE_OPEN_URI" && v.as_deref() == Some(std::ffi::OsStr::new(uri))
        }));
    }

    #[test]
    fn test_env_get_os_info_returns_valid_host_metadata() {
        let mgr = ExtHostEnvManager::new();
        let info = mgr.handle_rpc_call("env.getOsInfo", &json!({})).unwrap();

        let expected_platform = if cfg!(windows) {
            "win32"
        } else if cfg!(target_os = "macos") {
            "darwin"
        } else {
            "linux"
        };
        assert_eq!(info["platform"], json!(expected_platform));
        assert!(info["arch"].as_str().is_some_and(|s| !s.is_empty()));
        assert_eq!(
            info["eol"],
            json!(if cfg!(windows) { "\r\n" } else { "\n" })
        );
        assert!(info["homedir"].as_str().is_some_and(|s| !s.is_empty()));
        let tmpdir = info["tmpdir"].as_str().expect("tmpdir string");
        assert!(!tmpdir.is_empty());
        assert!(
            !tmpdir.starts_with(r"\\?\"),
            "tmpdir must strip Windows verbatim prefix: {}",
            tmpdir
        );
        assert!(info["type"].as_str().is_some_and(|s| !s.is_empty()));
        assert!(info["release"].as_str().is_some_and(|s| !s.is_empty()));
        assert!(info["hostname"].as_str().is_some_and(|s| !s.is_empty()));
        assert!(matches!(info["endianness"].as_str(), Some("LE" | "BE")));
        assert!(info["cpus"].as_u64().is_some_and(|n| n >= 1));
        assert!(info["username"].as_str().is_some_and(|s| !s.is_empty()));
    }

    #[test]
    fn test_platform_clipboard_adapter_bridges_shared_backend() {
        let shared: Arc<dyn rustcode_platform::os_ux::ClipboardBackend> =
            Arc::new(rustcode_platform::os_ux::InMemoryClipboardBackend::new());
        let mgr = ExtHostEnvManager::new().with_platform_clipboard(Arc::clone(&shared));

        mgr.handle_rpc_call("env.clipboardWrite", &json!({ "value": "shared-clip-123" }))
            .unwrap();
        assert_eq!(shared.read_text().unwrap(), "shared-clip-123");

        shared.write_text("from-editor-456").unwrap();
        assert_eq!(
            mgr.handle_rpc_call("env.clipboardRead", &json!({})).unwrap(),
            json!("from-editor-456")
        );

        let os_fallback = OsClipboardBackend::new();
        os_fallback.write_text("fallback-safe").unwrap();
        assert!(!os_fallback.read_text().unwrap().is_empty());
    }
}
