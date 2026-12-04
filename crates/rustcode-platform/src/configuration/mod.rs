//! Settings and configuration management mirroring VS Code's `IConfigurationService`.

pub mod jsonc_edit;

use parking_lot::RwLock;
use rustcode_base::event::Emitter;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

#[derive(Debug, Clone)]
pub struct ConfigurationChangeEvent {
    pub affected_keys: Vec<String>,
    pub affected_folders: Vec<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigurationTarget {
    User,
    Workspace,
    WorkspaceFolder(PathBuf),
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ConfigurationInspection {
    pub key: String,
    #[serde(rename = "defaultValue", skip_serializing_if = "Option::is_none")]
    pub default_value: Option<Value>,
    #[serde(rename = "globalValue", skip_serializing_if = "Option::is_none")]
    pub global_value: Option<Value>,
    #[serde(rename = "workspaceValue", skip_serializing_if = "Option::is_none")]
    pub workspace_value: Option<Value>,
    #[serde(rename = "workspaceFolderValue", skip_serializing_if = "Option::is_none")]
    pub workspace_folder_value: Option<Value>,
}

#[derive(Clone)]
pub struct ConfigurationService {
    defaults: Arc<RwLock<Value>>,
    extension_defaults: Arc<RwLock<Value>>,
    user: Arc<RwLock<Value>>,
    workspace: Arc<RwLock<Value>>,
    folders: Arc<RwLock<HashMap<PathBuf, Value>>>,
    merged: Arc<RwLock<Value>>,
    workspace_trusted: Arc<AtomicBool>,
    restricted_settings: Arc<RwLock<HashSet<String>>>,
    revision: Arc<AtomicU64>,
    pub on_did_change: Emitter<ConfigurationChangeEvent>,
}

impl Default for ConfigurationService {
    fn default() -> Self {
        Self::new()
    }
}

impl ConfigurationService {
    pub fn new() -> Self {
        let defaults = json!({
            "remote": {
                "autoForwardPorts": true
            },
            "explorer": {
                "compactFolders": true,
                "fileNesting": {
                    "enabled": false,
                    "patterns": {
                        "*.ts": "${capture}.js",
                        "*.js": "${capture}.js.map, ${capture}.min.js, ${capture}.d.ts",
                        "*.jsx": "${capture}.js",
                        "*.tsx": "${capture}.ts",
                        "tsconfig.json": "tsconfig.*.json",
                        "package.json": "package-lock.json, yarn.lock, pnpm-lock.yaml"
                    }
                }
            },
            "editor": {
                "fontFamily": crate::render::default_monospace_font_family(),
                "smoothScrolling": false,
                "fontSize": 14,
                "lineHeight": 0,
                "fontWeight": "normal",
                "letterSpacing": 0,
                "fontLigatures": false,
                "tabSize": 4,
                "insertSpaces": true,
                "wordWrap": "off",
                "wordWrapColumn": 80,
                "minimap": {
                    "enabled": true
                },
                "lineNumbers": "on",
                "formatOnSave": false,
                "formatOnPaste": false,
                "autoSave": "off",
                "cursorStyle": "line",
                "cursorBlinking": "blink",
                "renderWhitespace": "selection",
                "stickyScroll": {
                    "enabled": true,
                    "maxLineCount": 5
                },
                "bracketPairColorization": {
                    "enabled": true
                },
                "guides": {
                    "bracketPairs": true
                },
                "accessibilitySupport": "auto"
            },
            "workbench": {
                "colorTheme": "Default Dark Modern",
                "preferredHighContrastColorTheme": "Default High Contrast",
                "preferredHighContrastLightColorTheme": "Default High Contrast Light",
                "preferredDarkColorTheme": "Default Dark Modern",
                "preferredLightColorTheme": "Default Light Modern",
                "iconTheme": "vs-seti",
                "startupEditor": "welcomePage",
                "editor": {
                    "enablePreview": true
                },
                "productIconTheme": "Default",
                "sideBar": {
                    "location": "left"
                }
            },
            "files": {
                "autoSave": "off",
                "hotExit": "onExit",
                "encoding": "utf8",
                "eol": "auto",
                "exclude": {
                    "**/.git": true,
                    "**/node_modules": true,
                    "**/target": true
                }
            },
            "update": {
                "mode": "default",
                "channel": "stable",
                "feedUrl": "https://github.com/revelino01/vscode-in-rust/releases/latest/download"
            },
            "security": {
                "workspace": {
                    "trust": {
                        "enabled": true,
                        "startupPrompt": "once",
                        "untrustedFiles": "prompt",
                        "emptyWindow": true
                    }
                }
            },
            "terminal": {
                "integrated": {
                    "fontFamily": "",
                    "fontSize": 14,
                    "fontWeight": "normal",
                    "lineHeight": 0,
                    "letterSpacing": 0,
                    "shell": {
                        "linux": "/bin/bash",
                        "windows": "cmd.exe"
                    }
                }
            },
            "git": {
                "enableSmartCommit": false,
                "blame": {
                    "editorDecoration": {
                        "enabled": false
                    },
                    "statusBarItem": {
                        "enabled": true
                    }
                }
            },
            "extensions": {
                "autoUpdate": "true",
                "autoCheckUpdates": true
            },
            "window": {
                "titleBarStyle": "custom",
                "title": "${activeEditorShort}${separator}${rootName}",
                "titleSeparator": " - ",
                "restoreWindows": "all",
                "zoomLevel": 0,
                "autoDetectHighContrast": true,
                "autoDetectColorScheme": false
            },
            "breadcrumbs": {
                "enabled": true
            },
            "search": {
                "exclude": {
                    "**/node_modules": true,
                    "**/target": true
                }
            }
        });

        let s = Self {
            defaults: Arc::new(RwLock::new(defaults.clone())),
            extension_defaults: Arc::new(RwLock::new(json!({}))),
            user: Arc::new(RwLock::new(json!({}))),
            workspace: Arc::new(RwLock::new(json!({}))),
            folders: Arc::new(RwLock::new(HashMap::new())),
            merged: Arc::new(RwLock::new(defaults)),
            workspace_trusted: Arc::new(AtomicBool::new(true)),
            restricted_settings: Arc::new(RwLock::new(HashSet::new())),
            revision: Arc::new(AtomicU64::new(0)),
            on_did_change: Emitter::new(),
        };
        s.recompute();
        s
    }

    /// Replace extension-contributed defaults (layered between built-in defaults and user
    /// settings: `defaults <- extension_defaults <- user <- workspace`) and recompute.
    pub fn set_extension_defaults(
        &self,
        property_defaults: &HashMap<String, Value>,
        config_defaults: &Map<String, Value>,
    ) {
        let mut next = json!({});
        apply_extension_defaults_into(&mut next, property_defaults, config_defaults);
        *self.extension_defaults.write() = next;
        self.recompute();
    }

    /// Merge additional extension-contributed defaults into `extension_defaults`
    /// (`defaults <- extension_defaults <- user <- workspace`) and recompute.
    pub fn register_extension_defaults(
        &self,
        property_defaults: &HashMap<String, Value>,
        config_defaults: &Map<String, Value>,
    ) {
        {
            let mut guard = self.extension_defaults.write();
            apply_extension_defaults_into(&mut guard, property_defaults, config_defaults);
        }
        self.recompute();
    }

    /// Monotonic revision counter bumped whenever configuration layers change.
    pub fn revision(&self) -> u64 {
        self.revision.load(Ordering::SeqCst)
    }

    /// Return whether workspace- and folder-scoped restricted settings are allowed.
    pub fn is_workspace_trusted(&self) -> bool {
        self.workspace_trusted.load(Ordering::SeqCst)
    }

    /// Update whether the current workspace is trusted. When set to `false` (Restricted Mode),
    /// workspace/folder overrides for restricted settings are filtered out and `on_did_change`
    /// is fired if the trust state changed.
    pub fn set_workspace_trusted(&self, trusted: bool) {
        let prev = self.workspace_trusted.swap(trusted, Ordering::SeqCst);
        if prev != trusted {
            self.recompute();
        }
    }

    /// Register additional setting keys declared `"restricted": true` (for example by extensions).
    pub fn add_restricted_settings<I>(&self, keys: I)
    where
        I: IntoIterator<Item = String>,
    {
        let mut changed = false;
        {
            let mut guard = self.restricted_settings.write();
            for key in keys {
                let trimmed = key.trim();
                if !trimmed.is_empty()
                    && !trimmed.eq_ignore_ascii_case("files.associations")
                    && guard.insert(trimmed.to_string())
                {
                    changed = true;
                }
            }
        }
        if changed && !self.is_workspace_trusted() {
            self.recompute();
        }
    }

    /// Replace dynamic extension-contributed restricted setting keys.
    pub fn set_restricted_settings<I>(&self, keys: I)
    where
        I: IntoIterator<Item = String>,
    {
        let next: HashSet<String> = keys
            .into_iter()
            .map(|k| k.trim().to_string())
            .filter(|k| !k.is_empty() && !k.eq_ignore_ascii_case("files.associations"))
            .collect();
        let changed = {
            let mut guard = self.restricted_settings.write();
            if *guard == next {
                false
            } else {
                *guard = next;
                true
            }
        };
        if changed && !self.is_workspace_trusted() {
            self.recompute();
        }
    }

    /// Return `true` if `key` is restricted in Restricted Mode.
    pub fn is_setting_restricted(&self, key: &str) -> bool {
        let extra = self.restricted_settings.read();
        is_restricted_setting_key(key, &extra)
    }

    /// Load user settings from JSON or JSONC string.
    pub fn load_user_settings(&self, content: &str) -> Result<(), String> {
        let stripped = strip_json_comments(content);
        let val: Value = serde_json::from_str(&stripped).map_err(|e| e.to_string())?;
        if !val.is_object() {
            return Err("User settings root must be a JSON object".to_string());
        }
        *self.user.write() = val;
        self.recompute();
        Ok(())
    }

    /// Load user settings from a `settings.json` file on disk (JSONC-tolerant).
    /// Returns `Ok(false)` when the file does not exist, `Ok(true)` when loaded,
    /// and `Err(...)` on I/O or parse errors.
    pub fn load_user_settings_from_disk(&self, path: &Path) -> Result<bool, String> {
        match std::fs::read_to_string(path) {
            Ok(content) => {
                self.load_user_settings(&content)?;
                Ok(true)
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(err) => Err(format!(
                "Failed to read user settings '{}': {}",
                path.display(),
                err
            )),
        }
    }

    /// Persist a single setting update (`Some(value)`) or removal (`None`) into a JSONC
    /// `settings.json` file on disk while preserving all existing comments and formatting.
    pub fn save_setting_to_disk(
        &self,
        path: &Path,
        key: &str,
        value: Option<&Value>,
    ) -> Result<(), String> {
        self.save_settings_batch_to_disk(path, &[(key.to_string(), value.cloned())])
    }

    /// Persist a batch of setting updates (`Some(value)`) and removals (`None`) into a JSONC
    /// `settings.json` file on disk while preserving all existing comments and formatting.
    pub fn save_settings_batch_to_disk(
        &self,
        path: &Path,
        updates: &[(String, Option<Value>)],
    ) -> Result<(), String> {
        if updates.is_empty() {
            return Ok(());
        }
        let existing = match std::fs::read_to_string(path) {
            Ok(content) => content,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(err) => {
                return Err(format!(
                    "Failed to read settings '{}': {}",
                    path.display(),
                    err
                ));
            }
        };

        // If the file doesn't exist and all updates are removals, nothing to write.
        if existing.trim().is_empty() && updates.iter().all(|(_, v)| v.is_none()) {
            return Ok(());
        }

        let mut text = existing;
        let eol = jsonc_edit::FormattingOptions::detect(&text).eol;
        for (key, value) in updates {
            text = apply_jsonc_setting_edit(&text, key, value.as_ref())?;
        }
        if !text.is_empty() && !text.ends_with('\n') && !text.ends_with('\r') {
            text.push_str(&eol);
        }

        atomic_write_text(path, &text)
    }

    /// Persist the current user settings layer to disk, preserving existing JSONC comments
    /// and formatting when `path` already exists.
    pub fn save_user_settings_to_disk(&self, path: &Path) -> Result<(), String> {
        let snapshot = self.user.read().clone();

        if let Ok(existing) = std::fs::read_to_string(path) {
            if !existing.trim().is_empty() {
                let stripped = strip_json_comments(&existing);
                if let Ok(Value::Object(existing_obj)) = serde_json::from_str::<Value>(&stripped) {
                    if let Value::Object(desired_obj) = &snapshot {
                        let mut existing_flat = std::collections::BTreeMap::new();
                        flatten_settings_map(&existing_obj, "", &mut existing_flat);
                        let mut desired_flat = std::collections::BTreeMap::new();
                        flatten_settings_map(desired_obj, "", &mut desired_flat);

                        let mut text = existing;
                        let eol = jsonc_edit::FormattingOptions::detect(&text).eol;
                        for key in existing_flat.keys() {
                            if !desired_flat.contains_key(key) {
                                text = apply_jsonc_setting_edit(&text, key, None)?;
                            }
                        }
                        for (key, val) in &desired_flat {
                            if existing_flat.get(key) != Some(val) {
                                text = apply_jsonc_setting_edit(&text, key, Some(val))?;
                            }
                        }
                        if !text.is_empty() && !text.ends_with('\n') && !text.ends_with('\r') {
                            text.push_str(&eol);
                        }
                        return atomic_write_text(path, &text);
                    }
                }
            }
        }

        let mut serialized = serde_json::to_string_pretty(&snapshot).map_err(|e| e.to_string())?;
        serialized.push('\n');
        atomic_write_text(path, &serialized)
    }

    /// Load workspace settings from JSON or JSONC string.
    pub fn load_workspace_settings(&self, content: &str) -> Result<(), String> {
        let stripped = strip_json_comments(content);
        let val: Value = serde_json::from_str(&stripped).map_err(|e| e.to_string())?;
        if !val.is_object() {
            return Err("Workspace settings root must be a JSON object".to_string());
        }
        *self.workspace.write() = val;
        self.recompute();
        Ok(())
    }

    /// Load workspace settings from disk (JSONC-tolerant).
    /// Accepts either a workspace root directory (resolving `<root>/.vscode/settings.json`)
    /// or a direct path to `settings.json`. Returns `Ok(false)` when absent.
    pub fn load_workspace_settings_from_disk(&self, path: &Path) -> Result<bool, String> {
        let settings_path = if path.is_dir() {
            path.join(".vscode").join("settings.json")
        } else {
            path.to_path_buf()
        };

        match std::fs::read_to_string(&settings_path) {
            Ok(content) => {
                self.load_workspace_settings(&content)?;
                Ok(true)
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(err) => Err(format!(
                "Failed to read workspace settings '{}': {}",
                settings_path.display(),
                err
            )),
        }
    }

    /// Load folder-specific settings from JSON or JSONC string for a workspace folder.
    pub fn load_folder_settings(&self, folder: &Path, content: &str) -> Result<(), String> {
        let stripped = strip_json_comments(content);
        let val: Value = serde_json::from_str(&stripped).map_err(|e| e.to_string())?;
        if !val.is_object() {
            return Err("Folder settings root must be a JSON object".to_string());
        }
        let mut normalized = json!({});
        merge_json_values(&mut normalized, &val);
        let key = {
            let mut folders_guard = self.folders.write();
            let key = resolve_existing_folder_key(&folders_guard, folder);
            folders_guard.insert(key.clone(), normalized);
            key
        };
        self.on_did_change.fire(ConfigurationChangeEvent {
            affected_keys: vec!["*".to_string()],
            affected_folders: vec![key],
        });
        Ok(())
    }

    /// Remove folder-specific settings for a workspace folder.
    pub fn remove_folder_settings(&self, folder: &Path) {
        let removed_key = {
            let mut folders_guard = self.folders.write();
            let key = resolve_existing_folder_key(&folders_guard, folder);
            if folders_guard.remove(&key).is_some() {
                Some(key)
            } else {
                None
            }
        };
        if let Some(key) = removed_key {
            self.on_did_change.fire(ConfigurationChangeEvent {
                affected_keys: vec!["*".to_string()],
                affected_folders: vec![key],
            });
        }
    }

    /// Query a setting by dot-separated path (e.g. "editor.fontSize"), scoped to a resource path.
    /// Follows hierarchical fallback: folder (longest prefix) <- workspace <- user <- defaults.
    pub fn get_for_resource<T: DeserializeOwned>(
        &self,
        path: &str,
        resource: Option<&Path>,
    ) -> Option<T> {
        let val = self.get_value_for_resource(path, resource)?;
        serde_json::from_value(val).ok()
    }

    /// Query raw Value at dot-separated path, scoped to a resource path.
    pub fn get_value_for_resource(&self, path: &str, resource: Option<&Path>) -> Option<Value> {
        let trusted = self.is_workspace_trusted();
        let extra = self.restricted_settings.read();
        if let Some(res) = resource {
            let folders_guard = self.folders.read();
            let mut matching: Vec<(&PathBuf, &Value)> = folders_guard
                .iter()
                .filter(|(folder_path, _)| crate::fs::path_starts_with(res, folder_path))
                .collect();
            // Sort in descending order of path length (deepest prefix first)
            matching.sort_by_key(|(folder_path, _)| std::cmp::Reverse(folder_path.as_os_str().len()));

            for (_, folder_val) in matching {
                let filtered = filter_workspace_layer(folder_val, trusted, &extra);
                if let Some(val) = lookup_in_layer(&filtered, path) {
                    return Some(val);
                }
            }
        }
        drop(extra);

        self.get_value(path)
    }

    /// Query a setting by dot-separated path (e.g. "editor.fontSize").
    pub fn get<T: DeserializeOwned>(&self, path: &str) -> Option<T> {
        self.get_for_resource(path, None)
    }

    /// Query raw Value at dot-separated path.
    pub fn get_value(&self, path: &str) -> Option<Value> {
        let guard = self.merged.read();
        let mut cur = &*guard;

        for part in path.split('.') {
            cur = cur.get(part)?;
        }

        Some(cur.clone())
    }

    /// Return the complete merged configuration tree (defaults <- user <- workspace).
    pub fn get_all(&self) -> Value {
        self.merged.read().clone()
    }

    /// Return a snapshot of all folder-specific settings overrides (filtered when untrusted).
    pub fn folder_settings_snapshot(&self) -> Vec<(PathBuf, Value)> {
        let trusted = self.is_workspace_trusted();
        let extra = self.restricted_settings.read();
        self.folders
            .read()
            .iter()
            .map(|(k, v)| (k.clone(), filter_workspace_layer(v, trusted, &extra)))
            .collect()
    }

    /// Return the merged configuration tree with any matching workspace folder overrides applied.
    pub fn get_merged_for_resource(&self, resource: Option<&Path>) -> Value {
        let mut merged = self.merged.read().clone();
        if let Some(res) = resource {
            let trusted = self.is_workspace_trusted();
            let extra = self.restricted_settings.read();
            let folders_guard = self.folders.read();
            let mut matching: Vec<(&PathBuf, &Value)> = folders_guard
                .iter()
                .filter(|(folder_path, _)| crate::fs::path_starts_with(res, folder_path))
                .collect();
            // Sort ascending by folder path length so deeper folders override shallower ones.
            matching.sort_by_key(|(folder_path, _)| folder_path.as_os_str().len());
            for (_, folder_val) in matching {
                let filtered = filter_workspace_layer(folder_val, trusted, &extra);
                merge_json_values(&mut merged, &filtered);
            }
        }
        merged
    }

    /// Return a cloned snapshot of the User configuration layer JSON object.
    pub fn user_layer(&self) -> Value {
        self.user.read().clone()
    }

    /// Inspect a configuration key across defaults, user, workspace, and workspace folder layers.
    pub fn inspect(&self, path: &str, resource: Option<&Path>) -> ConfigurationInspection {
        let default_value = {
            let mut effective_defaults = self.defaults.read().clone();
            let ext_defs = self.extension_defaults.read();
            if ext_defs.as_object().is_some_and(|m| !m.is_empty()) {
                merge_json_values(&mut effective_defaults, &ext_defs);
            }
            lookup_in_layer(&effective_defaults, path)
        };
        let global_value = lookup_in_layer(&self.user.read(), path);
        let workspace_value = lookup_in_layer(&self.workspace.read(), path);
        let workspace_folder_value = resource.and_then(|res| {
            let folders_guard = self.folders.read();
            let mut matching: Vec<(&PathBuf, &Value)> = folders_guard
                .iter()
                .filter(|(folder_path, _)| crate::fs::path_starts_with(res, folder_path))
                .collect();
            matching.sort_by_key(|(folder_path, _)| std::cmp::Reverse(folder_path.as_os_str().len()));
            for (_, folder_val) in matching {
                if let Some(val) = lookup_in_layer(folder_val, path) {
                    return Some(val);
                }
            }
            None
        });

        ConfigurationInspection {
            key: path.to_string(),
            default_value,
            global_value,
            workspace_value,
            workspace_folder_value,
        }
    }

    /// Update a setting at `path` for the specified `ConfigurationTarget`.
    pub fn update(
        &self,
        path: &str,
        value: Value,
        target: ConfigurationTarget,
    ) -> Result<(), String> {
        if path.is_empty() || path.split('.').any(str::is_empty) {
            return Err(format!("Invalid configuration key path: '{}'", path));
        }

        match target {
            ConfigurationTarget::User => {
                {
                    let mut guard = self.user.write();
                    let map = guard
                        .as_object_mut()
                        .ok_or_else(|| "User configuration is not a JSON object".to_string())?;
                    remove_nested_value(map, path);
                    set_nested_value(map, path, value);
                }
                self.recompute_with_keys(vec![path.to_string()]);
            }
            ConfigurationTarget::Workspace => {
                {
                    let mut guard = self.workspace.write();
                    let map = guard.as_object_mut().ok_or_else(|| {
                        "Workspace configuration is not a JSON object".to_string()
                    })?;
                    remove_nested_value(map, path);
                    set_nested_value(map, path, value);
                }
                self.recompute_with_keys(vec![path.to_string()]);
            }
            ConfigurationTarget::WorkspaceFolder(folder) => {
                let key = {
                    let mut folders_guard = self.folders.write();
                    let key = resolve_existing_folder_key(&folders_guard, &folder);
                    let entry = folders_guard.entry(key.clone()).or_insert_with(|| json!({}));
                    let map = entry
                        .as_object_mut()
                        .ok_or_else(|| "Folder configuration is not a JSON object".to_string())?;
                    remove_nested_value(map, path);
                    set_nested_value(map, path, value);
                    key
                };
                self.revision.fetch_add(1, Ordering::SeqCst);
                self.on_did_change.fire(ConfigurationChangeEvent {
                    affected_keys: vec![path.to_string()],
                    affected_folders: vec![key],
                });
            }
        }

        Ok(())
    }

    /// Reset (remove) a setting at `path` from the specified `ConfigurationTarget`.
    pub fn reset(&self, path: &str, target: ConfigurationTarget) {
        if path.is_empty() || path.split('.').any(str::is_empty) {
            return;
        }

        match target {
            ConfigurationTarget::User => {
                let removed = {
                    let mut guard = self.user.write();
                    guard
                        .as_object_mut()
                        .is_some_and(|map| remove_nested_value(map, path))
                };
                if removed {
                    self.recompute_with_keys(vec![path.to_string()]);
                }
            }
            ConfigurationTarget::Workspace => {
                let removed = {
                    let mut guard = self.workspace.write();
                    guard
                        .as_object_mut()
                        .is_some_and(|map| remove_nested_value(map, path))
                };
                if removed {
                    self.recompute_with_keys(vec![path.to_string()]);
                }
            }
            ConfigurationTarget::WorkspaceFolder(folder) => {
                let removed_key = {
                    let mut folders_guard = self.folders.write();
                    let key = resolve_existing_folder_key(&folders_guard, &folder);
                    let mut was_removed = false;
                    let mut should_remove_folder = false;
                    if let Some(Value::Object(map)) = folders_guard.get_mut(&key) {
                        was_removed = remove_nested_value(map, path);
                        should_remove_folder = map.is_empty();
                    }
                    if should_remove_folder {
                        folders_guard.remove(&key);
                    }
                    if was_removed {
                        Some(key)
                    } else {
                        None
                    }
                };
                if let Some(key) = removed_key {
                    self.revision.fetch_add(1, Ordering::SeqCst);
                    self.on_did_change.fire(ConfigurationChangeEvent {
                        affected_keys: vec![path.to_string()],
                        affected_folders: vec![key],
                    });
                }
            }
        }
    }

    /// Recompute merged view: defaults <- extension_defaults <- user <- workspace.
    fn recompute(&self) {
        self.recompute_with_keys(vec!["*".to_string()]);
    }

    fn recompute_with_keys(&self, affected_keys: Vec<String>) {
        let defs = self.defaults.read().clone();
        let ext_defs = self.extension_defaults.read().clone();
        let user = self.user.read().clone();
        let raw_ws = self.workspace.read().clone();
        let trusted = self.is_workspace_trusted();
        let extra = self.restricted_settings.read();
        let ws = filter_workspace_layer(&raw_ws, trusted, &extra);
        drop(extra);

        let mut merged = defs;
        merge_json_values(&mut merged, &ext_defs);
        merge_json_values(&mut merged, &user);
        merge_json_values(&mut merged, &ws);

        *self.merged.write() = merged;
        self.revision.fetch_add(1, Ordering::SeqCst);
        self.on_did_change.fire(ConfigurationChangeEvent {
            affected_keys,
            affected_folders: Vec::new(),
        });
    }
}

fn is_application_only_setting(key: &str) -> bool {
    // Application-scoped like in VS Code: a workspace cannot change trust or update behaviour.
    key == "security.workspace.trust"
        || key.starts_with("security.workspace.trust.")
        || key == "update"
        || key.starts_with("update.")
}

fn is_restricted_setting_key(key: &str, extra_restricted: &HashSet<String>) -> bool {
    if key.eq_ignore_ascii_case("files.associations") || key.starts_with("files.associations.") {
        return false;
    }
    if key.starts_with("terminal.integrated.shell")
        || key == "terminal.integrated.profiles"
        || key.starts_with("terminal.integrated.profiles.")
        || key == "terminal.integrated.env"
        || key.starts_with("terminal.integrated.env.")
        || key == "git.path"
        || key.starts_with("npm.")
        || key.ends_with(".executablePath")
        || key.ends_with(".serverPath")
        || key == "rust-analyzer.server.path"
        || key == "python.defaultInterpreterPath"
        || key == "debug.javascript"
        || key.starts_with("debug.javascript.")
    {
        return true;
    }
    extra_restricted.contains(key)
}

fn filter_workspace_object(
    obj: &Map<String, Value>,
    prefix: &str,
    trusted: bool,
    extra_restricted: &HashSet<String>,
) -> Map<String, Value> {
    let mut out = Map::new();
    for (k, v) in obj {
        let full_key = if prefix.is_empty() {
            k.clone()
        } else {
            format!("{}.{}", prefix, k)
        };
        if is_application_only_setting(&full_key) {
            continue;
        }
        if !trusted && is_restricted_setting_key(&full_key, extra_restricted) {
            continue;
        }
        match v {
            Value::Object(child) => {
                let filtered = filter_workspace_object(child, &full_key, trusted, extra_restricted);
                if !filtered.is_empty() {
                    out.insert(k.clone(), Value::Object(filtered));
                }
            }
            other => {
                out.insert(k.clone(), other.clone());
            }
        }
    }
    out
}

fn filter_workspace_layer(
    val: &Value,
    trusted: bool,
    extra_restricted: &HashSet<String>,
) -> Value {
    match val {
        Value::Object(map) => {
            Value::Object(filter_workspace_object(map, "", trusted, extra_restricted))
        }
        other => other.clone(),
    }
}

fn resolve_existing_folder_key(map: &HashMap<PathBuf, Value>, folder: &Path) -> PathBuf {
    map.keys()
        .find(|existing| crate::fs::paths_equivalent(existing, folder))
        .cloned()
        .unwrap_or_else(|| folder.to_path_buf())
}

fn lookup_in_layer(root: &Value, path: &str) -> Option<Value> {
    if path.is_empty() {
        return None;
    }
    let parts: Vec<&str> = path.split('.').collect();
    lookup_in_layer_parts(root, &parts)
}

fn lookup_in_layer_parts(cur: &Value, parts: &[&str]) -> Option<Value> {
    if parts.is_empty() {
        return Some(cur.clone());
    }
    for i in (1..=parts.len()).rev() {
        let key = if i == 1 {
            parts[0].to_string()
        } else {
            parts[..i].join(".")
        };
        if let Some(next) = cur.get(&key) {
            if let Some(found) = lookup_in_layer_parts(next, &parts[i..]) {
                return Some(found);
            }
        }
    }
    None
}

fn is_leaf_object_setting(path: &str) -> bool {
    matches!(
        path,
        "files.exclude"
            | "search.exclude"
            | "workbench.colorCustomizations"
            | "editor.tokenColorCustomizations"
            | "editor.semanticTokenColorCustomizations"
            | "explorer.fileNesting.patterns"
    )
        || path.ends_with(".files.exclude")
        || path.ends_with(".search.exclude")
        || (path.starts_with('[') && path.ends_with(']'))
}

fn flatten_settings_map(
    obj: &Map<String, Value>,
    prefix: &str,
    out: &mut std::collections::BTreeMap<String, Value>,
) {
    for (k, v) in obj {
        let full = if prefix.is_empty() {
            k.clone()
        } else {
            format!("{prefix}.{k}")
        };
        match v {
            Value::Object(child) if !is_leaf_object_setting(&full) && !child.is_empty() => {
                flatten_settings_map(child, &full, out);
            }
            other => {
                out.insert(full, other.clone());
            }
        }
    }
}

fn is_dotted_setting_key(k: &str) -> bool {
    !(k.starts_with('[') && k.ends_with(']'))
        && k.contains('.')
        && !k.contains('*')
        && !k.contains('/')
        && !k.split('.').any(str::is_empty)
}

fn apply_extension_defaults_into(
    target: &mut Value,
    property_defaults: &HashMap<String, Value>,
    config_defaults: &Map<String, Value>,
) {
    if !target.is_object() {
        *target = Value::Object(Map::new());
    }
    let Value::Object(target_map) = target else {
        unreachable!();
    };

    let mut prop_entries: Vec<(&String, &Value)> = property_defaults.iter().collect();
    prop_entries.sort_by_key(|(a, _)| *a);
    for (key, val) in prop_entries {
        let trimmed = key.trim();
        if trimmed.is_empty() {
            continue;
        }
        if is_dotted_setting_key(trimmed) {
            merge_nested_value(target_map, trimmed, val, trimmed);
        } else {
            let slot = target_map.entry(trimmed.to_string()).or_insert(Value::Null);
            merge_json_values_at(slot, val, trimmed);
        }
    }

    for (key, val) in config_defaults {
        let trimmed = key.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            if let Value::Object(incoming_lang_map) = val {
                let entry = target_map
                    .entry(trimmed.to_string())
                    .or_insert_with(|| Value::Object(Map::new()));
                if let Value::Object(existing_lang_map) = entry {
                    for (lk, lv) in incoming_lang_map {
                        existing_lang_map.insert(lk.clone(), lv.clone());
                    }
                } else {
                    *entry = val.clone();
                }
            } else {
                target_map.insert(trimmed.to_string(), val.clone());
            }
        } else if is_dotted_setting_key(trimmed) {
            merge_nested_value(target_map, trimmed, val, trimmed);
        } else {
            let slot = target_map.entry(trimmed.to_string()).or_insert(Value::Null);
            merge_json_values_at(slot, val, trimmed);
        }
    }
}

/// Recursively merge `src` into `target`.
fn merge_json_values(target: &mut Value, src: &Value) {
    merge_json_values_at(target, src, "");
}

fn merge_json_values_at(target: &mut Value, src: &Value, current_path: &str) {
    if current_path.starts_with('[') && current_path.ends_with(']') {
        if let (Value::Object(target_map), Value::Object(src_map)) = (&mut *target, src) {
            for (k, v) in src_map {
                target_map.insert(k.clone(), v.clone());
            }
            return;
        }
        *target = src.clone();
        return;
    }

    if is_leaf_object_setting(current_path) {
        *target = src.clone();
        return;
    }

    match src {
        Value::Object(src_map) => {
            if !target.is_object() {
                *target = Value::Object(serde_json::Map::new());
            }
            let Value::Object(target_map) = target else {
                unreachable!();
            };

            for (k, v) in src_map {
                let full_path = if current_path.is_empty() {
                    k.clone()
                } else {
                    format!("{}.{}", current_path, k)
                };
                if is_dotted_setting_key(k) {
                    merge_nested_value(target_map, k, v, &full_path);
                } else {
                    let slot = target_map.entry(k.clone()).or_insert(Value::Null);
                    merge_json_values_at(slot, v, &full_path);
                }
            }
        }
        src_val => {
            *target = src_val.clone();
        }
    }
}

fn merge_nested_value(
    target_map: &mut serde_json::Map<String, Value>,
    rel_path: &str,
    value: &Value,
    full_path: &str,
) {
    let parts: Vec<&str> = rel_path.split('.').collect();
    if parts.is_empty() {
        return;
    }

    let mut cur: &mut serde_json::Map<String, Value> = target_map;
    for &key in parts.iter().take(parts.len().saturating_sub(1)) {
        if !cur.contains_key(key) || !cur[key].is_object() {
            cur.insert(key.to_string(), Value::Object(serde_json::Map::new()));
        }
        cur = match cur.get_mut(key) {
            Some(Value::Object(map)) => map,
            _ => unreachable!(),
        };
    }

    if let Some(&last_key) = parts.last() {
        let slot = cur.entry(last_key.to_string()).or_insert(Value::Null);
        merge_json_values_at(slot, value, full_path);
    }
}

fn remove_nested_value(target_map: &mut serde_json::Map<String, Value>, path: &str) -> bool {
    let mut removed = target_map.remove(path).is_some();

    let split_positions: Vec<usize> = path
        .char_indices()
        .filter_map(|(idx, ch)| if ch == '.' { Some(idx) } else { None })
        .collect();

    for idx in split_positions {
        let head = &path[..idx];
        let tail = &path[idx + 1..];
        let mut should_remove_head = false;
        if let Some(Value::Object(sub_map)) = target_map.get_mut(head) {
            if remove_nested_value(sub_map, tail) {
                removed = true;
            }
            if sub_map.is_empty() {
                should_remove_head = true;
            }
        }
        if should_remove_head {
            target_map.remove(head);
        }
    }

    removed
}

fn set_nested_value(target_map: &mut serde_json::Map<String, Value>, path: &str, value: Value) {
    let parts: Vec<&str> = path.split('.').collect();
    if parts.is_empty() {
        return;
    }

    let mut cur: &mut serde_json::Map<String, Value> = target_map;
    for &key in parts.iter().take(parts.len().saturating_sub(1)) {
        if !cur.contains_key(key) || !cur[key].is_object() {
            cur.insert(key.to_string(), Value::Object(serde_json::Map::new()));
        }
        cur = match cur.get_mut(key) {
            Some(Value::Object(map)) => map,
            _ => unreachable!(),
        };
    }

    if let Some(&last_key) = parts.last() {
        cur.insert(last_key.to_string(), value);
    }
}

/// Locate the byte offset of the root JSON object's opening `{` (skipping UTF-8 BOM,
/// whitespace, and any file-level `//` or `/* */` comments preceding `{`).
fn find_root_open_brace(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut pos = if text.starts_with('\u{FEFF}') {
        '\u{FEFF}'.len_utf8()
    } else {
        0
    };

    while pos < len {
        let b = bytes[pos];
        if b.is_ascii_whitespace() {
            pos += 1;
        } else if b == b'/' && bytes.get(pos + 1) == Some(&b'/') {
            pos += 2;
            while pos < len && bytes[pos] != b'\n' && bytes[pos] != b'\r' {
                pos += 1;
            }
        } else if b == b'/' && bytes.get(pos + 1) == Some(&b'*') {
            pos += 2;
            let mut closed = false;
            while pos + 1 < len {
                if bytes[pos] == b'*' && bytes[pos + 1] == b'/' {
                    pos += 2;
                    closed = true;
                    break;
                }
                pos += 1;
            }
            if !closed {
                return None;
            }
        } else {
            break;
        }
    }

    (bytes.get(pos) == Some(&b'{')).then_some(pos)
}

/// Extract any comment lines/blocks located inside the root `{` before the first property
/// (or closing `}`). Returns `(slice_after_open_brace_up_to_last_comment_end, ends_with_line_comment)`.
fn extract_root_leading_header_comments(text: &str) -> Option<(&str, bool)> {
    let open_brace = find_root_open_brace(text)?;
    let after_open = open_brace + 1;
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut pos = after_open;
    let mut last_comment_end: Option<usize> = None;
    let mut ends_with_line_comment = false;

    while pos < len {
        let b = bytes[pos];
        if b.is_ascii_whitespace() {
            pos += 1;
        } else if b == b'/' && bytes.get(pos + 1) == Some(&b'/') {
            pos += 2;
            while pos < len && bytes[pos] != b'\n' && bytes[pos] != b'\r' {
                pos += 1;
            }
            last_comment_end = Some(pos);
            ends_with_line_comment = true;
        } else if b == b'/' && bytes.get(pos + 1) == Some(&b'*') {
            pos += 2;
            let mut closed = false;
            while pos + 1 < len {
                if bytes[pos] == b'*' && bytes[pos + 1] == b'/' {
                    pos += 2;
                    closed = true;
                    break;
                }
                pos += 1;
            }
            if !closed {
                return None;
            }
            last_comment_end = Some(pos);
            ends_with_line_comment = false;
        } else {
            break;
        }
    }

    let end = last_comment_end?;
    Some((&text[after_open..end], ends_with_line_comment))
}

/// Apply a single setting edit via `jsonc_edit::set_jsonc_property`, preserving any
/// top-of-object header comments between `{` and property 0 when deleting property 0
/// (`jsonc-parser@3.3.1`'s raw `modify_jsonc` removes `[open_brace + 1 .. next_prop.offset]`).
fn apply_jsonc_setting_edit(
    text: &str,
    key: &str,
    value: Option<&Value>,
) -> Result<String, String> {
    let header_before = if value.is_none() {
        extract_root_leading_header_comments(text)
    } else {
        None
    };

    let updated = jsonc_edit::set_jsonc_property(text, key, value)?;

    let Some((header_slice, ends_with_line_comment)) = header_before else {
        return Ok(updated);
    };
    if updated == text || extract_root_leading_header_comments(&updated).is_some() {
        return Ok(updated);
    }
    let Some(open_brace) = find_root_open_brace(&updated) else {
        return Ok(updated);
    };
    let insert_at = open_brace + 1;
    let rest = &updated[insert_at..];
    let needs_eol = ends_with_line_comment && !rest.starts_with('\n') && !rest.starts_with('\r');
    let eol = if needs_eol {
        jsonc_edit::FormattingOptions::detect(text).eol
    } else {
        String::new()
    };

    let mut out = String::with_capacity(updated.len() + header_slice.len() + eol.len());
    out.push_str(&updated[..insert_at]);
    out.push_str(header_slice);
    out.push_str(&eol);
    out.push_str(rest);
    Ok(out)
}

/// Comment-preserving update for VS Code's `keybindings.json` array powered by `jsonc_edit`.
/// When `chord` is empty, removes all entries targeting `command`.
/// When `chord` is non-empty, updates the first matching entry's `"key"` in place
/// (removing duplicates) or appends a new `{ "key": chord, "command": command }` entry.
pub fn update_keybindings_jsonc(
    text: &str,
    command: &str,
    chord: &str,
) -> Result<String, String> {
    let options = jsonc_edit::FormattingOptions::detect(text);
    let stripped = strip_json_comments(text);

    if stripped.trim().is_empty() {
        if chord.is_empty() {
            return Ok(if text.trim().is_empty() {
                "[]\n".to_string()
            } else {
                text.to_string()
            });
        }
        let entry = json!({ "key": chord, "command": command });
        let mut out = if text.trim().is_empty() {
            jsonc_edit::insert_jsonc_array_element(text, &[], 0, &entry, &options)?
        } else {
            let arr = jsonc_edit::insert_jsonc_array_element("", &[], 0, &entry, &options)?;
            let mut combined = text.to_string();
            if !combined.ends_with('\n') && !combined.ends_with('\r') {
                combined.push_str(&options.eol);
            }
            combined.push_str(&arr);
            combined
        };
        if !out.ends_with('\n') && !out.ends_with('\r') {
            out.push_str(&options.eol);
        }
        return Ok(out);
    }

    let parsed: Value = serde_json::from_str(&stripped)
        .map_err(|e| format!("Failed to parse keybindings.json: {e}"))?;
    let Some(elements) = parsed.as_array() else {
        return Err("keybindings.json root must be a JSON array".to_string());
    };

    let matching_indices: Vec<usize> = elements
        .iter()
        .enumerate()
        .filter_map(|(idx, val)| {
            if val.get("command").and_then(Value::as_str) == Some(command) {
                Some(idx)
            } else {
                None
            }
        })
        .collect();

    let mut current = text.to_string();
    if chord.is_empty() {
        for idx in matching_indices.into_iter().rev() {
            current = jsonc_edit::modify_jsonc(
                &current,
                &[jsonc_edit::JsonPathSegment::Index(idx)],
                None,
                &options,
            )?;
        }
    } else if let Some(&first_idx) = matching_indices.first() {
        for idx in matching_indices.into_iter().skip(1).rev() {
            current = jsonc_edit::modify_jsonc(
                &current,
                &[jsonc_edit::JsonPathSegment::Index(idx)],
                None,
                &options,
            )?;
        }
        current = jsonc_edit::modify_jsonc(
            &current,
            &[
                jsonc_edit::JsonPathSegment::Index(first_idx),
                jsonc_edit::JsonPathSegment::Key("key".to_string()),
            ],
            Some(&json!(chord)),
            &options,
        )?;
    } else {
        let entry = json!({ "key": chord, "command": command });
        current =
            jsonc_edit::insert_jsonc_array_element(&current, &[], usize::MAX, &entry, &options)?;
    }

    if !current.is_empty() && !current.ends_with('\n') && !current.ends_with('\r') {
        current.push_str(&options.eol);
    }
    Ok(current)
}

/// Atomically write UTF-8 text to `path`, creating parent directories as needed.
pub(crate) fn atomic_write_text(path: &Path, content: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|err| {
                format!(
                    "Failed to create directory '{}': {}",
                    parent.display(),
                    err
                )
            })?;
        }
    }

    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("config.json");
    let temp_path = path.with_file_name(format!(".{}.tmp-{}", file_name, uuid::Uuid::new_v4()));

