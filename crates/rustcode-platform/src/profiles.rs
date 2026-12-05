//! VS Code-compatible user profile management (`.code-profile` import/export,
//! per-profile settings, user-layer keybindings preserving defaults, snippets,
//! tasks, extension sets, global UI state, and per-window/workspace associations).

use crate::configuration::{strip_json_comments, ConfigurationService, ConfigurationTarget};
use crate::keybindings::{KeybindingService, KeybindingSource};
use crate::storage::{MementoScope, StorageBackend, StorageError};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use parking_lot::RwLock;
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

pub const DEFAULT_PROFILE_ID: &str = "default";
pub const DEFAULT_PROFILE_NAME: &str = "Default";
pub const PROFILE_GLOBAL_STATE_MEMENTO_EXT: &str = "rustcode.profile.globalState";
/// Maximum allowed `.code-profile` import payload size (8 MiB).
pub const MAX_CODE_PROFILE_BYTES: usize = 8 * 1024 * 1024;
/// Maximum allowed JSON nesting depth for `.code-profile` payloads and inner envelopes.
pub const MAX_CODE_PROFILE_JSON_DEPTH: usize = 64;
/// Maximum number of snippet files per profile.
pub const MAX_PROFILE_SNIPPETS: usize = 256;
/// Maximum byte length of a single snippet file (512 KiB).
pub const MAX_SNIPPET_BYTES: usize = 512 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserProfile {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(default)]
    pub use_for_workspaces: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileExtensionEntry {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileSnapshot {
    pub profile: UserProfile,
    #[serde(default = "empty_object")]
    pub settings: Value,
    /// User-layer `keybindings.json` override array (never includes built-in defaults).
    #[serde(default = "empty_array")]
    pub keybindings: Value,
    /// Relative snippet filename (e.g. `"rust.json"`, `"global.code-snippets"`) -> file contents.
    #[serde(default)]
    pub snippets: BTreeMap<String, String>,
    /// Profile `tasks.json` document, when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tasks: Option<Value>,
    #[serde(default)]
    pub extensions: Vec<ProfileExtensionEntry>,
    #[serde(default)]
    pub global_state: BTreeMap<String, Value>,
}

fn empty_object() -> Value {
    Value::Object(serde_json::Map::new())
}

fn empty_array() -> Value {
    Value::Array(Vec::new())
}

impl ProfileSnapshot {
    pub fn empty_for(profile: UserProfile) -> Self {
        Self {
            profile,
            settings: empty_object(),
            keybindings: empty_array(),
            snippets: BTreeMap::new(),
            tasks: None,
            extensions: Vec::new(),
            global_state: BTreeMap::new(),
        }
    }
}

/// Enable/disable/install delta computed when switching to a target profile's extension list.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileExtensionDelta {
    pub to_enable: Vec<String>,
    pub to_disable: Vec<String>,
    pub pending_installs: Vec<ProfileExtensionEntry>,
    pub already_matching: Vec<String>,
}

/// Detailed result returned by [`ProfileManager::switch_profile_full`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileSwitchOutcome {
    pub previous_profile_id: String,
    pub snapshot: ProfileSnapshot,
    pub extension_delta: ProfileExtensionDelta,
    pub global_state_applied: usize,
    pub global_state_removed: Vec<String>,
    pub reloaded_from_disk: bool,
}

/// Tracks the last raw disk content we wrote or read per profile so external user edits to
/// `<profile>/{settings,keybindings,tasks,extensions,globalState}.json` and `snippets/` are
/// ALWAYS reloaded reliably — even within the same filesystem timestamp tick — without
/// clobbering unsaved in-memory mutations.
#[derive(Debug, Clone, Default)]
struct ProfileDiskMirror {
    settings: Option<Vec<u8>>,
    keybindings: Option<Vec<u8>>,
    extensions: Option<Vec<u8>>,
    tasks: Option<Vec<u8>>,
    global_state: Option<Vec<u8>>,
    snippets: Option<BTreeMap<String, Vec<u8>>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProfilesIndexFile {
    active_profile_id: String,
    profiles: Vec<UserProfile>,
    #[serde(default)]
    window_profiles: BTreeMap<String, String>,
    #[serde(default)]
    workspace_uri_profiles: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CodeProfileWire {
    name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    icon: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    settings: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    keybindings: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    snippets: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tasks: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    extensions: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    global_state: Option<Value>,
}

/// Validate a snippet filename so it stays strictly inside `<profile>/snippets/`.
pub fn validate_snippet_filename(name: &str) -> Result<String, String> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.len() > 200 {
        return Err(format!("Invalid snippet filename '{}': invalid length", name));
    }
    if trimmed == "."
        || trimmed == ".."
        || trimmed.starts_with('.')
        || trimmed.contains("..")
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains(':')
        || trimmed.chars().any(|c| c == '\0' || c.is_control())
    {
        return Err(format!(
            "Invalid snippet filename '{}': path traversal or unsafe characters not allowed",
            name
        ));
    }
    let lower = trimmed.to_ascii_lowercase();
    if !lower.ends_with(".json") && !lower.ends_with(".code-snippets") {
        return Err(format!(
            "Invalid snippet filename '{}': must end with .json or .code-snippets",
            name
        ));
    }
    let stem_upper = trimmed
        .split('.')
        .next()
        .unwrap_or("")
        .to_ascii_uppercase();
    if matches!(
        stem_upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    ) {
        return Err(format!(
            "Invalid snippet filename '{}': reserved OS device name",
            name
        ));
    }
    Ok(trimmed.to_string())
}

/// Compute extension enable/disable/install actions needed to transition from `installed`
/// (`(extension_id, currently_enabled)`) to `target` profile extension entries.
pub fn compute_extension_delta(
    installed: &[(String, bool)],
    target: &[ProfileExtensionEntry],
) -> ProfileExtensionDelta {
    let mut delta = ProfileExtensionDelta::default();
    let mut installed_map: BTreeMap<String, (String, bool)> = BTreeMap::new();
    for (id, enabled) in installed {
        let key = id.trim().to_ascii_lowercase();
        if !key.is_empty() {
            installed_map.insert(key, (id.clone(), *enabled));
        }
    }

    let mut target_keys = HashSet::new();
    for entry in target {
        let key = entry.id.trim().to_ascii_lowercase();
        if key.is_empty() || !target_keys.insert(key.clone()) {
            continue;
        }
        if let Some((orig_id, cur_enabled)) = installed_map.get(&key) {
            if entry.enabled && !*cur_enabled {
                delta.to_enable.push(orig_id.clone());
            } else if !entry.enabled && *cur_enabled {
                delta.to_disable.push(orig_id.clone());
            } else {
                delta.already_matching.push(orig_id.clone());
            }
        } else if entry.enabled {
            delta.pending_installs.push(entry.clone());
        }
    }

    // If the target profile declares a specific extension set, disable currently enabled
    // extensions outside that set (matching VS Code per-profile extension isolation).
    if !target.is_empty() {
        for (key, (orig_id, cur_enabled)) in &installed_map {
            if *cur_enabled && !target_keys.contains(key) {
                delta.to_disable.push(orig_id.clone());
            }
        }
    }

    delta.to_enable.sort_by_key(|s| s.to_ascii_lowercase());
    delta.to_disable.sort_by_key(|s| s.to_ascii_lowercase());
    delta
        .already_matching
        .sort_by_key(|s| s.to_ascii_lowercase());
    delta
}

/// Apply a profile's `globalState` entries to a [`StorageBackend`] global memento namespace,
/// removing any keys owned by `outgoing_keys` that do not exist in `target`.
pub fn apply_profile_global_state(
    storage: &dyn StorageBackend,
    outgoing_keys: &[String],
    target: &BTreeMap<String, Value>,
) -> Result<Vec<String>, StorageError> {
    let mut removed = Vec::new();
    for key in outgoing_keys {
        if !target.contains_key(key) {
            storage.memento_update(
                MementoScope::Global,
                PROFILE_GLOBAL_STATE_MEMENTO_EXT,
                key,
                None,
            )?;
            removed.push(key.clone());
        }
    }
    for (key, val) in target {
        storage.memento_update(
            MementoScope::Global,
            PROFILE_GLOBAL_STATE_MEMENTO_EXT,
            key,
            Some(val.clone()),
        )?;
    }
    Ok(removed)
}

/// Extract ONLY the user-layer keybinding overrides from [`KeybindingService`] so built-in
/// default and extension-contributed keybindings are never copied into a profile snapshot.
fn capture_user_keybindings_only(kb: &KeybindingService, existing_snapshot: &Value) -> Value {
    let active_user: Vec<_> = kb
        .active_keybindings()
        .into_iter()
        .filter(|(_, src)| *src == KeybindingSource::User)
        .map(|(binding, _)| binding)
        .collect();

    let raw_all = kb
        .export_json()
        .as_array()
        .cloned()
        .unwrap_or_default();

    // Preserve user-layer `-command` negation rules that don't appear in `active_keybindings()`
    // by keeping entries from the exported raw list that match `-command` negation entries.
    let existing_negations: HashSet<String> = existing_snapshot
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| {
            let cmd = v.get("command").and_then(Value::as_str)?.trim();
            cmd.starts_with('-').then(|| cmd.to_string())
        })
        .collect();

