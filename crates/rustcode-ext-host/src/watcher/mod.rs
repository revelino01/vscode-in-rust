//! Extension Host FileSystemWatcher registry (`vscode.workspace.createFileSystemWatcher`, `M2.3`).

use crate::manifest::glob_match_path;
use crate::rpc::RpcBridge;
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ExtFileWatcherEntry {
    pub id: String,
    pub glob_pattern: String,
    #[serde(default)]
    pub base_uri: Option<String>,
    #[serde(default)]
    pub ignore_create_events: bool,
    #[serde(default)]
    pub ignore_change_events: bool,
    #[serde(default)]
    pub ignore_delete_events: bool,
}

impl ExtFileWatcherEntry {
    /// Returns `true` if this watcher should receive a filesystem event of `change_type`
    /// (`"create"` | `"change"` | `"delete"`) for `uri_or_path`.
    pub fn matches(&self, change_type: &str, uri_or_path: &str) -> bool {
        match change_type {
            "create" if self.ignore_create_events => return false,
            "change" if self.ignore_change_events => return false,
            "delete" if self.ignore_delete_events => return false,
            _ => {}
        }
        let target_norm = normalize_uri_for_glob(uri_or_path);
        let rel_target = if let Some(base) = self.base_uri.as_deref() {
            let base_norm = normalize_uri_for_glob(base).trim_end_matches('/').to_string();
            if !base_norm.is_empty() {
                if let Some(stripped) = strip_base_prefix(&target_norm, &base_norm) {
                    stripped.to_string()
                } else {
                    return false;
                }
            } else {
                target_norm
            }
        } else {
            target_norm
        };

        let pat = self.glob_pattern.trim();
        if pat.is_empty() || pat == "*" || pat == "**/*" || pat == "**" {
            return true;
        }
        glob_match_path(pat, &rel_target)
    }
}

fn strip_base_prefix<'a>(target: &'a str, base: &str) -> Option<&'a str> {
    let stripped = target.strip_prefix(base)?;
    if stripped.is_empty() {
        Some("")
    } else if let Some(rest) = stripped.strip_prefix('/') {
        Some(rest)
    } else {
        None
    }
}

fn normalize_uri_for_glob(raw: &str) -> String {
    let trimmed = raw.trim();
    let without_scheme = if let Some(rest) = trimmed.strip_prefix("file:///") {
        // Preserve leading `/` on Unix paths while leaving Windows drive paths (`C:/...` or `c%3A/...`) clean.
        if has_windows_drive_prefix(rest) {
            rest
        } else {
            &trimmed["file://".len()..]
        }
    } else if let Some(rest) = trimmed.strip_prefix("file://") {
        rest
    } else {
        trimmed
    };
    let mut normalized = without_scheme.replace('\\', "/");
    // Normalize Windows drive letters (`C:/...`, `c%3A/...`, `C%3a/...`) to lowercase `c:/...`
    // so drive-letter casing differences never cause false mismatches.
    let bytes = normalized.as_bytes();
    if bytes.len() >= 4
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b'%'
        && bytes[2] == b'3'
        && (bytes[3] == b'a' || bytes[3] == b'A')
    {
        let drive = (bytes[0] as char).to_ascii_lowercase();
        let rest = &normalized[4..];
        normalized = format!("{}:{}", drive, rest);
    } else if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        let drive = (bytes[0] as char).to_ascii_lowercase();
        let rest = &normalized[1..];
        normalized = format!("{}{}", drive, rest);
    }
    normalized
}

fn has_windows_drive_prefix(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return true;
    }
    bytes.len() >= 4
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b'%'
        && bytes[2] == b'3'
        && (bytes[3] == b'a' || bytes[3] == b'A')
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum ExtFileWatcherEvent {
    WatcherCreated { watcher: ExtFileWatcherEntry },
    WatcherDisposed { id: String },
    FsEventDispatched { watcher_id: String, change_type: String, uri: String },
}

pub type FileWatcherEventListener = Arc<dyn Fn(&ExtFileWatcherEvent) + Send + Sync>;

/// Manages extension `FileSystemWatcher` registrations and forwards OS filesystem changes
/// to matching JS watchers via `workspace.fileSystemWatcherEvent`.
#[derive(Clone, Default)]
pub struct ExtHostFileWatcherManager {
    watchers: Arc<RwLock<HashMap<String, ExtFileWatcherEntry>>>,
    pending_events: Arc<RwLock<Vec<ExtFileWatcherEvent>>>,
    listeners: Arc<RwLock<Vec<FileWatcherEventListener>>>,
    revision: Arc<AtomicU64>,
}

