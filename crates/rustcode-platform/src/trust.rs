//! Workspace Trust & Restricted Mode management (VS Code parity).
//!
//! Tracks trusted local folders and `vscode-remote://` authority+path URIs,
//! persists trusted-folder grants to `trusted-folders.json` under [`AppPaths`],
//! performs parent-folder inheritance without requiring paths to exist on disk,
//! and emits trust state change events via [`Emitter`].

use crate::configuration::ConfigurationService;
use crate::fs::{file_uri_to_path, is_file_uri, path_starts_with, paths_equivalent, strip_windows_verbatim_prefix};
use crate::os_ux::AppPaths;
use parking_lot::RwLock;
use rustcode_base::event::Emitter;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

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
    pub untrusted_files: UntrustedFilesMode,
    pub empty_window: bool,
}

impl Default for TrustSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            startup_prompt: StartupPromptMode::Once,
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
    let canonical_uri = format!("vscode-remote://{}{}", authority, path_str);
    Some((authority, segments, canonical_uri))
}

fn normalize_target(raw: &str) -> Result<NormalizedTarget, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err("Trust target cannot be empty or contain NUL bytes".to_string());
    }
    if is_vscode_remote_uri(trimmed) {
        let (authority, segments, canonical_uri) = normalize_remote_uri(trimmed)
            .ok_or_else(|| format!("Invalid vscode-remote URI '{}'", trimmed))?;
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
    let stripped = strip_windows_verbatim_prefix(raw_path);
    let abs = if stripped.is_absolute() {
        stripped
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(&stripped))
            .unwrap_or(stripped)
    };
    Ok(NormalizedTarget::Local(lexical_normalize_path(&abs)))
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

/// Normalizes a local folder path or `vscode-remote://` URI for trust comparisons without
/// requiring the target to exist on disk.
pub fn normalize_trust_folder_identifier(raw: &str) -> Result<String, String> {
    match normalize_target(raw)? {
        NormalizedTarget::Local(p) => Ok(p.to_string_lossy().into_owned()),
        NormalizedTarget::Remote { canonical_uri, .. } => Ok(canonical_uri),
    }
}