    if active_user.is_empty() && existing_negations.is_empty() {
        // Also check if `raw_all` has trailing `-command` removals added directly via `load_user_keybindings_json`.
        let mut neg_only = Vec::new();
        for item in raw_all.iter().rev() {
            let cmd = item
                .get("command")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            if cmd.starts_with('-') {
                neg_only.push(item.clone());
            } else {
                break;
            }
        }
        neg_only.reverse();
        return Value::Array(neg_only);
    }

    let mut out = Vec::new();
    let mut used_raw_indices = HashSet::new();

    for binding in &active_user {
        let display = binding.chord.to_display_string();
        // Match from the tail where `user_raw_entries` are appended in `export_json()`.
        let matched = raw_all.iter().enumerate().rev().find(|(idx, item)| {
            if used_raw_indices.contains(idx) {
                return false;
            }
            item.get("command").and_then(Value::as_str).map(str::trim)
                == Some(binding.command.as_str())
        });
        if let Some((idx, raw_item)) = matched {
            used_raw_indices.insert(idx);
            out.push(raw_item.clone());
        } else {
            let mut obj = serde_json::Map::new();
            obj.insert("key".to_string(), Value::String(display));
            obj.insert("command".to_string(), Value::String(binding.command.clone()));
            if let Some(args) = &binding.args {
                obj.insert("args".to_string(), args.clone());
            }
            out.push(Value::Object(obj));
        }
    }

    for (idx, item) in raw_all.iter().enumerate() {
        if used_raw_indices.contains(&idx) {
            continue;
        }
        if let Some(cmd) = item.get("command").and_then(Value::as_str).map(str::trim) {
            if cmd.starts_with('-')
                && (existing_negations.contains(cmd)
                    || idx >= raw_all.len().saturating_sub(active_user.len() + 8))
            {
                out.push(item.clone());
            }
        }
    }

    Value::Array(out)
}

fn check_json_depth(raw: &str, max_depth: usize) -> Result<(), String> {
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    for b in raw.bytes() {
        if in_string {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
            continue;
        }
        match b {
            b'"' => in_string = true,
            b'{' | b'[' => {
                depth += 1;
                if depth > max_depth {
                    return Err(format!(
                        "JSON nesting depth exceeds maximum allowed limit ({})",
                        max_depth
                    ));
                }
            }
            b'}' | b']' => {
                depth = depth.saturating_sub(1);
            }
            _ => {}
        }
    }
    Ok(())
}

fn parse_bounded_jsonc(raw: &str, label: &str) -> Result<Value, String> {
    if raw.len() > MAX_CODE_PROFILE_BYTES {
        return Err(format!(
            "{} exceeds maximum size of {} bytes",
            label, MAX_CODE_PROFILE_BYTES
        ));
    }
    let stripped = strip_json_comments(raw);
    check_json_depth(&stripped, MAX_CODE_PROFILE_JSON_DEPTH)?;
    serde_json::from_str::<Value>(&stripped).map_err(|e| format!("Invalid {}: {}", label, e))
}

fn atomic_write_bytes(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
    }
    let tmp_name = format!(
        ".{}.tmp.{}.{}",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("profile"),
        std::process::id(),
        uuid::Uuid::new_v4()
    );
    let tmp_path = path.with_file_name(tmp_name);
    std::fs::write(&tmp_path, bytes).map_err(|e| e.to_string())?;
    if let Err(err) = std::fs::rename(&tmp_path, path) {
        if path.exists() {
            let _ = std::fs::remove_file(path);
            if let Err(err2) = std::fs::rename(&tmp_path, path) {
                let _ = std::fs::remove_file(&tmp_path);
                return Err(err2.to_string());
            }
        } else {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(err.to_string());
        }
    }
    Ok(())
}

fn normalize_workspace_uri(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() > 1 {
        trimmed.trim_end_matches(['/', '\\']).to_string()
    } else {
        trimmed.to_string()
    }
}

/// Manages named user profiles stored under `AppPaths::profiles_dir()`.
#[derive(Debug)]
pub struct ProfileManager {
    profiles_dir: PathBuf,
    profiles: BTreeMap<String, UserProfile>,
    snapshots: BTreeMap<String, ProfileSnapshot>,
    active_profile_id: String,
    window_profiles: BTreeMap<String, String>,
    workspace_uri_profiles: BTreeMap<String, String>,
    disk_mirrors: RwLock<BTreeMap<String, ProfileDiskMirror>>,
}

impl Clone for ProfileManager {
    fn clone(&self) -> Self {
        Self {
            profiles_dir: self.profiles_dir.clone(),
            profiles: self.profiles.clone(),
            snapshots: self.snapshots.clone(),
            active_profile_id: self.active_profile_id.clone(),
            window_profiles: self.window_profiles.clone(),
            workspace_uri_profiles: self.workspace_uri_profiles.clone(),
            disk_mirrors: RwLock::new(self.disk_mirrors.read().clone()),
        }
    }
}

impl ProfileManager {
    pub fn new(profiles_dir: impl AsRef<Path>) -> Self {
        let dir = profiles_dir.as_ref().to_path_buf();
        let default_profile = UserProfile {
            id: DEFAULT_PROFILE_ID.to_string(),
            name: DEFAULT_PROFILE_NAME.to_string(),
            icon: None,
            use_for_workspaces: Vec::new(),
        };
        let mut profiles = BTreeMap::new();
        profiles.insert(default_profile.id.clone(), default_profile.clone());
        let mut snapshots = BTreeMap::new();
        snapshots.insert(
            default_profile.id.clone(),
            ProfileSnapshot::empty_for(default_profile),
        );
        Self {
            profiles_dir: dir,
            profiles,
            snapshots,
            active_profile_id: DEFAULT_PROFILE_ID.to_string(),
            window_profiles: BTreeMap::new(),
            workspace_uri_profiles: BTreeMap::new(),
            disk_mirrors: RwLock::new(BTreeMap::new()),
        }
    }

    pub fn profiles_dir(&self) -> &Path {
        &self.profiles_dir
    }

    pub fn profile_dir(&self, id: &str) -> Result<PathBuf, String> {
        let valid = Self::validate_profile_id(id)?;
        Ok(self.profiles_dir.join(valid))
    }

    pub fn active_profile_id(&self) -> &str {
        &self.active_profile_id
    }

    pub fn active_profile(&self) -> &UserProfile {
        self.profiles
            .get(&self.active_profile_id)
            .or_else(|| self.profiles.get(DEFAULT_PROFILE_ID))
            .expect("default profile always exists")
    }

    pub fn list_profiles(&self) -> Vec<&UserProfile> {
        self.profiles.values().collect()
    }

    pub fn get_profile(&self, id: &str) -> Option<&UserProfile> {
        self.profiles.get(id)
    }

    pub fn snapshot(&self, id: &str) -> Option<&ProfileSnapshot> {
        self.snapshots.get(id)
    }

