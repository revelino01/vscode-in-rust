//! Persistent Extension Memento storage (`globalState`, `workspaceState`, `setKeysForSync`)
//! and isolated per-extension storage / log directories (`M2.2`).

use parking_lot::RwLock;
use rustcode_platform::storage::{
    InMemoryStorageBackend, MementoScope, PersistedWorkspaceState, StorageBackend, StorageError,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Root directories for isolated extension storage and logs.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ExtStorageRoots {
    pub global_storage_root: Option<PathBuf>,
    pub workspace_storage_root: Option<PathBuf>,
    pub logs_root: Option<PathBuf>,
}

/// Resolved isolated per-extension storage & log paths passed to `extensions.activate`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ExtStoragePaths {
    pub global_storage_path: PathBuf,
    pub global_storage_uri: String,
    pub storage_path: Option<PathBuf>,
    pub storage_uri: Option<String>,
    pub log_path: PathBuf,
    pub log_uri: String,
}

/// Sanitize an extension identifier so it is always a safe single directory component.
pub fn sanitize_extension_storage_id(ext_id: &str) -> String {
    let trimmed = ext_id.trim().to_ascii_lowercase();
    if trimmed.is_empty() {
        return "unknown-extension".to_string();
    }
    let mut out = String::with_capacity(trimmed.len());
    for ch in trimmed.chars() {
        if ch.is_ascii_alphanumeric() || ch == '.' || ch == '-' || ch == '_' {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    let cleaned = out.trim_matches('.');
    if cleaned.is_empty() || cleaned.contains("..") {
        "unknown-extension".to_string()
    } else {
        cleaned.to_string()
    }
}

/// Deterministic 64-bit FNV-1a hex hash used to isolate per-workspace extension storage directories.
pub fn workspace_storage_hash(workspace_key: &str) -> String {
    let normalized = workspace_key.trim().replace('\\', "/").to_ascii_lowercase();
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in normalized.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

/// Convert a filesystem path into a canonical `file://` URI string.
pub fn path_to_file_uri(path: &Path) -> String {
    let cleaned = rustcode_platform::strip_windows_verbatim_prefix(path.to_path_buf());
    let s = cleaned.to_string_lossy().replace('\\', "/");
    if s.starts_with('/') {
        format!("file://{s}")
    } else {
        format!("file:///{s}")
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct PersistedJsonFileData {
    #[serde(default)]
    recent_workspaces: Vec<PathBuf>,
    #[serde(default)]
    workspace_states: HashMap<String, PersistedWorkspaceState>,
    #[serde(default)]
    global_memento: HashMap<String, HashMap<String, Value>>,
    #[serde(default)]
    workspace_memento: HashMap<String, HashMap<String, HashMap<String, Value>>>,
}

/// Lightweight durable JSON-file-backed `StorageBackend` usable even without the `desktop`
/// SQLite feature (and suitable for cross-restart persistence tests).
#[derive(Debug, Clone)]
pub struct JsonFileStorageBackend {
    file_path: PathBuf,
    data: Arc<RwLock<PersistedJsonFileData>>,
}

impl JsonFileStorageBackend {
    pub fn open(file_path: impl AsRef<Path>) -> Result<Self, StorageError> {
        let path = rustcode_platform::strip_windows_verbatim_prefix(file_path.as_ref().to_path_buf());
        let data = if path.is_file() {
            let raw = std::fs::read_to_string(&path)?;
            serde_json::from_str(&raw).unwrap_or_default()
        } else {
            PersistedJsonFileData::default()
        };
        Ok(Self {
            file_path: path,
            data: Arc::new(RwLock::new(data)),
        })
    }

    pub fn file_path(&self) -> &Path {
        &self.file_path
    }

    fn flush(&self, guard: &PersistedJsonFileData) -> Result<(), StorageError> {
        if let Some(parent) = self.file_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let bytes = serde_json::to_vec_pretty(guard)?;
        let tmp = self.file_path.with_extension("tmp");
        std::fs::write(&tmp, bytes)?;
        if std::fs::rename(&tmp, &self.file_path).is_err() {
            let _ = std::fs::remove_file(&self.file_path);
            std::fs::rename(&tmp, &self.file_path)?;
        }
        Ok(())
    }
}

impl StorageBackend for JsonFileStorageBackend {
    fn recent_workspaces(&self) -> Result<Vec<PathBuf>, StorageError> {
        Ok(self.data.read().recent_workspaces.clone())
    }

    fn add_recent_workspace(&self, path: &Path) -> Result<(), StorageError> {
        let mut guard = self.data.write();
        let pb = path.to_path_buf();
        guard.recent_workspaces.retain(|p| p != &pb);
        guard.recent_workspaces.insert(0, pb);
        self.flush(&guard)
    }

    fn save_workspace_state(
        &self,
        workspace_key: &str,
        state: &PersistedWorkspaceState,
    ) -> Result<(), StorageError> {
        let mut guard = self.data.write();
        guard
            .workspace_states
            .insert(workspace_key.to_string(), state.clone());
        self.flush(&guard)
    }

    fn load_workspace_state(
        &self,
        workspace_key: &str,
    ) -> Result<Option<PersistedWorkspaceState>, StorageError> {
        Ok(self.data.read().workspace_states.get(workspace_key).cloned())
    }

    fn memento_get(
        &self,
        scope: MementoScope,
        ext_id: &str,
        key: &str,
    ) -> Result<Option<Value>, StorageError> {
        let guard = self.data.read();
        let val = match scope {
            MementoScope::Global => guard
                .global_memento
                .get(ext_id)
                .and_then(|m| m.get(key))
                .cloned(),
            MementoScope::Workspace(ws) => guard
                .workspace_memento
                .get(&ws)
                .and_then(|exts| exts.get(ext_id))
                .and_then(|m| m.get(key))
                .cloned(),
        };
        Ok(val)
    }

    fn memento_update(
        &self,
        scope: MementoScope,
        ext_id: &str,
        key: &str,
        value: Option<Value>,
    ) -> Result<(), StorageError> {
        let mut guard = self.data.write();
        match scope {
            MementoScope::Global => {
                let map = guard.global_memento.entry(ext_id.to_string()).or_default();
                if let Some(v) = value {
                    map.insert(key.to_string(), v);
                } else {
                    map.remove(key);
                }
            }
            MementoScope::Workspace(ws) => {
                let map = guard
                    .workspace_memento
                    .entry(ws)
                    .or_default()
                    .entry(ext_id.to_string())
                    .or_default();
                if let Some(v) = value {
                    map.insert(key.to_string(), v);
                } else {
                    map.remove(key);
                }
            }
        }
        self.flush(&guard)
    }

    fn memento_keys(&self, scope: MementoScope, ext_id: &str) -> Result<Vec<String>, StorageError> {
        let guard = self.data.read();
        let mut keys: Vec<String> = match scope {
            MementoScope::Global => guard
                .global_memento
                .get(ext_id)
                .map(|m| m.keys().cloned().collect())
                .unwrap_or_default(),
            MementoScope::Workspace(ws) => guard
                .workspace_memento
                .get(&ws)
                .and_then(|exts| exts.get(ext_id))
                .map(|m| m.keys().cloned().collect())
                .unwrap_or_default(),
        };
        keys.sort();
        Ok(keys)
    }
}

/// Manages extension Memento state (`globalState`, `workspaceState`, `setKeysForSync`)
/// and isolated per-extension storage and log directories.
#[derive(Clone)]
pub struct ExtHostStorageManager {
    backend: Arc<RwLock<Arc<dyn StorageBackend>>>,
    user_data_dir: Arc<RwLock<Option<PathBuf>>>,
    workspace_key: Arc<RwLock<Option<String>>>,
    sync_keys: Arc<RwLock<HashMap<String, Vec<String>>>>,
}

impl Default for ExtHostStorageManager {
    fn default() -> Self {
        Self::new()
    }
}

impl ExtHostStorageManager {
    pub fn new() -> Self {
        Self {
            backend: Arc::new(RwLock::new(Arc::new(InMemoryStorageBackend::new()))),
            user_data_dir: Arc::new(RwLock::new(None)),
            workspace_key: Arc::new(RwLock::new(None)),
            sync_keys: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    pub fn with_storage_backend(self, backend: Arc<dyn StorageBackend>) -> Self {
        self.set_storage_backend(backend);
        self
    }

    pub fn set_storage_backend(&self, backend: Arc<dyn StorageBackend>) {
        *self.backend.write() = backend;
    }

    pub fn storage_backend(&self) -> Arc<dyn StorageBackend> {
        Arc::clone(&*self.backend.read())
    }

    /// Configure durable JSON-file Memento persistence at `path`.
    pub fn with_json_file(self, path: impl AsRef<Path>) -> Result<Self, StorageError> {
        let backend = JsonFileStorageBackend::open(path)?;
        self.set_storage_backend(Arc::new(backend));
        Ok(self)
    }

    /// Configure durable SQLite Memento persistence via `rustcode_platform::SqliteStorageService`.
    #[cfg(feature = "desktop")]
    pub fn with_sqlite_path(self, path: impl AsRef<Path>) -> Result<Self, StorageError> {
        let backend = rustcode_platform::storage::SqliteStorageService::open(path)?;
        self.set_storage_backend(Arc::new(backend));
        Ok(self)
    }

    pub fn with_user_data_dir(self, dir: impl AsRef<Path>) -> Self {
        self.set_user_data_dir(dir);
        self
    }

    pub fn set_user_data_dir(&self, dir: impl AsRef<Path>) {
        let cleaned = rustcode_platform::strip_windows_verbatim_prefix(dir.as_ref().to_path_buf());
        *self.user_data_dir.write() = Some(cleaned);
    }

    pub fn user_data_dir(&self) -> PathBuf {
        if let Some(dir) = self.user_data_dir.read().clone() {
            return dir;
        }
        rustcode_platform::strip_windows_verbatim_prefix(
            std::env::temp_dir().join(format!("rustcode-ext-userdata-{}", std::process::id())),
        )
    }

    pub fn with_workspace_key(self, workspace_key: impl Into<String>) -> Self {
        self.set_workspace_key(Some(workspace_key.into()));
        self
    }

    pub fn set_workspace_key(&self, workspace_key: Option<String>) {
        let cleaned = workspace_key
            .map(|k| k.trim().to_string())
            .filter(|k| !k.is_empty());
        *self.workspace_key.write() = cleaned;
    }

    pub fn workspace_key(&self) -> Option<String> {
        self.workspace_key.read().clone()
    }

    /// Compute the root directories for `globalStorage`, `workspaceStorage/<hash>`, and `logs`.
    pub fn storage_roots(&self) -> ExtStorageRoots {
        let base = self.user_data_dir();
        let global_storage_root = Some(base.join("globalStorage"));
        let workspace_storage_root = self
            .workspace_key()
            .map(|ws| base.join("workspaceStorage").join(workspace_storage_hash(&ws)));
        let logs_root = Some(base.join("logs"));
        ExtStorageRoots {
            global_storage_root,
            workspace_storage_root,
            logs_root,
        }
    }

    /// Compute isolated storage and log directories for `ext_id` (always outside `extPath`).
    pub fn paths_for_extension(&self, ext_id: &str) -> ExtStoragePaths {
        let safe_id = sanitize_extension_storage_id(ext_id);
        let roots = self.storage_roots();
        let global_storage_path = roots
            .global_storage_root
            .unwrap_or_else(|| self.user_data_dir().join("globalStorage"))
            .join(&safe_id);
        let storage_path = roots.workspace_storage_root.map(|r| r.join(&safe_id));
        let log_path = roots
            .logs_root
            .unwrap_or_else(|| self.user_data_dir().join("logs"))
            .join(&safe_id);

        ExtStoragePaths {
            global_storage_uri: path_to_file_uri(&global_storage_path),
            global_storage_path,
            storage_uri: storage_path.as_deref().map(path_to_file_uri),
            storage_path,
            log_uri: path_to_file_uri(&log_path),
            log_path,
        }
    }

    /// Compute and create isolated directories for `ext_id` on disk.
    pub fn ensure_paths_for_extension(&self, ext_id: &str) -> Result<ExtStoragePaths, String> {
        let paths = self.paths_for_extension(ext_id);
        std::fs::create_dir_all(&paths.global_storage_path)
            .map_err(|e| format!("Failed creating globalStorage dir: {e}"))?;
        if let Some(ws_dir) = &paths.storage_path {
            std::fs::create_dir_all(ws_dir)
                .map_err(|e| format!("Failed creating workspaceStorage dir: {e}"))?;
        }
        std::fs::create_dir_all(&paths.log_path)
            .map_err(|e| format!("Failed creating logs dir: {e}"))?;
        Ok(paths)
    }

    fn resolve_scope(&self, scope: &str) -> MementoScope {
        if scope.eq_ignore_ascii_case("workspace") {
            let ws = self
                .workspace_key()
                .unwrap_or_else(|| "default-workspace".to_string());
            MementoScope::Workspace(ws)
        } else {
            MementoScope::Global
        }
    }

    pub fn get_state(&self, ext_id: &str, scope: &str) -> Result<Map<String, Value>, String> {
        let trimmed_ext = ext_id.trim();
        if trimmed_ext.is_empty() {
            return Ok(Map::new());
        }
        let backend = self.storage_backend();
        let memento_scope = self.resolve_scope(scope);
        let keys = backend
            .memento_keys(memento_scope.clone(), trimmed_ext)
            .map_err(|e| format!("STORAGE_ERROR: {e}"))?;
        let mut out = Map::new();
        for key in keys {
            if let Some(val) = backend
                .memento_get(memento_scope.clone(), trimmed_ext, &key)
                .map_err(|e| format!("STORAGE_ERROR: {e}"))?
            {
                out.insert(key, val);
            }
        }
        Ok(out)
    }

    pub fn update_state(
        &self,
        ext_id: &str,
        scope: &str,
        key: &str,
        value: Option<Value>,
    ) -> Result<(), String> {
        let trimmed_ext = ext_id.trim();
        let trimmed_key = key.trim();
        if trimmed_ext.is_empty() || trimmed_key.is_empty() {
            return Err("INVALID_PARAMS: extensionId and key are required".to_string());
        }
        let backend = self.storage_backend();
        let memento_scope = self.resolve_scope(scope);
        backend
            .memento_update(memento_scope, trimmed_ext, trimmed_key, value)
            .map_err(|e| format!("STORAGE_ERROR: {e}"))
    }

    pub fn set_keys_for_sync(&self, ext_id: &str, keys: Vec<String>) {
        let trimmed = ext_id.trim().to_string();
        if trimmed.is_empty() {
            return;
        }
        let mut deduped = Vec::new();
        for k in keys {
            if !k.is_empty() && !deduped.contains(&k) {
                deduped.push(k);
            }
        }
        self.sync_keys.write().insert(trimmed, deduped);
    }

    pub fn keys_for_sync(&self, ext_id: &str) -> Vec<String> {
        self.sync_keys
            .read()
            .get(ext_id.trim())
            .cloned()
            .unwrap_or_default()
    }

    /// Build the storage fields (`globalState`, `workspaceState`, isolated `globalStoragePath`/Uri,
    /// `storagePath`/Uri, `logPath`/Uri) injected into `extensions.activate`.
    pub fn activation_storage_payload(&self, ext_id: &str) -> Map<String, Value> {
        let mut payload = Map::new();
        let paths = self
            .ensure_paths_for_extension(ext_id)
            .unwrap_or_else(|_| self.paths_for_extension(ext_id));

        payload.insert(
            "globalStoragePath".to_string(),
            Value::String(paths.global_storage_path.to_string_lossy().into_owned()),
        );
        payload.insert(
            "globalStorageUri".to_string(),
            Value::String(paths.global_storage_uri),
        );
        if let Some(ws_path) = paths.storage_path {
            payload.insert(
                "storagePath".to_string(),
                Value::String(ws_path.to_string_lossy().into_owned()),
            );
        }
        if let Some(ws_uri) = paths.storage_uri {
            payload.insert("storageUri".to_string(), Value::String(ws_uri));
        }
        payload.insert(
            "logPath".to_string(),
            Value::String(paths.log_path.to_string_lossy().into_owned()),
        );
        payload.insert("logUri".to_string(), Value::String(paths.log_uri));

        if let Ok(global_state) = self.get_state(ext_id, "global") {
            payload.insert("globalState".to_string(), Value::Object(global_state));
        }
        if let Ok(ws_state) = self.get_state(ext_id, "workspace") {
            payload.insert("workspaceState".to_string(), Value::Object(ws_state));
        }
        payload
    }

    pub fn handle_rpc_call(&self, method: &str, params: &Value) -> Result<Value, String> {
        match method {
            "storage.getState" => {
                let ext_id = params
                    .get("extensionId")
                    .or_else(|| params.get("id"))
                    .and_then(Value::as_str)
                    .ok_or_else(|| "Missing 'extensionId' parameter".to_string())?;
                let scope = params
                    .get("scope")
                    .and_then(Value::as_str)
                    .unwrap_or("global");
                let state = self.get_state(ext_id, scope)?;
                Ok(Value::Object(state))
            }
            "storage.updateState" => {
                let ext_id = params
                    .get("extensionId")
                    .or_else(|| params.get("id"))
                    .and_then(Value::as_str)
                    .ok_or_else(|| "Missing 'extensionId' parameter".to_string())?;
                let scope = params
                    .get("scope")
                    .and_then(Value::as_str)
                    .unwrap_or("global");
                let key = params
                    .get("key")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "Missing 'key' parameter".to_string())?;
                let is_delete = params
                    .get("delete")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let value = if is_delete {
                    None
                } else {
                    params.get("value").cloned()
                };
                self.update_state(ext_id, scope, key, value)?;
                Ok(json!({ "saved": true }))
            }
            "storage.setKeysForSync" => {
                let ext_id = params
                    .get("extensionId")
                    .or_else(|| params.get("id"))
                    .and_then(Value::as_str)
                    .ok_or_else(|| "Missing 'extensionId' parameter".to_string())?;
                let keys: Vec<String> = params
                    .get("keys")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|v| v.as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default();
                self.set_keys_for_sync(ext_id, keys);
                Ok(json!({ "recorded": true }))
            }
            _ => Err(format!("Unsupported storage RPC method: {method}")),
        }
    }
}