/// Manages Workspace Trust state, trusted folders persistence (`trusted-folders.json`),
/// parent-folder inheritance, `vscode-remote://` trust, and trust change events.
#[derive(Clone)]
pub struct WorkspaceTrustService {
    store_file: Option<PathBuf>,
    trusted_folders: Arc<RwLock<Vec<TrustedFolderEntry>>>,
    prompted_workspaces: Arc<RwLock<HashSet<String>>>,
    active_folders: Arc<RwLock<Vec<String>>>,
    settings: Arc<RwLock<TrustSettings>>,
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
            current_trusted: Arc::new(AtomicBool::new(empty_trusted)),
            assume_trusted: false,
            on_did_change_trust: Emitter::new(),
        }
    }

    /// A service for another window: the same trusted folders, its own open workspace.
    pub fn for_new_window(&self) -> Self {
        let settings = self.settings();
        let empty_trusted = !settings.enabled || settings.empty_window;
        Self {
            store_file: self.store_file.clone(),
            trusted_folders: Arc::clone(&self.trusted_folders),
            prompted_workspaces: Arc::clone(&self.prompted_workspaces),
            active_folders: Arc::new(RwLock::new(Vec::new())),
            settings: Arc::new(RwLock::new(settings)),
            current_trusted: Arc::new(AtomicBool::new(empty_trusted || self.assume_trusted)),
            assume_trusted: self.assume_trusted,
            on_did_change_trust: Emitter::new(),
        }
    }

    /// A non-enforcing service: every workspace is trusted. This is the default for windows
    /// built directly (headless tools, embedders, tests); the desktop app installs an enforcing
    /// service from [`WorkspaceTrustService::from_app_paths`] at startup.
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

    /// Synchronize `security.workspace.trust.*` settings from [`ConfigurationService`] and
    /// re-evaluate current workspace trust.
    pub fn sync_from_config(&self, config: &ConfigurationService) -> bool {
        let next_settings = TrustSettings::from_config(config);
        *self.settings.write() = next_settings;
        self.recompute_and_emit(false)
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
    /// respecting `security.workspace.trust.enabled`, parent-folder inheritance,
    /// Windows case-insensitivity, and per-authority+path remote matching.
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

    /// Check whether a given URI (such as an individual document `file://` or `vscode-remote://`)
    /// is trusted either via the active workspace or trusted folders.
    pub fn is_resource_trusted(&self, resource: &str) -> bool {
        if !self.settings.read().enabled {
            return true;
        }
        self.is_folder_trusted(resource)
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

    /// Trust a local folder path or `vscode-remote://` URI, persist to disk, and emit change
    /// notification. Returns `Ok(true)` if newly added, `Ok(false)` if already explicitly trusted.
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

    /// Remove a specific trusted folder entry from the list (returns `true` if removed).
    pub fn remove_trusted_folder(&self, folder_or_uri: &str) -> Result<bool, String> {
        let target = normalize_target(folder_or_uri)?;
        let removed = {
            let mut list = self.trusted_folders.write();
            let before = list.len();
            list.retain(|entry| {
                normalize_target(&entry.uri)
                    .map(|existing| !targets_equal(&existing, &target))
                    .unwrap_or(true)
            });
            list.len() != before
        };
        if removed {
            self.persist()?;
            self.recompute_and_emit(true);
        }
        Ok(removed)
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

    /// Revoke trust for the currently active workspace by removing any trusted entries
    /// covering its folders (including parent entries covering them).
    pub fn revoke_active_workspace_trust(&self) -> Result<bool, String> {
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
                !active_targets
                    .iter()
                    .any(|cand| target_covers(&trusted, cand) || target_covers(cand, &trusted))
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
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let payload = PersistedTrustStore {
            version: 1,
            folders: self.trusted_folders.read().clone(),
            prompted_workspaces: self.prompted_workspaces.read().iter().cloned().collect(),
        };
        let json = serde_json::to_string_pretty(&payload).map_err(|e| e.to_string())?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, json).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, path).map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            e.to_string()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn test_trust_parent_inheritance_nonexistent_paths_and_persistence() {
        let dir = std::env::temp_dir().join(format!(
            "rustcode_trust_test_{}",
            uuid::Uuid::new_v4()
        ));
        let paths = AppPaths::for_user_data_dir(&dir);
        let svc = WorkspaceTrustService::from_app_paths(&paths);

        // Empty window trusted by default
        assert!(svc.is_workspace_trusted());

        // Non-existent nested folder inherits trust from nonexistent parent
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

        // Reload from persisted trusted-folders.json under AppPaths
        let reloaded = WorkspaceTrustService::from_app_paths(&paths);
        assert!(reloaded.is_folder_trusted(child));
        assert!(!reloaded.is_folder_trusted(sibling));

        // Revoke active workspace trust removes covering parent
        reloaded.set_active_workspace([child]);
        assert!(reloaded.is_workspace_trusted());
        assert!(reloaded.revoke_active_workspace_trust().unwrap());
        assert!(!reloaded.is_workspace_trusted());

        let _ = std::fs::remove_dir_all(&dir);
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

        // startupPrompt=once tracks prompted workspaces; always/never respected
        svc.set_active_workspace(["/untrusted/project"]);
        assert!(svc.should_show_startup_prompt());
        svc.mark_startup_prompt_shown();
        assert!(!svc.should_show_startup_prompt());

        svc.update_settings(TrustSettings {
            enabled: true,
            startup_prompt: StartupPromptMode::Always,
            untrusted_files: UntrustedFilesMode::Prompt,
            empty_window: false,
        });
        assert!(svc.should_show_startup_prompt());

        // When empty_window=false and no folders open -> untrusted
        svc.set_active_workspace::<[&str; 0], &str>([]);
        assert!(!svc.is_workspace_trusted());

        // When trust.enabled=false -> always trusted
        svc.update_settings(TrustSettings {
            enabled: false,
            ..TrustSettings::default()
        });
        assert!(svc.is_workspace_trusted());
        assert!(svc.is_folder_trusted(remote_other_auth));
    }
}