    pub fn validate_profile_id(id: &str) -> Result<String, String> {
        let trimmed = id.trim();
        if trimmed.is_empty() {
            return Err("Profile id cannot be empty".to_string());
        }
        if trimmed == "." || trimmed == ".." || trimmed.contains("..") {
            return Err(format!(
                "Invalid profile id '{}': path traversal not allowed",
                id
            ));
        }
        if !trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            return Err(format!(
                "Invalid profile id '{}': only [a-zA-Z0-9_-] allowed",
                id
            ));
        }
        Ok(trimmed.to_string())
    }

    fn slugify_name(&self, name: &str) -> String {
        let mut slug = String::new();
        let mut last_dash = false;
        for ch in name.trim().chars() {
            if ch.is_ascii_alphanumeric() {
                slug.push(ch.to_ascii_lowercase());
                last_dash = false;
            } else if (ch == '-' || ch == '_' || ch.is_whitespace())
                && !last_dash
                && !slug.is_empty()
            {
                slug.push('-');
                last_dash = true;
            }
        }
        let base = slug.trim_matches(['-', '_']).to_string();
        let base = if base.is_empty() {
            "profile".to_string()
        } else {
            base
        };
        if !self.profiles.contains_key(&base) {
            return base;
        }
        let mut n = 2usize;
        loop {
            let candidate = format!("{}-{}", base, n);
            if !self.profiles.contains_key(&candidate) {
                return candidate;
            }
            n += 1;
        }
    }

    pub fn create_profile(
        &mut self,
        name: &str,
        icon: Option<String>,
        copy_from_id: Option<&str>,
    ) -> Result<UserProfile, String> {
        let trimmed_name = name.trim();
        if trimmed_name.is_empty() {
            return Err("Profile name cannot be empty".to_string());
        }
        let id = self.slugify_name(trimmed_name);
        let profile = UserProfile {
            id: id.clone(),
            name: trimmed_name.to_string(),
            icon,
            use_for_workspaces: Vec::new(),
        };
        let snapshot = if let Some(source_id) = copy_from_id {
            let mut copied = self
                .snapshots
                .get(source_id)
                .ok_or_else(|| format!("Source profile '{}' not found", source_id))?
                .clone();
            copied.profile = profile.clone();
            copied
        } else {
            ProfileSnapshot::empty_for(profile.clone())
        };
        self.profiles.insert(id.clone(), profile.clone());
        self.snapshots.insert(id, snapshot);
        Ok(profile)
    }

    pub fn rename_profile(&mut self, id: &str, new_name: &str) -> Result<UserProfile, String> {
        let trimmed = new_name.trim();
        if trimmed.is_empty() {
            return Err("Profile name cannot be empty".to_string());
        }
        let profile = self
            .profiles
            .get_mut(id)
            .ok_or_else(|| format!("Profile '{}' not found", id))?;
        profile.name = trimmed.to_string();
        if let Some(snap) = self.snapshots.get_mut(id) {
            snap.profile = profile.clone();
        }
        Ok(profile.clone())
    }

    pub fn bind_workspace_to_profile(
        &mut self,
        id: &str,
        workspace_root: &Path,
    ) -> Result<(), String> {
        let key = workspace_root.to_string_lossy().to_string();
        for profile in self.profiles.values_mut() {
            profile.use_for_workspaces.retain(|w| w != &key);
        }
        let profile = self
            .profiles
            .get_mut(id)
            .ok_or_else(|| format!("Profile '{}' not found", id))?;
        profile.use_for_workspaces.push(key.clone());
        if let Some(snap) = self.snapshots.get_mut(id) {
            snap.profile = profile.clone();
        }
        self.workspace_uri_profiles
            .insert(normalize_workspace_uri(&key), id.to_string());
        Ok(())
    }

    pub fn profile_for_workspace(&self, workspace_root: &Path) -> Option<&UserProfile> {
        let needle = workspace_root.to_string_lossy();
        if let Some(p) = self
            .profiles
            .values()
            .find(|p| p.use_for_workspaces.iter().any(|w| w == needle.as_ref()))
        {
            return Some(p);
        }
        let norm = normalize_workspace_uri(needle.as_ref());
        self.workspace_uri_profiles
            .get(&norm)
            .and_then(|id| self.profiles.get(id))
    }

    /// Associate a workspace URI (e.g. `file:///proj`, `vscode-remote://wsl+Ubuntu/proj`) with a profile.
    pub fn bind_workspace_uri_to_profile(
        &mut self,
        profile_id: &str,
        workspace_uri: &str,
    ) -> Result<(), String> {
        Self::validate_profile_id(profile_id)?;
        if !self.profiles.contains_key(profile_id) {
            return Err(format!("Profile '{}' not found", profile_id));
        }
        let norm = normalize_workspace_uri(workspace_uri);
        if norm.is_empty() {
            return Err("Workspace URI cannot be empty".to_string());
        }
        self.workspace_uri_profiles
            .insert(norm, profile_id.to_string());
        Ok(())
    }

    pub fn profile_for_workspace_uri(&self, workspace_uri: &str) -> Option<&UserProfile> {
        let norm = normalize_workspace_uri(workspace_uri);
        self.workspace_uri_profiles
            .get(&norm)
            .and_then(|id| self.profiles.get(id))
            .or_else(|| {
                self.profiles
                    .values()
                    .find(|p| p.use_for_workspaces.iter().any(|w| normalize_workspace_uri(w) == norm))
            })
    }

    /// Associate a specific workbench window ID with a profile (persisted in `profiles.json`).
    pub fn set_window_profile(&mut self, window_id: &str, profile_id: &str) -> Result<(), String> {
        Self::validate_profile_id(profile_id)?;
        let win = window_id.trim();
        if win.is_empty() {
            return Err("Window id cannot be empty".to_string());
        }
        if !self.profiles.contains_key(profile_id) {
            return Err(format!("Profile '{}' not found", profile_id));
        }
        self.window_profiles
            .insert(win.to_string(), profile_id.to_string());
        Ok(())
    }

    pub fn clear_window_profile(&mut self, window_id: &str) -> Option<String> {
        self.window_profiles.remove(window_id.trim())
    }

    pub fn profile_id_for_window(&self, window_id: &str) -> Option<&str> {
        self.window_profiles.get(window_id.trim()).map(String::as_str)
    }

    pub fn profile_for_window(&self, window_id: &str) -> Option<&UserProfile> {
        let id = self.profile_id_for_window(window_id)?;
        self.profiles.get(id)
    }

    pub fn window_profile_associations(&self) -> &BTreeMap<String, String> {
        &self.window_profiles
    }

    pub fn workspace_uri_associations(&self) -> &BTreeMap<String, String> {
        &self.workspace_uri_profiles
    }

    pub fn delete_profile(&mut self, id: &str) -> Result<(), String> {
        Self::validate_profile_id(id)?;
        if id == DEFAULT_PROFILE_ID {
            return Err("Cannot delete the Default profile".to_string());
        }
        if self.profiles.remove(id).is_none() {
            return Err(format!("Profile '{}' not found", id));
        }
        self.snapshots.remove(id);
        self.disk_mirrors.write().remove(id);
        self.window_profiles.retain(|_, pid| pid != id);
        self.workspace_uri_profiles.retain(|_, pid| pid != id);
        if self.active_profile_id == id {
            self.active_profile_id = DEFAULT_PROFILE_ID.to_string();
        }
        let dir = self.profiles_dir.join(id);
        if dir.exists() {
            let _ = std::fs::remove_dir_all(&dir);
        }
        Ok(())
    }

    pub fn update_profile_extensions(
        &mut self,
        id: &str,
        extensions: Vec<ProfileExtensionEntry>,
    ) -> Result<(), String> {
        let snap = self
            .snapshots
            .get_mut(id)
            .ok_or_else(|| format!("Profile '{}' not found", id))?;
        snap.extensions = extensions;
        Ok(())
    }

    pub fn set_profile_snippet(
        &mut self,
        id: &str,
        filename: &str,
        content: String,
    ) -> Result<(), String> {
        Self::validate_profile_id(id)?;
        let clean_name = validate_snippet_filename(filename)?;
        if content.len() > MAX_SNIPPET_BYTES {
            return Err(format!(
                "Snippet '{}' exceeds maximum size of {} bytes",
                clean_name, MAX_SNIPPET_BYTES
            ));
        }
        let snap = self
            .snapshots
            .get_mut(id)
            .ok_or_else(|| format!("Profile '{}' not found", id))?;
        if !snap.snippets.contains_key(&clean_name) && snap.snippets.len() >= MAX_PROFILE_SNIPPETS {
            return Err(format!(
                "Profile '{}' exceeds maximum snippet count ({})",
                id, MAX_PROFILE_SNIPPETS
            ));
        }
        snap.snippets.insert(clean_name, content);
        Ok(())
    }

    pub fn remove_profile_snippet(&mut self, id: &str, filename: &str) -> Result<bool, String> {
        Self::validate_profile_id(id)?;
        let clean_name = validate_snippet_filename(filename)?;
        let snap = self
            .snapshots
            .get_mut(id)
            .ok_or_else(|| format!("Profile '{}' not found", id))?;
        Ok(snap.snippets.remove(&clean_name).is_some())
    }

    pub fn set_profile_tasks(&mut self, id: &str, tasks: Option<Value>) -> Result<(), String> {
        Self::validate_profile_id(id)?;
        let snap = self
            .snapshots
            .get_mut(id)
            .ok_or_else(|| format!("Profile '{}' not found", id))?;
        snap.tasks = tasks;
        Ok(())
    }

    pub fn set_profile_global_state(
        &mut self,
        id: &str,
        global_state: BTreeMap<String, Value>,
    ) -> Result<(), String> {
        Self::validate_profile_id(id)?;
        let snap = self
            .snapshots
            .get_mut(id)
            .ok_or_else(|| format!("Profile '{}' not found", id))?;
        snap.global_state = global_state;
        Ok(())
    }

    pub fn set_profile_keybindings(&mut self, id: &str, keybindings: Value) -> Result<(), String> {
        Self::validate_profile_id(id)?;
        if !keybindings.is_array() {
            return Err("Profile keybindings must be a JSON array".to_string());
        }
        let snap = self
            .snapshots
            .get_mut(id)
            .ok_or_else(|| format!("Profile '{}' not found", id))?;
        snap.keybindings = keybindings;
        Ok(())
    }

    /// Snapshot live user configuration, **user-layer** keybindings (preserving built-in defaults),
    /// extension state, and global UI state into the currently active profile.
    pub fn capture_current_into_active(
        &mut self,
        config: &ConfigurationService,
        keybindings: Option<&KeybindingService>,
        extensions: Vec<ProfileExtensionEntry>,
        global_state: BTreeMap<String, Value>,
    ) {
        let id = self.active_profile_id.clone();
        let profile = self.active_profile().clone();
        let existing = self.snapshots.get(&id);
        let snippets = existing.map(|s| s.snippets.clone()).unwrap_or_default();
        let tasks = existing.and_then(|s| s.tasks.clone());
        let prev_kb = existing
            .map(|s| s.keybindings.clone())
            .unwrap_or_else(empty_array);

        let settings = config.user_layer();
        let kb_val = keybindings
            .map(|kb| capture_user_keybindings_only(kb, &prev_kb))
            .unwrap_or_else(empty_array);
        self.snapshots.insert(
            id,
            ProfileSnapshot {
                profile,
                settings,
                keybindings: kb_val,
                snippets,
                tasks,
                extensions,
                global_state,
            },
        );
    }

    /// Unconditionally reload `<profile>/{settings,keybindings,extensions,tasks,globalState}.json`
    /// and `<profile>/snippets/*` from disk into memory.
    pub fn reload_profile_from_disk(&mut self, id: &str) -> Result<ProfileSnapshot, String> {
        Self::validate_profile_id(id)?;
        let _ = self.sync_profile_files_from_disk(id, true)?;
        self.snapshots
            .get(id)
            .cloned()
            .ok_or_else(|| format!("Profile '{}' not found", id))
    }

    fn sync_profile_files_from_disk(&mut self, id: &str, force: bool) -> Result<bool, String> {
        let dir = self.profiles_dir.join(id);
        if !dir.is_dir() {
            return Ok(false);
        }
        let Some(snap) = self.snapshots.get_mut(id) else {
            return Err(format!("Profile '{}' not found", id));
        };
        let mut mirrors_guard = self.disk_mirrors.write();
        let mirror = mirrors_guard.entry(id.to_string()).or_default();
        let mut reloaded = false;

        // 1. settings.json
        let settings_path = dir.join("settings.json");
        if settings_path.is_file() {
            let bytes = std::fs::read(&settings_path).map_err(|e| e.to_string())?;
            if force || mirror.settings.as_deref() != Some(bytes.as_slice()) {
                let raw = String::from_utf8_lossy(&bytes);
                let parsed = parse_bounded_jsonc(&raw, "profile settings.json")?;
                if parsed.is_object() {
                    snap.settings = parsed;
                }
                mirror.settings = Some(bytes);
                reloaded = true;
            }
        }

        // 2. keybindings.json (user-layer overrides only)
        let kb_path = dir.join("keybindings.json");
        if kb_path.is_file() {
            let bytes = std::fs::read(&kb_path).map_err(|e| e.to_string())?;
            if force || mirror.keybindings.as_deref() != Some(bytes.as_slice()) {
                let raw = String::from_utf8_lossy(&bytes);
                let parsed = parse_bounded_jsonc(&raw, "profile keybindings.json")?;
                if parsed.is_array() {
                    snap.keybindings = parsed;
                }
                mirror.keybindings = Some(bytes);
                reloaded = true;
            }
        }

        // 3. extensions.json
        let ext_path = dir.join("extensions.json");
        if ext_path.is_file() {
            let bytes = std::fs::read(&ext_path).map_err(|e| e.to_string())?;
            if force || mirror.extensions.as_deref() != Some(bytes.as_slice()) {
                let raw = String::from_utf8_lossy(&bytes);
                let val = parse_bounded_jsonc(&raw, "profile extensions.json")?;
                snap.extensions = decode_profile_extensions(Some(val))?;
                mirror.extensions = Some(bytes);
                reloaded = true;
            }
        }

        // 4. tasks.json
        let tasks_path = dir.join("tasks.json");
        if tasks_path.is_file() {
            let bytes = std::fs::read(&tasks_path).map_err(|e| e.to_string())?;
            if force || mirror.tasks.as_deref() != Some(bytes.as_slice()) {
                let raw = String::from_utf8_lossy(&bytes);
                let val = parse_bounded_jsonc(&raw, "profile tasks.json")?;
                snap.tasks = Some(val);
                mirror.tasks = Some(bytes);
                reloaded = true;
            }
        }

        // 5. globalState.json
        let gs_path = dir.join("globalState.json");
        if gs_path.is_file() {
            let bytes = std::fs::read(&gs_path).map_err(|e| e.to_string())?;
            if force || mirror.global_state.as_deref() != Some(bytes.as_slice()) {
                let raw = String::from_utf8_lossy(&bytes);
                let val = parse_bounded_jsonc(&raw, "profile globalState.json")?;
                snap.global_state = decode_global_state(Some(val))?;
                mirror.global_state = Some(bytes);
                reloaded = true;
            }
        }

        // 6. snippets/
        let snippets_dir = dir.join("snippets");
        if snippets_dir.is_dir() {
            let mut disk_snippets: BTreeMap<String, Vec<u8>> = BTreeMap::new();
            let entries = std::fs::read_dir(&snippets_dir).map_err(|e| e.to_string())?;
            for entry in entries.flatten() {
                let Ok(ft) = entry.file_type() else {
                    continue;
                };
                if !ft.is_file() {
                    continue;
                }
                let fname = entry.file_name().to_string_lossy().into_owned();
                let Ok(clean) = validate_snippet_filename(&fname) else {
                    continue;
                };
                if disk_snippets.len() >= MAX_PROFILE_SNIPPETS {
                    break;
                }
                if let Ok(bytes) = std::fs::read(entry.path()) {
                    if bytes.len() <= MAX_SNIPPET_BYTES {
                        disk_snippets.insert(clean, bytes);
                    }
                }
            }
            if force || mirror.snippets.as_ref() != Some(&disk_snippets) {
                snap.snippets = disk_snippets
                    .iter()
                    .map(|(k, b)| (k.clone(), String::from_utf8_lossy(b).into_owned()))
                    .collect();
                mirror.snippets = Some(disk_snippets);
                reloaded = true;
            }
        }

        Ok(reloaded)
    }

    /// Switch the active profile while **preserving built-in default and extension keybindings**
    /// (only layering the target profile's user `keybindings.json`), reloading any user-edited
    /// profile files from disk first.
    pub fn switch_profile(
        &mut self,
        id: &str,
        config: &ConfigurationService,
        keybindings: Option<&KeybindingService>,
    ) -> Result<ProfileSnapshot, String> {
        let outcome = self.switch_profile_full(id, config, keybindings, None, None, None)?;
        Ok(outcome.snapshot)
    }

    /// Full profile switch:
    /// 1. Snapshots outgoing profile's live settings, user-layer keybindings, extensions (if supplied),
    ///    and `globalState` (if supplied) so switching back restores them verbatim.
    /// 2. Reloads any externally edited `<profile>/{settings,keybindings,extensions,tasks,globalState}.json`
    ///    and `<profile>/snippets/*` from disk.
    /// 3. Applies target `settings.json` to `config` and layers target user `keybindings.json` onto
    ///    `keybindings` via `load_user_keybindings_json` (NEVER wiping default/extension bindings!).
    /// 4. Computes the [`ProfileExtensionDelta`] (enable/disable + pending installs).
    /// 5. Applies target `globalState` to `live_global_state` and optional `storage` backend.
    pub fn switch_profile_full(
        &mut self,
        id: &str,
        config: &ConfigurationService,
        keybindings: Option<&KeybindingService>,
        installed_extensions: Option<&[(String, bool)]>,
        live_global_state: Option<&mut BTreeMap<String, Value>>,
        storage: Option<&dyn StorageBackend>,
    ) -> Result<ProfileSwitchOutcome, String> {
        Self::validate_profile_id(id)?;
        if !self.snapshots.contains_key(id) {
            return Err(format!("Profile '{}' not found", id));
        }

        let previous_profile_id = self.active_profile_id.clone();

        // Snapshot outgoing profile state before switching away (unless refreshing same profile).
        let outgoing_gs_keys: Vec<String> = if previous_profile_id != id {
            if let Some(out_snap) = self.snapshots.get_mut(&previous_profile_id) {
                out_snap.settings = config.user_layer();
                if let Some(kb) = keybindings {
                    out_snap.keybindings = capture_user_keybindings_only(kb, &out_snap.keybindings);
                }
                if let Some(live_gs) = live_global_state.as_deref() {
                    out_snap.global_state = live_gs.clone();
                }
                if let Some(inst) = installed_extensions {
                    // Record enabled/disabled state for outgoing profile extensions when empty
                    // or update flags for matching entries while preserving pinned versions.
                    if out_snap.extensions.is_empty() {
                        out_snap.extensions = inst
                            .iter()
                            .map(|(eid, en)| ProfileExtensionEntry {
                                id: eid.clone(),
                                version: None,
                                enabled: *en,
                            })
                            .collect();
                    } else {
                        for entry in &mut out_snap.extensions {
                            if let Some((_, en)) = inst
                                .iter()
                                .find(|(eid, _)| eid.eq_ignore_ascii_case(&entry.id))
                            {
                                entry.enabled = *en;
                            }
                        }
                    }
                }
                out_snap.global_state.keys().cloned().collect()
            } else {
                Vec::new()
            }
        } else {
            self.snapshots
                .get(&previous_profile_id)
                .map(|s| s.global_state.keys().cloned().collect())
                .unwrap_or_default()
        };

        // Reload any user-edited files on disk for the incoming profile.
        let reloaded_from_disk = self.sync_profile_files_from_disk(id, false)?;

        let snapshot = self
            .snapshots
            .get(id)
            .cloned()
            .ok_or_else(|| format!("Profile '{}' not found", id))?;

        let settings_str =
            serde_json::to_string_pretty(&snapshot.settings).map_err(|e| e.to_string())?;
        config.load_user_settings(&settings_str)?;

        // CRITICAL: replace ONLY the User override layer; NEVER call `replace_from_json`,
        // which wipes built-in defaults and extension-contributed keybindings.
        if let Some(kb) = keybindings {
            let kb_str =
                serde_json::to_string_pretty(&snapshot.keybindings).map_err(|e| e.to_string())?;
            kb.load_user_keybindings_json(&kb_str)?;
        }

        let extension_delta = match installed_extensions {
            Some(inst) => compute_extension_delta(inst, &snapshot.extensions),
            None => ProfileExtensionDelta::default(),
        };

        let mut global_state_removed = Vec::new();
        if let Some(live_gs) = live_global_state {
            for k in live_gs.keys() {
                if !snapshot.global_state.contains_key(k) {
                    global_state_removed.push(k.clone());
                }
            }
            live_gs.clear();
            for (k, v) in &snapshot.global_state {
                live_gs.insert(k.clone(), v.clone());
            }
        }
        if let Some(store) = storage {
            let removed_store =
                apply_profile_global_state(store, &outgoing_gs_keys, &snapshot.global_state)
                    .map_err(|e| e.to_string())?;
            if global_state_removed.is_empty() {
                global_state_removed = removed_store;
            }
        }
        let global_state_applied = snapshot.global_state.len();

        self.active_profile_id = id.to_string();
        Ok(ProfileSwitchOutcome {
            previous_profile_id,
            snapshot,
            extension_delta,
            global_state_applied,
            global_state_removed,
            reloaded_from_disk,
        })
    }

    /// Export a profile in standard VS Code `.code-profile` JSON wire format
    /// (`name`, `icon`, `settings`, `keybindings`, `snippets`, `tasks`, `extensions`, `globalState`
    /// encoded with VS Code's stringified section envelopes).
    pub fn export_code_profile(&self, id: &str) -> Result<String, String> {
        Self::validate_profile_id(id)?;
        let snap = self
            .snapshots
            .get(id)
            .ok_or_else(|| format!("Profile '{}' not found", id))?;

        let settings_envelope = serde_json::json!({
            "settings": serde_json::to_string_pretty(&snap.settings).map_err(|e| e.to_string())?
        });
        let keybindings_envelope = serde_json::json!({
            "keybindings": serde_json::to_string_pretty(&snap.keybindings).map_err(|e| e.to_string())?
        });
        let snippets_envelope = if snap.snippets.is_empty() {
            None
        } else {
            let mut validated = serde_json::Map::new();
            for (fname, content) in &snap.snippets {
                let clean = validate_snippet_filename(fname)?;
                validated.insert(clean, Value::String(content.clone()));
            }
            Some(Value::String(
                serde_json::to_string_pretty(&serde_json::json!({ "snippets": validated }))
                    .map_err(|e| e.to_string())?,
            ))
        };
        let tasks_envelope = match &snap.tasks {
            Some(tasks_val) => Some(Value::String(
                serde_json::to_string_pretty(&serde_json::json!({
                    "tasks": serde_json::to_string_pretty(tasks_val).map_err(|e| e.to_string())?
                }))
                .map_err(|e| e.to_string())?,
            )),
            None => None,
        };
        let ext_wire: Vec<Value> = snap
            .extensions
            .iter()
            .map(|e| {
                let mut obj = serde_json::Map::new();
                obj.insert(
                    "identifier".to_string(),
                    serde_json::json!({ "id": e.id }),
                );
                if let Some(ver) = &e.version {
                    obj.insert("version".to_string(), Value::String(ver.clone()));
                }
                if !e.enabled {
                    obj.insert("disabled".to_string(), Value::Bool(true));
                }
                Value::Object(obj)
            })
            .collect();
        let gs_envelope = serde_json::json!({
            "storage": snap.global_state
        });

        let wire = CodeProfileWire {
            name: snap.profile.name.clone(),
            icon: snap.profile.icon.clone(),
            settings: Some(Value::String(
                serde_json::to_string_pretty(&settings_envelope).map_err(|e| e.to_string())?,
            )),
            keybindings: Some(Value::String(
                serde_json::to_string_pretty(&keybindings_envelope).map_err(|e| e.to_string())?,
            )),
            snippets: snippets_envelope,
            tasks: tasks_envelope,
            extensions: Some(Value::String(
                serde_json::to_string_pretty(&ext_wire).map_err(|e| e.to_string())?,
            )),
            global_state: Some(Value::String(
                serde_json::to_string_pretty(&gs_envelope).map_err(|e| e.to_string())?,
            )),
        };
        serde_json::to_string_pretty(&wire)
            .map_err(|e| format!("Failed to serialize profile: {}", e))
    }

    /// Import a VS Code `.code-profile` JSON payload (supports both VS Code stringified section
    /// envelopes and plain JSON objects/arrays, with strict size, depth, and snippet path-traversal guards).
    pub fn import_code_profile(
        &mut self,
        json_str: &str,
        activate: bool,
        config: Option<&ConfigurationService>,
        keybindings: Option<&KeybindingService>,
    ) -> Result<UserProfile, String> {
        if json_str.len() > MAX_CODE_PROFILE_BYTES {
            return Err(format!(
                ".code-profile payload exceeds maximum size of {} bytes",
                MAX_CODE_PROFILE_BYTES
            ));
        }
        let stripped = strip_json_comments(json_str);
        check_json_depth(&stripped, MAX_CODE_PROFILE_JSON_DEPTH)?;
        let wire: CodeProfileWire = serde_json::from_str(&stripped)
            .map_err(|e| format!("Invalid .code-profile JSON: {}", e))?;

        let settings = decode_profile_settings(wire.settings)?;
        let kb_val = decode_profile_keybindings(wire.keybindings)?;
        let snippets = decode_profile_snippets(wire.snippets)?;
        let tasks = decode_profile_tasks(wire.tasks)?;
        let extensions = decode_profile_extensions(wire.extensions)?;
        let global_state = decode_global_state(wire.global_state)?;

        let profile = self.create_profile(&wire.name, wire.icon, None)?;
        let snap = ProfileSnapshot {
            profile: profile.clone(),
            settings,
            keybindings: kb_val,
            snippets,
            tasks,
            extensions,
            global_state,
        };
        self.snapshots.insert(profile.id.clone(), snap);

        if activate {
            if let Some(cfg) = config {
                let _ = self.switch_profile(&profile.id, cfg, keybindings)?;
            } else {
                self.active_profile_id = profile.id.clone();
            }
        }
        Ok(profile)
    }

    pub fn apply_settings_update_to_active(&mut self, key: &str, value: Value) {
        if let Some(snap) = self.snapshots.get_mut(&self.active_profile_id) {
            let mut obj = snap.settings.as_object().cloned().unwrap_or_default();
            obj.insert(key.to_string(), value);
            snap.settings = Value::Object(obj);
        }
    }

    pub fn load_from_disk(&mut self) -> Result<(), String> {
        let index_path = self.profiles_dir.join("profiles.json");
        if !index_path.exists() {
            return Ok(());
        }
        let raw = std::fs::read_to_string(&index_path).map_err(|e| e.to_string())?;
        check_json_depth(&raw, MAX_CODE_PROFILE_JSON_DEPTH)?;
        let index: ProfilesIndexFile = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
        let mut profiles = BTreeMap::new();
        let mut snapshots = BTreeMap::new();

        for profile in index.profiles {
            if Self::validate_profile_id(&profile.id).is_err() {
                continue;
            }
            let dir = self.profiles_dir.join(&profile.id);
            let snap_path = dir.join("profile.json");
            let mut snap = if snap_path.exists() {
                let raw_snap = std::fs::read_to_string(&snap_path).map_err(|e| e.to_string())?;
                serde_json::from_str::<ProfileSnapshot>(&raw_snap).map_err(|e| e.to_string())?
            } else {
                ProfileSnapshot::empty_for(profile.clone())
            };
            snap.profile = profile.clone();
            profiles.insert(profile.id.clone(), profile.clone());
            snapshots.insert(profile.id.clone(), snap);
        }

        if !profiles.contains_key(DEFAULT_PROFILE_ID) {
            let def = UserProfile {
                id: DEFAULT_PROFILE_ID.to_string(),
                name: DEFAULT_PROFILE_NAME.to_string(),
                icon: None,
                use_for_workspaces: Vec::new(),
            };
            profiles.insert(def.id.clone(), def.clone());
            snapshots.insert(def.id.clone(), ProfileSnapshot::empty_for(def));
        }

        self.profiles = profiles;
        self.snapshots = snapshots;
        self.disk_mirrors.write().clear();
        self.window_profiles = index
            .window_profiles
            .into_iter()
            .filter(|(_, pid)| self.profiles.contains_key(pid))
            .collect();
        self.workspace_uri_profiles = index
            .workspace_uri_profiles
            .into_iter()
            .filter(|(_, pid)| self.profiles.contains_key(pid))
            .collect();
        self.active_profile_id = if self.profiles.contains_key(&index.active_profile_id) {
            index.active_profile_id
        } else {
            DEFAULT_PROFILE_ID.to_string()
        };

        // Always overlay individual `<profile>/{settings,keybindings,extensions,tasks,globalState}.json`
        // and `snippets/` files from disk so direct user edits always win over stale `profile.json`.
        let ids: Vec<String> = self.profiles.keys().cloned().collect();
        for id in ids {
            let _ = self.sync_profile_files_from_disk(&id, true)?;
        }
        Ok(())
    }

    pub fn save_to_disk(&self) -> Result<(), String> {
        std::fs::create_dir_all(&self.profiles_dir).map_err(|e| e.to_string())?;
        let index = ProfilesIndexFile {
            active_profile_id: self.active_profile_id.clone(),
            profiles: self.profiles.values().cloned().collect(),
            window_profiles: self.window_profiles.clone(),
            workspace_uri_profiles: self.workspace_uri_profiles.clone(),
        };
        let index_json = serde_json::to_string_pretty(&index).map_err(|e| e.to_string())?;
        atomic_write_bytes(&self.profiles_dir.join("profiles.json"), index_json.as_bytes())?;

        let mut mirrors = self.disk_mirrors.write();
        for (id, snap) in &self.snapshots {
            let mirror = write_single_profile_dir(&self.profiles_dir, id, snap)?;
            mirrors.insert(id.clone(), mirror);
        }
        Ok(())
    }

    /// Seed or update a user setting directly into a profile snapshot (useful in tests / migration).
    pub fn set_profile_setting(&mut self, id: &str, key: &str, value: Value) -> Result<(), String> {
        Self::validate_profile_id(id)?;
        let snap = self
            .snapshots
            .get_mut(id)
            .ok_or_else(|| format!("Profile '{}' not found", id))?;
        let mut obj = snap.settings.as_object().cloned().unwrap_or_default();
        obj.insert(key.to_string(), value);
        snap.settings = Value::Object(obj);
        Ok(())
    }

    /// Apply a user config key into `ConfigurationService::User` target.
    pub fn set_active_user_setting(
        &mut self,
        config: &ConfigurationService,
        key: &str,
        value: Value,
    ) -> Result<(), String> {
        config.update(key, value.clone(), ConfigurationTarget::User)?;
        self.apply_settings_update_to_active(key, value);
        Ok(())
    }
}