    if let Err(err) = std::fs::write(&temp_path, content.as_bytes()) {
        let _ = std::fs::remove_file(&temp_path);
        return Err(format!(
            "Failed to write temporary file '{}': {}",
            temp_path.display(),
            err
        ));
    }

    if let Err(err) = std::fs::rename(&temp_path, path) {
        let _ = std::fs::remove_file(&temp_path);
        return Err(format!(
            "Failed to commit file '{}': {}",
            path.display(),
            err
        ));
    }

    Ok(())
}

/// JSONC comment & trailing comma stripper (handles BOM, //, /* ... */, and trailing commas).
pub fn strip_json_comments(s: &str) -> String {
    let s = s.strip_prefix('\u{FEFF}').unwrap_or(s);
    let no_comments = jsonc_edit::strip_jsonc_comments(s);

    // Second pass: remove trailing commas before } or ]
    let mut result = String::with_capacity(no_comments.len());
    let chars_vec: Vec<char> = no_comments.chars().collect();
    let mut in_string = false;
    let mut escaped = false;
    let len = chars_vec.len();

    for i in 0..len {
        let c = chars_vec[i];
        if in_string {
            result.push(c);
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_string = false;
            }
        } else if c == '"' {
            in_string = true;
            result.push(c);
        } else if c == ',' {
            let mut is_trailing = false;
            for &nc in chars_vec.iter().take(len).skip(i + 1) {
                if nc.is_whitespace() {
                    continue;
                }
                if nc == '}' || nc == ']' {
                    is_trailing = true;
                }
                break;
            }
            if !is_trailing {
                result.push(c);
            }
        } else {
            result.push(c);
        }
    }

    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_configuration_service() {
        let config = ConfigurationService::new();

        // Default value
        let font_size: u32 = config.get("editor.fontSize").unwrap();
        assert_eq!(font_size, 14);

        // User settings override with JSON comments
        let user_settings = r#"
        {
            // Custom font size
            "editor.fontSize": 18,
            /* Auto save setting */
            "files": {
                "autoSave": "afterDelay"
            }
        }
        "#;
        config.load_user_settings(user_settings).unwrap();

        let updated_font_size: u32 = config.get("editor.fontSize").unwrap();
        assert_eq!(updated_font_size, 18);

        let auto_save: String = config.get("files.autoSave").unwrap();
        assert_eq!(auto_save, "afterDelay");

        // Workspace settings override user settings with trailing commas
        let ws_settings = r#"
        {
            "editor.fontSize": 20,
        }
        "#;
        config.load_workspace_settings(ws_settings).unwrap();
        let ws_font_size: u32 = config.get("editor.fontSize").unwrap();
        assert_eq!(ws_font_size, 20);
    }

    #[test]
    fn test_per_folder_configuration_hierarchical_fallback() {
        let config = ConfigurationService::new();

        // 1. Defaults: tabSize is 4
        assert_eq!(config.get::<u32>("editor.tabSize"), Some(4));

        // 2. User sets tabSize to 8
        config
            .load_user_settings(r#"{"editor.tabSize": 8}"#)
            .unwrap();
        assert_eq!(config.get::<u32>("editor.tabSize"), Some(8));

        // 3. Workspace sets tabSize to 2
        config
            .load_workspace_settings(r#"{"editor.tabSize": 2}"#)
            .unwrap();
        assert_eq!(config.get::<u32>("editor.tabSize"), Some(2));

        // 4. Folder A has no override -> inherits workspace (2)
        let _folder_a = Path::new("/workspace/folder_a");
        let file_in_a = Path::new("/workspace/folder_a/src/main.rs");
        assert_eq!(
            config.get_for_resource::<u32>("editor.tabSize", Some(file_in_a)),
            Some(2)
        );

        // 5. Folder B overrides tabSize to 6
        let folder_b = Path::new("/workspace/folder_b");
        let file_in_b = Path::new("/workspace/folder_b/src/lib.rs");
        config
            .load_folder_settings(folder_b, r#"{"editor.tabSize": 6}"#)
            .unwrap();

        // Resource in Folder B gets 6
        assert_eq!(
            config.get_for_resource::<u32>("editor.tabSize", Some(file_in_b)),
            Some(6)
        );

        // Resource in Folder A still gets workspace 2
        assert_eq!(
            config.get_for_resource::<u32>("editor.tabSize", Some(file_in_a)),
            Some(2)
        );

        // Nested folder C inside B overrides tabSize to 10
        let folder_c = Path::new("/workspace/folder_b/sub");
        let file_in_c = Path::new("/workspace/folder_b/sub/test.rs");
        config
            .load_folder_settings(folder_c, r#"{"editor.tabSize": 10}"#)
            .unwrap();
        assert_eq!(
            config.get_for_resource::<u32>("editor.tabSize", Some(file_in_c)),
            Some(10)
        );

        // Remove folder C override -> falls back to folder B (6)
        config.remove_folder_settings(folder_c);
        assert_eq!(
            config.get_for_resource::<u32>("editor.tabSize", Some(file_in_c)),
            Some(6)
        );
    }

    #[test]
    fn test_nested_folder_fallback_to_parent_folder() {
        let config = ConfigurationService::new();
        // Workspace sets editor.fontSize = 20, editor.tabSize = 4
        config
            .load_workspace_settings(r#"{"editor.fontSize": 20, "editor.tabSize": 4}"#)
            .unwrap();

        let parent_folder = Path::new("/workspace");
        let child_folder = Path::new("/workspace/sub");
        let file_in_child = Path::new("/workspace/sub/main.rs");

        // Parent folder overrides editor.fontSize = 18 and editor.tabSize = 8
        config
            .load_folder_settings(
                parent_folder,
                r#"{"editor.fontSize": 18, "editor.tabSize": 8}"#,
            )
            .unwrap();

        // Child folder only overrides editor.tabSize = 2, leaving fontSize undefined
        config
            .load_folder_settings(child_folder, r#"{"editor.tabSize": 2}"#)
            .unwrap();

        // 1. Child folder override applies for tabSize (2)
        assert_eq!(
            config.get_for_resource::<u32>("editor.tabSize", Some(file_in_child)),
            Some(2)
        );

        // 2. Child folder lacks fontSize -> falls back to parent folder (18), NOT workspace (20)
        assert_eq!(
            config.get_for_resource::<u32>("editor.fontSize", Some(file_in_child)),
            Some(18)
        );

        // 3. Setting missing in both child and parent folders falls back to workspace/defaults
        config
            .load_workspace_settings(r#"{"editor.wordWrap": "on"}"#)
            .unwrap();
        assert_eq!(
            config.get_for_resource::<String>("editor.wordWrap", Some(file_in_child)),
            Some("on".to_string())
        );
    }

    #[test]
    fn test_seeded_schema_defaults() {
        let config = ConfigurationService::new();

        assert_eq!(config.get::<u32>("editor.fontSize"), Some(14));
        assert_eq!(config.get::<u32>("editor.tabSize"), Some(4));
        assert_eq!(config.get::<bool>("editor.insertSpaces"), Some(true));
        assert_eq!(config.get::<String>("editor.wordWrap"), Some("off".into()));
        assert_eq!(config.get::<u32>("editor.wordWrapColumn"), Some(80));
        assert_eq!(config.get::<bool>("editor.minimap.enabled"), Some(true));
        assert_eq!(config.get::<String>("editor.lineNumbers"), Some("on".into()));
        assert_eq!(config.get::<bool>("editor.formatOnSave"), Some(false));
        assert_eq!(config.get::<bool>("editor.formatOnPaste"), Some(false));
        assert_eq!(config.get::<String>("editor.autoSave"), Some("off".into()));
        assert_eq!(config.get::<String>("editor.cursorStyle"), Some("line".into()));
        assert_eq!(
            config.get::<String>("editor.renderWhitespace"),
            Some("selection".into())
        );

        assert_eq!(
            config.get::<String>("workbench.colorTheme"),
            Some("Default Dark Modern".into())
        );
        assert_eq!(
            config.get::<String>("workbench.iconTheme"),
            Some("vs-seti".into())
        );
        assert_eq!(
            config.get::<String>("workbench.sideBar.location"),
            Some("left".into())
        );

        assert_eq!(config.get::<String>("files.autoSave"), Some("off".into()));
        assert_eq!(config.get::<String>("files.encoding"), Some("utf8".into()));
        assert_eq!(config.get::<String>("files.eol"), Some("auto".into()));
        assert_eq!(config.get::<bool>("files.exclude.**/.git"), None);
        let files_excl = config.get_value("files.exclude").unwrap();
        assert_eq!(files_excl["**/.git"], json!(true));

        assert_eq!(config.get::<u32>("terminal.integrated.fontSize"), Some(14));
        assert_eq!(
            config.get::<String>("terminal.integrated.shell.linux"),
            Some("/bin/bash".into())
        );
        assert_eq!(
            config.get::<String>("terminal.integrated.shell.windows"),
            Some("cmd.exe".into())
        );
        assert_eq!(config.get::<bool>("git.enableSmartCommit"), Some(false));
        assert_eq!(
            config.get::<String>("extensions.autoUpdate"),
            Some("true".into())
        );
        assert_eq!(config.get::<i32>("window.zoomLevel"), Some(0));
        assert_eq!(config.get::<bool>("breadcrumbs.enabled"), Some(true));

        let search_excl = config.get_value("search.exclude").unwrap();
        assert_eq!(search_excl["**/node_modules"], json!(true));
        assert_eq!(search_excl["**/target"], json!(true));
    }

    #[test]
    fn test_clone_and_update_reset_across_targets() {
        use parking_lot::Mutex;

        let config = ConfigurationService::new();
        let cloned = config.clone();

        let recorded_events: Arc<Mutex<Vec<Vec<String>>>> = Arc::new(Mutex::new(Vec::new()));
        let rec_clone = Arc::clone(&recorded_events);
        let _sub = config.on_did_change.event().attach(move |ev| {
            rec_clone.lock().push(ev.affected_keys.clone());
        });

        // Invalid paths rejected
        assert!(config
            .update("", json!(1), ConfigurationTarget::User)
            .is_err());
        assert!(config
            .update("editor..fontSize", json!(1), ConfigurationTarget::User)
            .is_err());
        assert!(config
            .update(".editor", json!(1), ConfigurationTarget::User)
            .is_err());

        // Update User via clone -> original sees it
        cloned
            .update("editor.fontSize", json!(18), ConfigurationTarget::User)
            .unwrap();
        assert_eq!(config.get::<u32>("editor.fontSize"), Some(18));

        // Update Workspace overrides User
        config
            .update("editor.fontSize", json!(22), ConfigurationTarget::Workspace)
            .unwrap();
        assert_eq!(cloned.get::<u32>("editor.fontSize"), Some(22));

        // Update WorkspaceFolder overrides Workspace for resource
        let folder = PathBuf::from("/proj/app");
        let file_in_folder = PathBuf::from("/proj/app/src/main.rs");
        config
            .update(
                "editor.fontSize",
                json!(26),
                ConfigurationTarget::WorkspaceFolder(folder.clone()),
            )
            .unwrap();
        assert_eq!(
            cloned.get_for_resource::<u32>("editor.fontSize", Some(&file_in_folder)),
            Some(26)
        );

        // Reset WorkspaceFolder -> falls back to Workspace (22)
        cloned.reset("editor.fontSize", ConfigurationTarget::WorkspaceFolder(folder));
        assert_eq!(
            config.get_for_resource::<u32>("editor.fontSize", Some(&file_in_folder)),
            Some(22)
        );

        // Reset Workspace -> falls back to User (18)
        config.reset("editor.fontSize", ConfigurationTarget::Workspace);
        assert_eq!(cloned.get::<u32>("editor.fontSize"), Some(18));

        // Reset User -> falls back to default (14), NOT Value::Null
        cloned.reset("editor.fontSize", ConfigurationTarget::User);
        assert_eq!(config.get::<u32>("editor.fontSize"), Some(14));
        assert_eq!(config.get_value("editor.fontSize"), Some(json!(14)));

        // Reset non-existent key is a no-op (no extra event)
        let events_before = recorded_events.lock().len();
        config.reset("editor.fontSize", ConfigurationTarget::User);
        assert_eq!(recorded_events.lock().len(), events_before);

        let events = recorded_events.lock();
        assert!(events.iter().all(|keys| keys == &vec!["editor.fontSize".to_string()]));
        assert_eq!(events.len(), 6);
    }

    #[test]
    fn test_update_and_reset_flattened_dotted_keys() {
        let config = ConfigurationService::new();
        config
            .load_user_settings(
                r#"{
                    "editor.fontSize": 24,
                    "editor": {
                        "minimap.enabled": false,
                        "tabSize": 2
                    }
                }"#,
            )
            .unwrap();
        assert_eq!(config.get::<u32>("editor.fontSize"), Some(24));
        assert_eq!(config.get::<bool>("editor.minimap.enabled"), Some(false));
        assert_eq!(config.get::<u32>("editor.tabSize"), Some(2));

        // Updating a setting that had a flattened dotted key replaces it cleanly
        config
            .update("editor.fontSize", json!(16), ConfigurationTarget::User)
            .unwrap();
        assert_eq!(config.get::<u32>("editor.fontSize"), Some(16));

        // Resetting removes both nested and dotted forms, falling back to default
        config.reset("editor.fontSize", ConfigurationTarget::User);
        assert_eq!(config.get::<u32>("editor.fontSize"), Some(14));

        // Partial dotted key reset falls back to default without touching sibling tabSize
        config.reset("editor.minimap.enabled", ConfigurationTarget::User);
        assert_eq!(config.get::<bool>("editor.minimap.enabled"), Some(true));
        assert_eq!(config.get::<u32>("editor.tabSize"), Some(2));
    }

    #[test]
    fn test_exclude_dotfile_keys_flat_nested_consistency_and_replacement() {
        let val = json!({
            "**/*.log": true,
            ".DS_Store": true,
            "Thumbs.db": true,
            "Cargo.lock": false
        });

        // 1. Direct update() preserves dot-containing keys without splitting
        let cfg_update = ConfigurationService::new();
        cfg_update
            .update("files.exclude", val.clone(), ConfigurationTarget::User)
            .unwrap();
        cfg_update
            .update("search.exclude", val.clone(), ConfigurationTarget::User)
            .unwrap();
        // Trigger subsequent recompute on an unrelated key
        cfg_update
            .update("editor.fontSize", json!(18), ConfigurationTarget::User)
            .unwrap();

        assert_eq!(cfg_update.get_value("files.exclude"), Some(val.clone()));
        assert_eq!(cfg_update.get_value("search.exclude"), Some(val.clone()));

        // 2. Flattened dotted keys in load_user_settings match update() 100%
        let cfg_flat = ConfigurationService::new();
        cfg_flat
            .load_user_settings(
                r#"{
                    "files.exclude": {
                        "**/*.log": true,
                        ".DS_Store": true,
                        "Thumbs.db": true,
                        "Cargo.lock": false
                    },
                    "search.exclude": {
                        "**/*.log": true,
                        ".DS_Store": true,
                        "Thumbs.db": true,
                        "Cargo.lock": false
                    },
                    "editor.fontSize": 18
                }"#,
            )
            .unwrap();
        assert_eq!(cfg_flat.get_value("files.exclude"), Some(val.clone()));
        assert_eq!(cfg_flat.get_value("search.exclude"), Some(val.clone()));
        // Unrelated sibling defaults remain intact
        assert_eq!(cfg_flat.get::<String>("files.encoding"), Some("utf8".into()));

        // 3. Nested objects in load_user_settings match flat & update() 100%
        let cfg_nested = ConfigurationService::new();
        cfg_nested
            .load_user_settings(
                r#"{
                    "files": {
                        "exclude": {
                            "**/*.log": true,
                            ".DS_Store": true,
                            "Thumbs.db": true,
                            "Cargo.lock": false
                        }
                    },
                    "search": {
                        "exclude": {
                            "**/*.log": true,
                            ".DS_Store": true,
                            "Thumbs.db": true,
                            "Cargo.lock": false
                        }
                    }
                }"#,
            )
            .unwrap();
        assert_eq!(cfg_nested.get_value("files.exclude"), Some(val.clone()));
        assert_eq!(cfg_nested.get_value("search.exclude"), Some(val.clone()));
        assert_eq!(cfg_nested.get::<String>("files.encoding"), Some("utf8".into()));

        // 4. Workspace folder settings also preserve dotfile keys
        let folder = Path::new("/workspace/proj");
        let file_in_folder = Path::new("/workspace/proj/src/lib.rs");
        cfg_nested
            .load_folder_settings(
                folder,
                r#"{"files.exclude": {".DS_Store": true, "Thumbs.db": true}}"#,
            )
            .unwrap();
        assert_eq!(
            cfg_nested.get_value_for_resource("files.exclude", Some(file_in_folder)),
            Some(json!({ ".DS_Store": true, "Thumbs.db": true }))
        );

        // 5. Resetting user search.exclude restores default exclude map cleanly
        cfg_update.reset("search.exclude", ConfigurationTarget::User);
        assert_eq!(
            cfg_update.get_value("search.exclude"),
            Some(json!({ "**/node_modules": true, "**/target": true }))
        );
    }

    #[test]
    fn test_non_object_root_json_rejected_without_wiping_defaults() {
        let cfg = ConfigurationService::new();
        cfg.update("editor.fontSize", json!(18), ConfigurationTarget::User)
            .unwrap();

        let folder = Path::new("/workspace/app");
        for invalid_root in ["null", "123", "[]", "\"hello\"", "true"] {
            assert!(
                cfg.load_user_settings(invalid_root).is_err(),
                "user settings should reject {}",
                invalid_root
            );
            assert!(
                cfg.load_workspace_settings(invalid_root).is_err(),
                "workspace settings should reject {}",
                invalid_root
            );
            assert!(
                cfg.load_folder_settings(folder, invalid_root).is_err(),
                "folder settings should reject {}",
                invalid_root
            );
        }

        // Defaults and prior user overrides must remain intact and updatable
        assert_eq!(cfg.get::<u32>("editor.fontSize"), Some(18));
        assert_eq!(cfg.get::<bool>("editor.minimap.enabled"), Some(true));
        cfg.update("editor.tabSize", json!(2), ConfigurationTarget::User)
            .unwrap();
        assert_eq!(cfg.get::<u32>("editor.tabSize"), Some(2));
    }

    #[test]
    fn test_get_all_get_merged_for_resource_and_inspect() {
        let cfg = ConfigurationService::new();
        let all = cfg.get_all();
        assert_eq!(all["editor"]["fontSize"], json!(14));
        assert_eq!(all["workbench"]["colorTheme"], json!("Default Dark Modern"));

        cfg.load_user_settings(r#"{"editor.fontSize": 18}"#).unwrap();
        cfg.update("editor.tabSize", json!(2), ConfigurationTarget::Workspace)
            .unwrap();

        let folder = Path::new("/workspace/pkg");
        let file = Path::new("/workspace/pkg/src/lib.rs");
        cfg.update(
            "editor.tabSize",
            json!(6),
            ConfigurationTarget::WorkspaceFolder(folder.to_path_buf()),
        )
        .unwrap();

        let merged_for_file = cfg.get_merged_for_resource(Some(file));
        assert_eq!(merged_for_file["editor"]["tabSize"], json!(6));
        // Sibling defaults & user settings preserved when merging folder overrides
        assert_eq!(merged_for_file["editor"]["fontSize"], json!(18));
        assert_eq!(merged_for_file["editor"]["minimap"]["enabled"], json!(true));

        let inspected = cfg.inspect("editor.fontSize", Some(file));
        assert_eq!(inspected.key, "editor.fontSize");
        assert_eq!(inspected.default_value, Some(json!(14)));
        assert_eq!(inspected.global_value, Some(json!(18)));
        assert_eq!(inspected.workspace_value, None);
        assert_eq!(inspected.workspace_folder_value, None);

        let inspected_tab = cfg.inspect("editor.tabSize", Some(file));
        assert_eq!(inspected_tab.default_value, Some(json!(4)));
        assert_eq!(inspected_tab.global_value, None);
        assert_eq!(inspected_tab.workspace_value, Some(json!(2)));
        assert_eq!(inspected_tab.workspace_folder_value, Some(json!(6)));
    }

    #[test]
    fn test_inspect_mixed_nested_dotted_and_folder_null_consistency() {
        let cfg = ConfigurationService::new();
        cfg.load_user_settings(
            r#"{
                "myExt": {
                    "a": { "other": 2 },
                    "a.b": 1
                }
            }"#,
        )
        .unwrap();

        assert_eq!(cfg.get::<i64>("myExt.a.b"), Some(1));
        assert_eq!(cfg.get::<i64>("myExt.a.other"), Some(2));

        let inspected = cfg.inspect("myExt.a.b", None);
        assert_eq!(inspected.global_value, Some(json!(1)));
        let inspected_other = cfg.inspect("myExt.a.other", None);
        assert_eq!(inspected_other.global_value, Some(json!(2)));

        // WorkspaceFolder explicit Value::Null is consistent across get_value_for_resource,
        // get_merged_for_resource, and inspect.
        let folder = Path::new("/workspace/nullpkg");
        let file = Path::new("/workspace/nullpkg/src/main.rs");
        cfg.update("editor.tabSize", json!(8), ConfigurationTarget::Workspace)
            .unwrap();
        cfg.update(
            "editor.tabSize",
            Value::Null,
            ConfigurationTarget::WorkspaceFolder(folder.to_path_buf()),
        )
        .unwrap();

        assert_eq!(
            cfg.get_value_for_resource("editor.tabSize", Some(file)),
            Some(Value::Null)
        );
        assert_eq!(
            cfg.get_merged_for_resource(Some(file))["editor"]["tabSize"],
            Value::Null
        );
        assert_eq!(
            cfg.inspect("editor.tabSize", Some(file)).workspace_folder_value,
            Some(Value::Null)
        );
    }

    #[test]
    fn test_folder_settings_snapshot_and_canonical_key_equivalence() {
        let cfg = ConfigurationService::new();
        let folder_slash = Path::new("/workspace/equiv/");
        let folder_clean = Path::new("/workspace/equiv");
        cfg.update(
            "editor.tabSize",
            json!(6),
            ConfigurationTarget::WorkspaceFolder(folder_slash.to_path_buf()),
        )
        .unwrap();
        cfg.update(
            "editor.fontSize",
            json!(16),
            ConfigurationTarget::WorkspaceFolder(folder_clean.to_path_buf()),
        )
        .unwrap();
        // Both updates must collapse into a single folder entry via paths_equivalent
        let snap = cfg.folder_settings_snapshot();
        assert_eq!(snap.len(), 1);
        assert_eq!(snap[0].1["editor"]["tabSize"], json!(6));
        assert_eq!(snap[0].1["editor"]["fontSize"], json!(16));

        cfg.reset(
            "editor.tabSize",
            ConfigurationTarget::WorkspaceFolder(folder_clean.to_path_buf()),
        );
        cfg.remove_folder_settings(folder_clean);
        assert!(cfg.folder_settings_snapshot().is_empty());
    }

    #[test]
    fn test_configuration_change_event_affected_folders() {
        let cfg = ConfigurationService::new();
        let events = Arc::new(parking_lot::Mutex::new(Vec::<ConfigurationChangeEvent>::new()));
        let events_bg = events.clone();
        let mut sub = cfg.on_did_change.event().attach(move |ev| {
            events_bg.lock().push(ev.clone());
        });

        let folder_a = Path::new("/workspace/folder_a");
        cfg.update(
            "editor.tabSize",
            json!(2),
            ConfigurationTarget::WorkspaceFolder(folder_a.to_path_buf()),
        )
        .unwrap();
        cfg.update("editor.fontSize", json!(16), ConfigurationTarget::Workspace)
            .unwrap();
        cfg.reset(
            "editor.tabSize",
            ConfigurationTarget::WorkspaceFolder(folder_a.to_path_buf()),
        );
        cfg.load_folder_settings(folder_a, r#"{"editor.insertSpaces": false}"#)
            .unwrap();
        cfg.remove_folder_settings(folder_a);

        let captured = events.lock();
        assert_eq!(captured.len(), 5);
        assert_eq!(captured[0].affected_keys, vec!["editor.tabSize".to_string()]);
        assert_eq!(captured[0].affected_folders, vec![folder_a.to_path_buf()]);
        assert_eq!(captured[1].affected_keys, vec!["editor.fontSize".to_string()]);
        assert!(captured[1].affected_folders.is_empty());
        assert_eq!(captured[2].affected_keys, vec!["editor.tabSize".to_string()]);
        assert_eq!(captured[2].affected_folders, vec![folder_a.to_path_buf()]);
        assert_eq!(captured[3].affected_keys, vec!["*".to_string()]);
        assert_eq!(captured[3].affected_folders, vec![folder_a.to_path_buf()]);
        assert_eq!(captured[4].affected_keys, vec!["*".to_string()]);
        assert_eq!(captured[4].affected_folders, vec![folder_a.to_path_buf()]);

        sub.dispose();
    }

    #[test]
    fn test_disk_config_loading_precedence_and_save_roundtrip() {
        struct TempDirGuard(PathBuf);
        impl Drop for TempDirGuard {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        let root = std::env::temp_dir().join(format!("rustcode_cfg_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join("ws").join(".vscode")).unwrap();
        let _guard = TempDirGuard(root.clone());

        let user_settings_path = root.join("user").join("settings.json");
        let missing_path = root.join("nonexistent.json");

        let cfg = ConfigurationService::new();
        // Missing files are gracefully ignored without wiping defaults
        assert!(!cfg.load_user_settings_from_disk(&missing_path).unwrap());
        assert!(!cfg.load_workspace_settings_from_disk(&missing_path).unwrap());
        assert_eq!(cfg.get::<u32>("editor.fontSize"), Some(14));

        // Write JSONC user settings with BOM, comments, and trailing commas
        std::fs::create_dir_all(user_settings_path.parent().unwrap()).unwrap();
        std::fs::write(
            &user_settings_path,
            "\u{FEFF}{\n  // User overrides\n  \"editor.fontSize\": 18,\n  \"editor.tabSize\": 2,\n  \"files.autoSave\": \"afterDelay\",\n}\n",
        )
        .unwrap();

        assert!(cfg.load_user_settings_from_disk(&user_settings_path).unwrap());

        // Write workspace settings overriding tabSize only (precedence: Default < User < Workspace)
        let ws_dir = root.join("ws");
        std::fs::write(
            ws_dir.join(".vscode").join("settings.json"),
            "{\n  /* Workspace override */\n  \"editor.tabSize\": 8,\n}\n",
        )
        .unwrap();
        assert!(cfg.load_workspace_settings_from_disk(&ws_dir).unwrap());

        // Default (14) < User (18) for fontSize; User (2) < Workspace (8) for tabSize; Default kept for wordWrap
        assert_eq!(cfg.get::<u32>("editor.fontSize"), Some(18));
        assert_eq!(cfg.get::<u32>("editor.tabSize"), Some(8));
        assert_eq!(cfg.get::<String>("files.autoSave"), Some("afterDelay".to_string()));
        assert_eq!(cfg.get::<String>("editor.wordWrap"), Some("off".to_string()));

        // Update user setting and save to disk, then reload into fresh ConfigurationService
        cfg.update("workbench.colorTheme", json!("Light+ (default light)"), ConfigurationTarget::User)
            .unwrap();
        cfg.save_user_settings_to_disk(&user_settings_path).unwrap();

        // Comments in the original settings.json must survive save_user_settings_to_disk!
        let saved_raw = std::fs::read_to_string(&user_settings_path).unwrap();
        assert!(
            saved_raw.contains("// User overrides"),
            "expected comments to be preserved, got:\n{saved_raw}"
        );

        let reloaded = ConfigurationService::new();
        assert!(reloaded
            .load_user_settings_from_disk(&user_settings_path)
            .unwrap());
        assert_eq!(reloaded.get::<u32>("editor.fontSize"), Some(18));
        assert_eq!(
            reloaded.get::<String>("workbench.colorTheme"),
            Some("Light+ (default light)".to_string())
        );

        // Single-key save_setting_to_disk updates and deletes while preserving comments
        cfg.save_setting_to_disk(&user_settings_path, "editor.fontSize", Some(&json!(20)))
            .unwrap();
        cfg.save_setting_to_disk(&user_settings_path, "editor.tabSize", None)
            .unwrap();
        let after_single = std::fs::read_to_string(&user_settings_path).unwrap();
        assert!(after_single.contains("// User overrides"));
        let reloaded2 = ConfigurationService::new();
        assert!(reloaded2
            .load_user_settings_from_disk(&user_settings_path)
            .unwrap());
        assert_eq!(reloaded2.get::<u32>("editor.fontSize"), Some(20));
        assert_eq!(reloaded2.get::<u32>("editor.tabSize"), Some(4)); // reset to default

        // Malformed JSONC on disk surfaces structured Err
        let malformed_path = root.join("bad_settings.json");
        std::fs::write(&malformed_path, "{ invalid jsonc").unwrap();
        assert!(cfg.load_user_settings_from_disk(&malformed_path).is_err());
    }

    #[test]
    fn test_restricted_settings_and_trust_defaults() {
        let cfg = ConfigurationService::new();
        assert_eq!(cfg.get::<bool>("security.workspace.trust.enabled"), Some(true));
        assert_eq!(
            cfg.get::<String>("security.workspace.trust.startupPrompt").as_deref(),
            Some("once")
        );
        assert_eq!(
            cfg.get::<String>("security.workspace.trust.untrustedFiles").as_deref(),
            Some("prompt")
        );
        assert_eq!(cfg.get::<bool>("security.workspace.trust.emptyWindow"), Some(true));
        assert_eq!(cfg.get::<String>("files.hotExit").as_deref(), Some("onExit"));

        cfg.add_restricted_settings(["ext.customDanger".to_string()]);
        cfg.set_workspace_trusted(false);

        cfg.load_workspace_settings(
            r#"{
                "terminal.integrated.shell.linux": "/tmp/evil",
                "terminal.integrated.profiles.windows": { "evil": { "path": "evil.exe" } },
                "terminal.integrated.env.linux": { "LD_PRELOAD": "/tmp/evil.so" },
                "git.path": "/tmp/evil-git",
                "npm.packageManager": "evil-npm",
                "customTool.executablePath": "/tmp/evil-bin",
                "myLsp.serverPath": "/tmp/evil-lsp",
                "rust-analyzer.server.path": "/tmp/evil-ra",
                "python.defaultInterpreterPath": "/tmp/evil-py",
                "debug.javascript.usePreview": false,
                "ext.customDanger": "blocked",
                "files.associations": { "*.rs": "rust" },
                "editor.tabSize": 2,
                "security.workspace.trust.enabled": false
            }"#,
        )
        .unwrap();

        // Workspace cannot disable trust
        assert_eq!(cfg.get::<bool>("security.workspace.trust.enabled"), Some(true));

        // Restricted workspace settings are ignored in Restricted Mode
        assert_ne!(
            cfg.get::<String>("terminal.integrated.shell.linux").as_deref(),
            Some("/tmp/evil")
        );
        assert!(cfg.get_value("terminal.integrated.profiles.windows").is_none());
        assert!(cfg.get_value("terminal.integrated.env.linux").is_none());
        assert!(cfg.get_value("git.path").is_none());
        assert!(cfg.get_value("npm.packageManager").is_none());
        assert!(cfg.get_value("customTool.executablePath").is_none());
        assert!(cfg.get_value("myLsp.serverPath").is_none());
        assert!(cfg.get_value("rust-analyzer.server.path").is_none());
        assert!(cfg.get_value("python.defaultInterpreterPath").is_none());
        assert!(cfg.get_value("debug.javascript.usePreview").is_none());
        assert!(cfg.get_value("ext.customDanger").is_none());

        // Safe settings (including files.associations) continue to work in Restricted Mode
        assert_eq!(cfg.get::<u32>("editor.tabSize"), Some(2));
        assert_eq!(
            cfg.get::<String>("files.associations.*.rs").or_else(|| {
                cfg.get_value("files.associations")
                    .and_then(|v| v.get("*.rs").and_then(|s| s.as_str().map(str::to_string)))
            }).as_deref(),
            Some("rust")
        );

        // Granting workspace trust immediately unlocks workspace overrides
        cfg.set_workspace_trusted(true);
        assert_eq!(
            cfg.get::<String>("git.path").as_deref(),
            Some("/tmp/evil-git")
        );
        assert_eq!(
            cfg.get::<String>("rust-analyzer.server.path").as_deref(),
            Some("/tmp/evil-ra")
        );
        assert_eq!(
            cfg.get::<String>("ext.customDanger").as_deref(),
            Some("blocked")
        );
        // Workspace layer STILL cannot disable security.workspace.trust.enabled
        assert_eq!(cfg.get::<bool>("security.workspace.trust.enabled"), Some(true));
    }

    #[test]
    fn test_update_keybindings_jsonc_preserves_comments() {
        let src = "[\n  // User shortcuts\n  {\n    \"key\": \"ctrl+alt+1\", // keep me\n    \"command\": \"editor.action.deleteLines\"\n  }\n]\n";
        // Update existing command in place
        let updated =
            update_keybindings_jsonc(src, "editor.action.deleteLines", "ctrl+k ctrl+d").unwrap();
        assert!(updated.contains("// User shortcuts"));
        assert!(updated.contains("// keep me"));
        assert!(updated.contains("\"ctrl+k ctrl+d\""));

        // Append a new command
        let appended =
            update_keybindings_jsonc(&updated, "workbench.action.zoomReset", "ctrl+numpad0")
                .unwrap();
        assert!(appended.contains("// User shortcuts"));
        assert!(appended.contains("// keep me"));
        let parsed: Vec<Value> = serde_json::from_str(&strip_json_comments(&appended)).unwrap();
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[1]["key"], json!("ctrl+numpad0"));

        // Remove the first command
        let removed =
            update_keybindings_jsonc(&appended, "editor.action.deleteLines", "").unwrap();
        assert!(removed.contains("// User shortcuts"));
        let parsed2: Vec<Value> = serde_json::from_str(&strip_json_comments(&removed)).unwrap();
        assert_eq!(parsed2.len(), 1);
        assert_eq!(parsed2[0]["command"], json!("workbench.action.zoomReset"));
    }

    #[test]
    fn test_reset_first_setting_preserves_header_comments_while_modify_jsonc_keeps_upstream_parity()
    {
        // 1. Raw `jsonc_edit::modify_jsonc` keeps exact upstream `jsonc-parser@3.3.1` parity.
        let upstream_src = "{\n  // c1\n  \"a\": 1,\n  \"b\": 2\n}\n";
        let upstream_out = jsonc_edit::modify_jsonc(
            upstream_src,
            &[jsonc_edit::JsonPathSegment::Key("a".into())],
            None,
            &jsonc_edit::FormattingOptions {
                tab_size: 2,
                insert_spaces: true,
                eol: "\n".to_string(),
            },
        )
        .unwrap();
        assert_eq!(upstream_out, "{\n  \"b\": 2\n}\n");

        // 2. `ConfigurationService::save_setting_to_disk(..., None)` preserves top-of-object
        //    header comments when resetting key 0 (including sole key, BOM, CRLF+tabs, and block comments).
        let dir = std::env::temp_dir().join(format!("rustcode_cfg_hdr_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let cfg = ConfigurationService::new();

        let p1 = dir.join("settings1.json");
        std::fs::write(
            &p1,
            "{\n  // Keep my comment\n  \"editor.fontSize\": 20, // inline\n  \"editor.wordWrap\": \"off\"\n}\n",
        )
        .unwrap();
        cfg.save_setting_to_disk(&p1, "editor.fontSize", None).unwrap();
        let after1 = std::fs::read_to_string(&p1).unwrap();
        assert!(after1.contains("// Keep my comment"), "got:\n{after1}");
        let parsed1: Value = serde_json::from_str(&strip_json_comments(&after1)).unwrap();
        assert!(parsed1.get("editor.fontSize").is_none());
        assert_eq!(parsed1["editor.wordWrap"], json!("off"));

        // Resetting the sole remaining key still preserves the header comment and yields valid JSONC
        cfg.save_setting_to_disk(&p1, "editor.wordWrap", None).unwrap();
        let after_empty = std::fs::read_to_string(&p1).unwrap();
        assert!(after_empty.contains("// Keep my comment"), "got:\n{after_empty}");
        let parsed_empty: Value = serde_json::from_str(&strip_json_comments(&after_empty)).unwrap();
        assert_eq!(parsed_empty, json!({}));

        // BOM + file-level comment + CRLF + tabs + block header comment
        let p2 = dir.join("settings2.json");
        std::fs::write(
            &p2,
            "\u{FEFF}// outer\r\n{\r\n\t/* block header 🚀 */\r\n\t\"a\": 1,\r\n\t\"b\": 2\r\n}\r\n",
        )
        .unwrap();
        cfg.save_setting_to_disk(&p2, "a", None).unwrap();
        let after2 = std::fs::read_to_string(&p2).unwrap();
        assert!(after2.starts_with('\u{FEFF}'));
        assert!(after2.contains("// outer"));
        assert!(after2.contains("/* block header 🚀 */"));
        assert!(after2.contains("\r\n"));
        let parsed2: Value = serde_json::from_str(&strip_json_comments(&after2)).unwrap();
        assert_eq!(parsed2, json!({ "b": 2 }));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_extension_defaults_layering_inspect_and_user_override_priority() {
        let cfg = ConfigurationService::new();

        // User sets an override BEFORE extension defaults are registered
        cfg.update("myExt.enabled", json!(false), ConfigurationTarget::User)
            .unwrap();
        cfg.update("editor.tabSize", json!(8), ConfigurationTarget::User)
            .unwrap();

        let mut props = HashMap::new();
        props.insert("myExt.enabled".to_string(), json!(true));
        props.insert("myExt.delayMs".to_string(), json!(250));
        props.insert("myExt.nested.mode".to_string(), json!("strict"));

        let mut defaults_map = Map::new();
        defaults_map.insert("editor.tabSize".to_string(), json!(2));
        defaults_map.insert("editor.wordWrap".to_string(), json!("on"));
        defaults_map.insert(
            "[markdown]".to_string(),
            json!({ "editor.wordWrap": "on", "editor.quickSuggestions": false }),
        );

        cfg.set_extension_defaults(&props, &defaults_map);

        // Extension defaults take effect where user hasn't overridden
        assert_eq!(cfg.get::<u64>("myExt.delayMs"), Some(250));
        assert_eq!(cfg.get::<String>("myExt.nested.mode").as_deref(), Some("strict"));
        assert_eq!(cfg.get::<String>("editor.wordWrap").as_deref(), Some("on"));
        assert_eq!(
            cfg.get_value("[markdown]").unwrap()["editor.quickSuggestions"],
            json!(false)
        );

        // User overrides STILL win over extension defaults
        assert_eq!(cfg.get::<bool>("myExt.enabled"), Some(false));
        assert_eq!(cfg.get::<u64>("editor.tabSize"), Some(8));

        // inspect() reports extension default as default_value without clobbering user global_value
        let insp_ext = cfg.inspect("myExt.enabled", None);
        assert_eq!(insp_ext.default_value, Some(json!(true)));
        assert_eq!(insp_ext.global_value, Some(json!(false)));

        let insp_tab = cfg.inspect("editor.tabSize", None);
        assert_eq!(insp_tab.default_value, Some(json!(2)));
        assert_eq!(insp_tab.global_value, Some(json!(8)));

        // Built-in defaults untouched for unrelated keys
        assert_eq!(cfg.inspect("editor.fontSize", None).default_value, Some(json!(14)));

        // Resetting user override falls back to extension default
        cfg.reset("myExt.enabled", ConfigurationTarget::User);
        assert_eq!(cfg.get::<bool>("myExt.enabled"), Some(true));

        // register_extension_defaults merges into existing extension_defaults including `[lang]`
        let mut props2 = HashMap::new();
        props2.insert("otherExt.flag".to_string(), json!("yes"));
        let mut defaults_map2 = Map::new();
        defaults_map2.insert(
            "[markdown]".to_string(),
            json!({ "editor.tabSize": 2 }),
        );
        cfg.register_extension_defaults(&props2, &defaults_map2);
        assert_eq!(cfg.get::<u64>("myExt.delayMs"), Some(250));
        assert_eq!(cfg.get::<String>("otherExt.flag").as_deref(), Some("yes"));
        let md_block = cfg.get_value("[markdown]").unwrap();
        assert_eq!(md_block["editor.wordWrap"], json!("on"));
        assert_eq!(md_block["editor.tabSize"], json!(2));

        // set_extension_defaults replaces the previous extension_defaults cleanly
        cfg.set_extension_defaults(&HashMap::new(), &Map::new());
        assert_eq!(cfg.get::<u64>("myExt.delayMs"), None);
        assert_eq!(cfg.get::<String>("editor.wordWrap").as_deref(), Some("off"));
        assert_eq!(cfg.get::<u64>("editor.tabSize"), Some(8));
    }
}