impl ExtHostFileWatcherManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn revision(&self) -> u64 {
        self.revision.load(Ordering::SeqCst)
    }

    pub fn watcher_count(&self) -> usize {
        self.watchers.read().len()
    }

    pub fn list_watchers(&self) -> Vec<ExtFileWatcherEntry> {
        let mut out: Vec<_> = self.watchers.read().values().cloned().collect();
        out.sort_by(|a, b| a.id.cmp(&b.id));
        out
    }

    pub fn get_watcher(&self, id: &str) -> Option<ExtFileWatcherEntry> {
        self.watchers.read().get(id).cloned()
    }

    pub fn matching_watchers(&self, change_type: &str, uri_or_path: &str) -> Vec<ExtFileWatcherEntry> {
        let mut out: Vec<_> = self
            .watchers
            .read()
            .values()
            .filter(|w| w.matches(change_type, uri_or_path))
            .cloned()
            .collect();
        out.sort_by(|a, b| a.id.cmp(&b.id));
        out
    }

    pub fn take_pending_events(&self) -> Vec<ExtFileWatcherEvent> {
        std::mem::take(&mut *self.pending_events.write())
    }

    pub fn on_watcher_event<F>(&self, listener: F)
    where
        F: Fn(&ExtFileWatcherEvent) + Send + Sync + 'static,
    {
        self.listeners.write().push(Arc::new(listener));
    }

    fn emit(&self, event: ExtFileWatcherEvent) {
        self.revision.fetch_add(1, Ordering::SeqCst);
        self.pending_events.write().push(event.clone());
        let listeners = self.listeners.read().clone();
        for listener in listeners {
            listener(&event);
        }
    }

    pub fn clear(&self) {
        self.watchers.write().clear();
        self.revision.fetch_add(1, Ordering::SeqCst);
    }

    /// Emit `workspace.fileSystemWatcherEvent` notifications over `rpc` to every registered
    /// watcher matching `(change_type, uri)`. Returns the number of notified watchers.
    pub fn dispatch_fs_change(&self, rpc: &RpcBridge, change_type: &str, uri: &str) -> usize {
        let matched = self.matching_watchers(change_type, uri);
        let count = matched.len();
        for watcher in matched {
            rpc.notify(
                "workspace.fileSystemWatcherEvent",
                json!({
                    "id": watcher.id,
                    "type": change_type,
                    "uri": uri,
                }),
            );
            self.emit(ExtFileWatcherEvent::FsEventDispatched {
                watcher_id: watcher.id,
                change_type: change_type.to_string(),
                uri: uri.to_string(),
            });
        }
        count
    }

    pub fn handle_rpc_call(&self, method: &str, params: &Value) -> Result<Value, String> {
        match method {
            "workspace.createFileSystemWatcher" => {
                let id = params
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| "Missing 'id' parameter".to_string())?
                    .to_string();

                let (glob_pattern, base_uri) = match params.get("globPattern") {
                    Some(Value::String(s)) => (
                        s.clone(),
                        params
                            .get("baseUri")
                            .and_then(Value::as_str)
                            .map(str::to_string),
                    ),
                    Some(Value::Object(obj)) => {
                        let pat = obj
                            .get("pattern")
                            .and_then(Value::as_str)
                            .unwrap_or("**/*")
                            .to_string();
                        let base = obj
                            .get("baseUri")
                            .or_else(|| obj.get("base"))
                            .and_then(|v| {
                                v.as_str()
                                    .map(str::to_string)
                                    .or_else(|| v.get("path").and_then(Value::as_str).map(str::to_string))
                            })
                            .or_else(|| {
                                params
                                    .get("baseUri")
                                    .and_then(Value::as_str)
                                    .map(str::to_string)
                            });
                        (pat, base)
                    }
                    _ => (
                        params
                            .get("pattern")
                            .and_then(Value::as_str)
                            .unwrap_or("**/*")
                            .to_string(),
                        params
                            .get("baseUri")
                            .and_then(Value::as_str)
                            .map(str::to_string),
                    ),
                };

                let watcher = ExtFileWatcherEntry {
                    id: id.clone(),
                    glob_pattern,
                    base_uri,
                    ignore_create_events: params
                        .get("ignoreCreateEvents")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                    ignore_change_events: params
                        .get("ignoreChangeEvents")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                    ignore_delete_events: params
                        .get("ignoreDeleteEvents")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                };
                self.watchers.write().insert(id.clone(), watcher.clone());
                self.emit(ExtFileWatcherEvent::WatcherCreated { watcher });
                Ok(json!({ "created": true, "id": id }))
            }
            "workspace.disposeFileSystemWatcher" => {
                let id = params
                    .get("id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "Missing 'id' parameter".to_string())?;
                let removed = self.watchers.write().remove(id).is_some();
                self.emit(ExtFileWatcherEvent::WatcherDisposed { id: id.to_string() });
                Ok(json!({ "disposed": removed }))
            }
            _ => Err(format!("Unsupported file watcher RPC method: {method}")),
        }
    }
}