fn write_single_profile_dir(
    profiles_dir: &Path,
    id: &str,
    snap: &ProfileSnapshot,
) -> Result<ProfileDiskMirror, String> {
    ProfileManager::validate_profile_id(id)?;
    let dir = profiles_dir.join(id);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;

    let snap_json = serde_json::to_string_pretty(snap).map_err(|e| e.to_string())?;
    atomic_write_bytes(&dir.join("profile.json"), snap_json.as_bytes())?;

    let settings_bytes = serde_json::to_vec_pretty(&snap.settings).map_err(|e| e.to_string())?;
    atomic_write_bytes(&dir.join("settings.json"), &settings_bytes)?;

    let kb_bytes = serde_json::to_vec_pretty(&snap.keybindings).map_err(|e| e.to_string())?;
    atomic_write_bytes(&dir.join("keybindings.json"), &kb_bytes)?;

    let ext_bytes = serde_json::to_vec_pretty(&snap.extensions).map_err(|e| e.to_string())?;
    atomic_write_bytes(&dir.join("extensions.json"), &ext_bytes)?;

    let gs_bytes = serde_json::to_vec_pretty(&snap.global_state).map_err(|e| e.to_string())?;
    atomic_write_bytes(&dir.join("globalState.json"), &gs_bytes)?;

    let tasks_path = dir.join("tasks.json");
    let tasks_bytes = if let Some(tasks) = &snap.tasks {
        let b = serde_json::to_vec_pretty(tasks).map_err(|e| e.to_string())?;
        atomic_write_bytes(&tasks_path, &b)?;
        Some(b)
    } else {
        if tasks_path.exists() {
            let _ = std::fs::remove_file(&tasks_path);
        }
        None
    };

    let snippets_dir = dir.join("snippets");
    let mut snippet_mirror = BTreeMap::new();
    if !snap.snippets.is_empty() {
        std::fs::create_dir_all(&snippets_dir).map_err(|e| e.to_string())?;
        for (fname, content) in &snap.snippets {
            let clean = validate_snippet_filename(fname)?;
            let b = content.as_bytes().to_vec();
            atomic_write_bytes(&snippets_dir.join(&clean), &b)?;
            snippet_mirror.insert(clean, b);
        }
        if let Ok(entries) = std::fs::read_dir(&snippets_dir) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if !snippet_mirror.contains_key(&name) && entry.path().is_file() {
                    let _ = std::fs::remove_file(entry.path());
                }
            }
        }
    } else if snippets_dir.is_dir() {
        let _ = std::fs::remove_dir_all(&snippets_dir);
    }

    Ok(ProfileDiskMirror {
        settings: Some(settings_bytes),
        keybindings: Some(kb_bytes),
        extensions: Some(ext_bytes),
        tasks: tasks_bytes,
        global_state: Some(gs_bytes),
        snippets: Some(snippet_mirror),
    })
}

fn decode_profile_settings(raw: Option<Value>) -> Result<Value, String> {
    let Some(val) = raw else {
        return Ok(empty_object());
    };
    let unwrapped = match val {
        Value::String(s) => parse_bounded_jsonc(&s, "settings payload in .code-profile")?,
        other => other,
    };
    if let Some(inner) = unwrapped.get("settings") {
        match inner {
            Value::String(s) => parse_bounded_jsonc(s, "nested settings JSON"),
            Value::Object(_) => Ok(inner.clone()),
            _ => Ok(empty_object()),
        }
    } else if unwrapped.is_object() {
        Ok(unwrapped)
    } else {
        Ok(empty_object())
    }
}

fn decode_profile_keybindings(raw: Option<Value>) -> Result<Value, String> {
    let Some(val) = raw else {
        return Ok(empty_array());
    };
    let unwrapped = match val {
        Value::String(s) => parse_bounded_jsonc(&s, "keybindings payload in .code-profile")?,
        other => other,
    };
    if let Some(inner) = unwrapped.get("keybindings") {
        match inner {
            Value::String(s) => parse_bounded_jsonc(s, "nested keybindings JSON"),
            Value::Array(_) => Ok(inner.clone()),
            _ => Ok(empty_array()),
        }
    } else if unwrapped.is_array() {
        Ok(unwrapped)
    } else {
        Ok(empty_array())
    }
}

fn decode_profile_snippets(raw: Option<Value>) -> Result<BTreeMap<String, String>, String> {
    let Some(val) = raw else {
        return Ok(BTreeMap::new());
    };
    let unwrapped = match val {
        Value::String(s) => parse_bounded_jsonc(&s, "snippets payload in .code-profile")?,
        other => other,
    };
    let map_obj = match unwrapped.get("snippets").and_then(Value::as_object) {
        Some(inner) => inner,
        None => match unwrapped.as_object() {
            Some(obj) => obj,
            None => return Ok(BTreeMap::new()),
        },
    };
    if map_obj.len() > MAX_PROFILE_SNIPPETS {
        return Err(format!(
            "Profile snippets exceed maximum count ({})",
            MAX_PROFILE_SNIPPETS
        ));
    }
    let mut out = BTreeMap::new();
    for (fname, content_val) in map_obj {
        let clean = validate_snippet_filename(fname)?;
        let content = match content_val {
            Value::String(s) => s.clone(),
            other => serde_json::to_string_pretty(other).map_err(|e| e.to_string())?,
        };
        if content.len() > MAX_SNIPPET_BYTES {
            return Err(format!(
                "Snippet '{}' exceeds maximum size of {} bytes",
                clean, MAX_SNIPPET_BYTES
            ));
        }
        out.insert(clean, content);
    }
    Ok(out)
}

fn decode_profile_tasks(raw: Option<Value>) -> Result<Option<Value>, String> {
    let Some(val) = raw else {
        return Ok(None);
    };
    let unwrapped = match val {
        Value::String(s) => parse_bounded_jsonc(&s, "tasks payload in .code-profile")?,
        Value::Null => return Ok(None),
        other => other,
    };
    if let Some(inner) = unwrapped.get("tasks") {
        match inner {
            Value::String(s) => {
                if s.trim().is_empty() {
                    Ok(None)
                } else {
                    Ok(Some(parse_bounded_jsonc(s, "nested tasks JSON")?))
                }
            }
            Value::Object(_) | Value::Array(_) => Ok(Some(inner.clone())),
            Value::Null => Ok(None),
            _ => Ok(None),
        }
    } else if unwrapped.is_object() {
        Ok(Some(unwrapped))
    } else {
        Ok(None)
    }
}

fn decode_profile_extensions(raw: Option<Value>) -> Result<Vec<ProfileExtensionEntry>, String> {
    let Some(val) = raw else {
        return Ok(Vec::new());
    };
    let unwrapped = match val {
        Value::String(s) => parse_bounded_jsonc(&s, "extensions payload in .code-profile")?,
        other => other,
    };
    let mut entries = Vec::new();
    if let Some(arr) = unwrapped.as_array() {
        for item in arr {
            if let Ok(entry) = serde_json::from_value::<ProfileExtensionEntry>(item.clone()) {
                entries.push(entry);
            } else if let Some(id) = item
                .get("identifier")
                .and_then(|v| v.get("id"))
                .and_then(Value::as_str)
                .or_else(|| item.get("id").and_then(Value::as_str))
            {
                let trimmed = id.trim();
                if trimmed.is_empty() {
                    continue;
                }
                entries.push(ProfileExtensionEntry {
                    id: trimmed.to_string(),
                    version: item
                        .get("version")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    enabled: item.get("disabled").and_then(Value::as_bool) != Some(true),
                });
            }
        }
    }
    Ok(entries)
}

fn decode_global_state(raw: Option<Value>) -> Result<BTreeMap<String, Value>, String> {
    let Some(val) = raw else {
        return Ok(BTreeMap::new());
    };
    let unwrapped = match val {
        Value::String(s) => parse_bounded_jsonc(&s, "globalState payload in .code-profile")?,
        other => other,
    };
    let source = unwrapped
        .get("storage")
        .and_then(Value::as_object)
        .or_else(|| unwrapped.as_object());
    let mut map = BTreeMap::new();
    if let Some(obj) = source {
        for (k, v) in obj {
            map.insert(k.clone(), v.clone());
        }
    }
    Ok(map)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::InMemoryStorageBackend;
    use serde_json::json;

    #[test]
    fn test_profile_lifecycle_preserves_default_keybindings_and_code_profile_roundtrip() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = ConfigurationService::new();
        let kb = KeybindingService::new();

        cfg.update("editor.tabSize", json!(4), ConfigurationTarget::User)
            .unwrap();
        // Default keybinding MUST NEVER be wiped on profile switch!
        kb.load_keybindings_json(r#"[{"key":"ctrl+s","command":"workbench.action.files.save"}]"#)
            .unwrap();
        // User-layer override belongs only to the Default profile.
        kb.load_user_keybindings_json(r#"[{"key":"ctrl+k ctrl+d","command":"user.defaultCmd"}]"#)
            .unwrap();

        let mut mgr = ProfileManager::new(tmp.path());
        mgr.capture_current_into_active(
            &cfg,
            Some(&kb),
            vec![ProfileExtensionEntry {
                id: "esbenp.prettier-vscode".into(),
                version: Some("10.0.0".into()),
                enabled: true,
            }],
            BTreeMap::from([("workbench.sidebar".into(), json!("left"))]),
        );

        let rust_profile = mgr
            .create_profile("Rust Dev", Some("rust".into()), None)
            .unwrap();
        assert_eq!(rust_profile.id, "rust-dev");
        mgr.set_profile_setting(&rust_profile.id, "editor.tabSize", json!(2))
            .unwrap();
        mgr.set_profile_keybindings(
            &rust_profile.id,
            json!([{"key": "ctrl+shift+b", "command": "rust.build"}]),
        )
        .unwrap();
        mgr.set_profile_snippet(
            &rust_profile.id,
            "rust.json",
            r#"{"Print":{"prefix":"pln","body":["println!(\"$1\");"]}}"#.to_string(),
        )
        .unwrap();
        mgr.set_profile_tasks(
            &rust_profile.id,
            Some(json!({"version": "2.0.0", "tasks": [{"label": "cargo test", "type": "shell"}]})),
        )
        .unwrap();
        mgr.update_profile_extensions(
            &rust_profile.id,
            vec![ProfileExtensionEntry {
                id: "rust-lang.rust-analyzer".into(),
                version: Some("0.4.0".into()),
                enabled: true,
            }],
        )
        .unwrap();
        mgr.set_profile_global_state(
            &rust_profile.id,
            BTreeMap::from([("workbench.panel.location".into(), json!("right"))]),
        )
        .unwrap();

        let storage = InMemoryStorageBackend::new();
        let installed = vec![
            ("esbenp.prettier-vscode".to_string(), true),
            ("rust-lang.rust-analyzer".to_string(), false),
        ];
        let mut live_gs = BTreeMap::from([("workbench.sidebar".to_string(), json!("left"))]);

        let outcome = mgr
            .switch_profile_full(
                &rust_profile.id,
                &cfg,
                Some(&kb),
                Some(&installed),
                Some(&mut live_gs),
                Some(&storage),
            )
            .unwrap();
        assert_eq!(mgr.active_profile_id(), "rust-dev");
        assert_eq!(cfg.get::<u64>("editor.tabSize"), Some(2));
        // Built-in default keybinding survived profile switch!
        assert!(kb.lookup_keybinding("workbench.action.files.save").is_some());
        // Outgoing profile user override cleared; incoming profile user override loaded!
        assert!(kb.lookup_keybinding("user.defaultCmd").is_none());
        assert!(kb.lookup_keybinding("rust.build").is_some());
        // Extension delta computed accurately
        assert_eq!(
            outcome.extension_delta.to_enable,
            vec!["rust-lang.rust-analyzer"]
        );
        assert_eq!(
            outcome.extension_delta.to_disable,
            vec!["esbenp.prettier-vscode"]
        );
        // Global state swapped & mirrored to StorageBackend
        assert_eq!(
            live_gs.get("workbench.panel.location"),
            Some(&json!("right"))
        );
        assert!(!live_gs.contains_key("workbench.sidebar"));
        assert_eq!(
            storage
                .memento_get(
                    MementoScope::Global,
                    PROFILE_GLOBAL_STATE_MEMENTO_EXT,
                    "workbench.panel.location"
                )
                .unwrap(),
            Some(json!("right"))
        );

        // Export & inspect VS Code `.code-profile` wire schema
        let exported = mgr.export_code_profile("rust-dev").unwrap();
        let wire_val: Value = serde_json::from_str(&exported).unwrap();
        assert!(wire_val["settings"].is_string());
        assert!(wire_val["keybindings"].is_string());
        assert!(wire_val["snippets"].is_string());
        assert!(wire_val["tasks"].is_string());
        assert!(wire_val["extensions"].is_string());
        assert!(wire_val["globalState"].is_string());

        let imported = mgr
            .import_code_profile(&exported, false, Some(&cfg), Some(&kb))
            .unwrap();
        assert_eq!(imported.id, "rust-dev-2");
        let imp_snap = mgr.snapshot("rust-dev-2").unwrap();
        assert!(imp_snap.snippets.contains_key("rust.json"));
        assert!(imp_snap.tasks.is_some());
        assert_eq!(imp_snap.extensions.len(), 1);
        assert_eq!(imp_snap.extensions[0].id, "rust-lang.rust-analyzer");
        assert_eq!(
            imp_snap.global_state.get("workbench.panel.location"),
            Some(&json!("right"))
        );

        // Per-window and workspace URI associations persist across reload
        mgr.set_window_profile("win-1", "rust-dev").unwrap();
        mgr.bind_workspace_uri_to_profile("rust-dev", "file:///repo/rustcode/")
            .unwrap();
        mgr.save_to_disk().unwrap();

        let mut reloaded = ProfileManager::new(tmp.path());
        reloaded.load_from_disk().unwrap();
        assert_eq!(reloaded.active_profile_id(), "rust-dev");
        assert_eq!(reloaded.profile_id_for_window("win-1"), Some("rust-dev"));
        assert_eq!(
            reloaded
                .profile_for_workspace_uri("file:///repo/rustcode")
                .map(|p| p.id.as_str()),
            Some("rust-dev")
        );

        // User directly edits `<profile>/settings.json` and `<profile>/keybindings.json` on disk:
        // switch_profile MUST reload edited files instead of serving stale cached snapshot!
        let def_dir = tmp.path().join(DEFAULT_PROFILE_ID);
        std::fs::write(
            def_dir.join("settings.json"),
            r#"{ // edited externally
                "editor.tabSize": 8
            }"#,
        )
        .unwrap();
        std::fs::write(
            def_dir.join("keybindings.json"),
            r#"[{"key": "ctrl+alt+e", "command": "user.externalEdit"}]"#,
        )
        .unwrap();
        let sw_back = reloaded
            .switch_profile_full(DEFAULT_PROFILE_ID, &cfg, Some(&kb), None, None, None)
            .unwrap();
        assert!(sw_back.reloaded_from_disk);
        assert_eq!(cfg.get::<u64>("editor.tabSize"), Some(8));
        assert!(kb.lookup_keybinding("user.externalEdit").is_some());
        assert!(kb.lookup_keybinding("workbench.action.files.save").is_some());

        // Security checks: default deletion, profile ID traversal, snippet traversal, deep nesting
        assert!(reloaded.delete_profile(DEFAULT_PROFILE_ID).is_err());
        assert!(reloaded.delete_profile("../escape").is_err());
        assert!(ProfileManager::validate_profile_id("bad/id").is_err());
        assert!(reloaded
            .set_profile_snippet("rust-dev", "../evil.json", "{}".into())
            .is_err());
        assert!(reloaded
            .set_profile_snippet("rust-dev", "sub/evil.json", "{}".into())
            .is_err());
        assert!(reloaded
            .set_profile_snippet("rust-dev", "evil.exe", "{}".into())
            .is_err());

        let evil_profile = json!({
            "name": "Evil",
            "snippets": { "snippets": { "../escape.json": "{}" } }
        })
        .to_string();
        assert!(reloaded
            .import_code_profile(&evil_profile, false, None, None)
            .is_err());

        let deep = format!(
            "{{\"name\":\"Deep\",\"settings\":{}{}}}",
            "[".repeat(MAX_CODE_PROFILE_JSON_DEPTH + 4),
            "]".repeat(MAX_CODE_PROFILE_JSON_DEPTH + 4)
        );
        assert!(reloaded.import_code_profile(&deep, false, None, None).is_err());

        // Delete imported profile cleans up cleanly
        reloaded.delete_profile("rust-dev-2").unwrap();
        assert!(reloaded.get_profile("rust-dev-2").is_none());
    }
}
