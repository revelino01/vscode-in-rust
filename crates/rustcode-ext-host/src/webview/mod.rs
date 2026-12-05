//! Extension Host Webview and Custom Editor management and bidirectional message bridge.

use crate::rpc::RpcBridge;
use parking_lot::RwLock;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

fn deserialize_local_resource_roots<'de, D>(deserializer: D) -> Result<Vec<PathBuf>, D::Error>
where
    D: Deserializer<'de>,
{
    let items: Option<Vec<Value>> = Option::deserialize(deserializer)?;
    let Some(items) = items else {
        return Ok(Vec::new());
    };
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let raw = match item {
            Value::String(s) => Some(s),
            Value::Object(ref map) => map
                .get("fsPath")
                .or_else(|| map.get("path"))
                .and_then(|v| v.as_str())
                .map(str::to_string),
            _ => None,
        };
        if let Some(s) = raw.filter(|s| !s.trim().is_empty()) {
            let path = if rustcode_platform::is_file_uri(&s) {
                rustcode_platform::file_uri_to_path(&s)
            } else {
                PathBuf::from(s)
            };
            out.push(rustcode_platform::strip_windows_verbatim_prefix(path));
        }
    }
    Ok(out)
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct WebviewOptions {
    #[serde(default)]
    pub enable_scripts: bool,
    #[serde(default, deserialize_with = "deserialize_local_resource_roots")]
    pub local_resource_roots: Vec<PathBuf>,
}

fn has_raw_traversal_segment(raw: &str) -> bool {
    let lower = raw.to_ascii_lowercase();
    for seg in lower.split(['/', '\\']) {
        let decoded = seg.replace("%2e", ".");
        if decoded == ".." {
            return true;
        }
    }
    false
}

fn percent_decode_utf8(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let h1 = (bytes[i + 1] as char).to_digit(16);
            let h2 = (bytes[i + 2] as char).to_digit(16);
            if let (Some(d1), Some(d2)) = (h1, h2) {
                out.push(((d1 << 4) | d2) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn strip_webview_uri_prefix(raw: &str) -> Option<String> {
    for prefix in ["rustcode-webview://", "vscode-webview://"] {
        if raw
            .get(..prefix.len())
            .is_some_and(|scheme| scheme.eq_ignore_ascii_case(prefix))
        {
            let rest = &raw[prefix.len()..];
            // Expect `<authority>/<path...>[?query][#fragment]`
            let slash = rest.find('/')?;
            let path_with_query = &rest[slash..];
            let path_part = path_with_query
                .split(['?', '#'])
                .next()
                .unwrap_or(path_with_query);
            return Some(format!("file://{}", path_part));
        }
    }
    None
}

fn contains_encoded_traversal(raw: &str) -> bool {
    if has_raw_traversal_segment(raw) {
        return true;
    }
    let mut cur = raw.to_string();
    for _ in 0..4 {
        let next = percent_decode_utf8(&cur);
        if next.contains('\0') || has_raw_traversal_segment(&next) {
            return true;
        }
        if next == cur {
            break;
        }
        cur = next;
    }
    false
}

fn canonicalize_existing_ancestor_checked(path: &Path) -> Result<(PathBuf, Vec<std::ffi::OsString>), String> {
    let mut suffix = Vec::new();
    let mut cur = path;
    loop {
        match std::fs::symlink_metadata(cur) {
            Ok(_) => {
                let canon = std::fs::canonicalize(cur).map_err(|e| {
                    format!(
                        "EACCES: Webview resource path '{}' could not be canonicalized (possible broken symlink): {}",
                        cur.display(),
                        e
                    )
                })?;
                let canon = rustcode_platform::strip_windows_verbatim_prefix(canon);
                return Ok((canon, suffix));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => match (cur.file_name(), cur.parent()) {
                (Some(name), Some(parent)) => {
                    suffix.push(name.to_os_string());
                    cur = parent;
                }
                _ => {
                    return Err(format!(
                        "EACCES: Webview resource path '{}' has no existing root",
                        path.display()
                    ))
                }
            },
            Err(e) => {
                return Err(format!(
                    "EACCES: Failed to inspect webview resource path '{}': {}",
                    cur.display(),
                    e
                ))
            }
        }
    }
}

/// Resolve and sandbox a webview local resource path or URI (`file://`, `rustcode-webview://`,
/// or filesystem path) against `local_resource_roots`.
///
/// Enforces VS Code security invariants:
/// - Empty `local_resource_roots` forbids all local resource access.
/// - Rejects NUL bytes, non-local schemes, `..` / `%2e%2e` traversal segments, and ADS `:`.
/// - Canonicalizes both roots and targets, rejecting symlink/junction escapes outside roots.
pub fn resolve_webview_local_resource(raw_path_or_uri: &str, roots: &[PathBuf]) -> Result<PathBuf, String> {
    let trimmed = raw_path_or_uri.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err("EINVAL: Invalid empty or NUL webview resource path".to_string());
    }
    let decoded_probe = percent_decode_utf8(trimmed);
    if decoded_probe.contains('\0') || contains_encoded_traversal(trimmed) {
        return Err(format!(
            "EACCES: Webview resource '{}' rejected due to path traversal",
            trimmed
        ));
    }

    let candidate_path = if let Some(file_uri) = strip_webview_uri_prefix(trimmed) {
        rustcode_platform::file_uri_to_path(&file_uri)
    } else if rustcode_platform::is_file_uri(trimmed) {
        rustcode_platform::file_uri_to_path(trimmed)
    } else if trimmed.contains("://") {
        return Err(format!(
            "EACCES: Unsupported URI scheme in local webview resource '{}'",
            trimmed
        ));
    } else {
        PathBuf::from(trimmed)
    };
    let candidate_path = rustcode_platform::strip_windows_verbatim_prefix(candidate_path);

    if candidate_path
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return Err(format!(
            "EACCES: Webview resource '{}' rejected due to parent directory traversal",
            candidate_path.display()
        ));
    }
    for comp in candidate_path.components() {
        if let Component::Normal(seg) = comp {
            if seg.to_string_lossy().contains(':') {
                return Err(format!(
                    "EACCES: Webview resource '{}' contains disallowed colon/ADS character",
                    candidate_path.display()
                ));
            }
        }
    }
    if !candidate_path.is_absolute() {
        return Err(format!(
            "EACCES: Webview resource '{}' must be an absolute path",
            candidate_path.display()
        ));
    }

    if roots.is_empty() {
        return Err("EACCES: Webview localResourceRoots is empty; local resources are blocked".to_string());
    }

    let mut canonical_roots = Vec::new();
    for root in roots {
        let abs_root = if root.is_absolute() {
            root.clone()
        } else {
            std::env::current_dir()
                .map(|cwd| cwd.join(root))
                .unwrap_or_else(|_| root.clone())
        };
        if let Ok(canon) = std::fs::canonicalize(&abs_root) {
            canonical_roots.push(rustcode_platform::strip_windows_verbatim_prefix(canon));
        }
    }
    if canonical_roots.is_empty() {
        return Err("EACCES: No readable directories in Webview localResourceRoots".to_string());
    }

    let (canon_base, suffix) = canonicalize_existing_ancestor_checked(&candidate_path)?;
    let mut resolved = canon_base;
    for seg in suffix.into_iter().rev() {
        resolved.push(seg);
    }
    if canonical_roots
        .iter()
        .any(|root| rustcode_platform::path_starts_with(&resolved, root))
    {
        Ok(resolved)
    } else {
        Err(format!(
            "EACCES: Webview resource '{}' escapes localResourceRoots",
            candidate_path.display()
        ))
    }
}

/// Convert a local filesystem path into a canonical `rustcode-webview://local/...` URI
/// after verifying it lies within `roots`.
pub fn path_to_webview_uri(raw_path_or_uri: &str, roots: &[PathBuf]) -> Result<String, String> {
    let resolved = resolve_webview_local_resource(raw_path_or_uri, roots)?;
    let file_uri = rustcode_platform::path_to_file_uri(&resolved);
    let path_part = file_uri
        .strip_prefix("file://")
        .unwrap_or(file_uri.as_str());
    Ok(format!("rustcode-webview://local{}", path_part))
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WebviewPanelState {
    pub id: String,
    pub view_type: String,
    pub title: String,
    pub html: String,
    pub options: WebviewOptions,
    pub is_disposed: bool,
}

pub type WebviewMessageListener = Arc<dyn Fn(Value) + Send + Sync>;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum WebviewEvent {
    PanelCreated {
        id: String,
        view_type: String,
        title: String,
    },
    HtmlUpdated {
        id: String,
        html: String,
    },
    PanelDisposed {
        id: String,
    },
    PanelRevealed {
        id: String,
        view_column: Option<i32>,
    },
    MessagePosted {
        id: String,
        message: Value,
    },
}

pub type WebviewEventListener = Arc<dyn Fn(&WebviewEvent) + Send + Sync>;

/// Registration record for `vscode.window.registerWebviewPanelSerializer`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct WebviewPanelSerializerInfo {
    pub view_type: String,
}

/// Serializable snapshot of a webview panel and its persisted `vscode.setState` value.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SerializedWebviewPanel {
    pub id: String,
    pub view_type: String,
    pub title: String,
    #[serde(default)]
    pub state: Value,
    #[serde(default)]
    pub options: WebviewOptions,
    #[serde(default)]
    pub retain_context_when_hidden: bool,
}

/// Supplemental lifecycle events for serializers, persisted state, ready handshakes,
/// and `retainContextWhenHidden` (kept separate from [`WebviewEvent`] for wire compatibility).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum WebviewLifecycleEvent {
    SerializerRegistered {
        view_type: String,
    },
    SerializerUnregistered {
        view_type: String,
    },
    StateUpdated {
        id: String,
        state: Value,
    },
    PanelReady {
        id: String,
        flushed_messages: usize,
    },
    RetainContextChanged {
        id: String,
        retain_context_when_hidden: bool,
    },
}

/// Persistent JSON-serializable store for webview panel states across reload.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct WebviewStatePersistenceStore {
    #[serde(default)]
    pub panels: Vec<SerializedWebviewPanel>,
}

impl WebviewStatePersistenceStore {
    pub fn to_json_pretty(&self) -> Result<String, String> {
        serde_json::to_string_pretty(self)
            .map_err(|e| format!("Failed to serialize webview persistence store: {e}"))
    }

    pub fn from_json(raw: &str) -> Result<Self, String> {
        if raw.trim().is_empty() {
            return Ok(Self::default());
        }
        serde_json::from_str(raw)
            .map_err(|e| format!("Failed to deserialize webview persistence store: {e}"))
    }

    pub fn save_to_file(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("Failed to create webview state dir '{}': {e}", parent.display()))?;
        }
        let json = self.to_json_pretty()?;
        std::fs::write(path, json)
            .map_err(|e| format!("Failed to write webview state file '{}': {e}", path.display()))
    }

    pub fn load_from_file(path: &Path) -> Result<Self, String> {
        match std::fs::read_to_string(path) {
            Ok(raw) => Self::from_json(&raw),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(format!(
                "Failed to read webview state file '{}': {e}",
                path.display()
            )),
        }
    }
}

#[derive(Clone, Default)]
pub struct ExtHostWebviewManager {
    panels: Arc<RwLock<HashMap<String, WebviewPanelState>>>,
    // Listeners for messages arriving from webview into ext-host
    inbound_listeners: Arc<RwLock<HashMap<String, Vec<WebviewMessageListener>>>>,
    // Buffered messages arriving from webview into ext-host (for polling/RPC consumers)
    inbound_messages: Arc<RwLock<HashMap<String, Vec<Value>>>>,
    // Listeners for messages posted from ext-host out to webview
    outbound_listeners: Arc<RwLock<HashMap<String, Vec<WebviewMessageListener>>>>,
    event_listeners: Arc<RwLock<Vec<WebviewEventListener>>>,
    pending_events: Arc<RwLock<Vec<WebviewEvent>>>,
    pending_lifecycle_events: Arc<RwLock<Vec<WebviewLifecycleEvent>>>,
    pending_title_updates: Arc<RwLock<Vec<(String, String)>>>,
    retain_context: Arc<RwLock<HashMap<String, bool>>>,
    panel_states: Arc<RwLock<HashMap<String, Value>>>,
    serializers: Arc<RwLock<HashMap<String, WebviewPanelSerializerInfo>>>,
    ready_panels: Arc<RwLock<std::collections::HashSet<String>>>,
    queued_outbound: Arc<RwLock<HashMap<String, Vec<Value>>>>,
    revision: Arc<AtomicU64>,
}

impl ExtHostWebviewManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn revision(&self) -> u64 {
        self.revision.load(Ordering::SeqCst)
    }

    pub fn take_pending_events(&self) -> Vec<WebviewEvent> {
        std::mem::take(&mut *self.pending_events.write())
    }

    pub fn take_pending_title_updates(&self) -> Vec<(String, String)> {
        std::mem::take(&mut *self.pending_title_updates.write())
    }

    pub fn take_lifecycle_events(&self) -> Vec<WebviewLifecycleEvent> {
        std::mem::take(&mut *self.pending_lifecycle_events.write())
    }

    fn emit_lifecycle(&self, event: WebviewLifecycleEvent) {
        self.revision.fetch_add(1, Ordering::SeqCst);
        self.pending_lifecycle_events.write().push(event);
    }

    pub fn set_retain_context_when_hidden(&self, id: &str, retain: bool) {
        self.retain_context.write().insert(id.to_string(), retain);
        self.emit_lifecycle(WebviewLifecycleEvent::RetainContextChanged {
            id: id.to_string(),
            retain_context_when_hidden: retain,
        });
    }

    pub fn retain_context_when_hidden(&self, id: &str) -> bool {
        self.retain_context.read().get(id).copied().unwrap_or(false)
    }

    pub fn set_persisted_state(&self, id: &str, state: Value) -> Result<(), String> {
        let guard = self.panels.read();
        let panel = guard
            .get(id)
            .ok_or_else(|| format!("Webview panel '{}' not found", id))?;
        if panel.is_disposed {
            return Err(format!("Webview panel '{}' is disposed", id));
        }
        drop(guard);
        self.panel_states.write().insert(id.to_string(), state.clone());
        self.emit_lifecycle(WebviewLifecycleEvent::StateUpdated {
            id: id.to_string(),
            state,
        });
        Ok(())
    }

    pub fn get_persisted_state(&self, id: &str) -> Option<Value> {
        self.panel_states.read().get(id).cloned()
    }

    pub fn clear_persisted_state(&self, id: &str) -> Option<Value> {
        self.panel_states.write().remove(id)
    }

    pub fn register_panel_serializer(&self, view_type: &str) -> WebviewPanelSerializerInfo {
        let info = WebviewPanelSerializerInfo {
            view_type: view_type.to_string(),
        };
        self.serializers
            .write()
            .insert(view_type.to_string(), info.clone());
        self.emit_lifecycle(WebviewLifecycleEvent::SerializerRegistered {
            view_type: view_type.to_string(),
        });
        info
    }

    pub fn unregister_panel_serializer(&self, view_type: &str) -> bool {
        let removed = self.serializers.write().remove(view_type).is_some();
        if removed {
            self.emit_lifecycle(WebviewLifecycleEvent::SerializerUnregistered {
                view_type: view_type.to_string(),
            });
        }
        removed
    }

    pub fn has_panel_serializer(&self, view_type: &str) -> bool {
        self.serializers.read().contains_key(view_type)
    }

    pub fn list_panel_serializers(&self) -> Vec<WebviewPanelSerializerInfo> {
        let mut out: Vec<_> = self.serializers.read().values().cloned().collect();
        out.sort_by(|a, b| a.view_type.cmp(&b.view_type));
        out
    }

    /// Export all active webview panels that have persisted state or a registered serializer.
    pub fn export_persistence_store(&self) -> WebviewStatePersistenceStore {
        let panels = self.panels.read();
        let states = self.panel_states.read();
        let retain = self.retain_context.read();
        let serializers = self.serializers.read();
        let mut out = Vec::new();
        for panel in panels.values() {
            if panel.is_disposed {
                continue;
            }
            let has_state = states.contains_key(&panel.id);
            let has_ser = serializers.contains_key(&panel.view_type);
            if has_state || has_ser {
                out.push(SerializedWebviewPanel {
                    id: panel.id.clone(),
                    view_type: panel.view_type.clone(),
                    title: panel.title.clone(),
                    state: states.get(&panel.id).cloned().unwrap_or(Value::Null),
                    options: panel.options.clone(),
                    retain_context_when_hidden: retain.get(&panel.id).copied().unwrap_or(false),
                });
            }
        }
        out.sort_by(|a, b| a.id.cmp(&b.id));
        WebviewStatePersistenceStore { panels: out }
    }

    /// Recreate panel shells and restore persisted `vscode.getState()` payloads after reload.
    pub fn restore_from_persistence_store(
        &self,
        store: &WebviewStatePersistenceStore,
    ) -> Vec<SerializedWebviewPanel> {
        let mut restored = Vec::new();
        for entry in &store.panels {
            self.create_panel(
                &entry.id,
                &entry.view_type,
                &entry.title,
                entry.options.clone(),
            );
            if entry.retain_context_when_hidden {
                self.set_retain_context_when_hidden(&entry.id, true);
            }
            if !entry.state.is_null() {
                let _ = self.set_persisted_state(&entry.id, entry.state.clone());
            }
            restored.push(entry.clone());
        }
        restored
    }

    /// Ask a registered JS `WebviewPanelSerializer` to revive a panel with its saved state.
    pub async fn request_deserialize_webview_panel(
        &self,
        rpc_bridge: &RpcBridge,
        view_type: &str,
        panel_id: &str,
        title: &str,
        state: &Value,
    ) -> Result<Value, String> {
        if !self.has_panel_serializer(view_type) {
            return Err(format!(
                "No WebviewPanelSerializer registered for viewType '{view_type}'"
            ));
        }
        rpc_bridge
            .request(
                "window.deserializeWebviewPanel",
                json!({
                    "viewType": view_type,
                    "id": panel_id,
                    "title": title,
                    "state": state,
                }),
                std::time::Duration::from_millis(1000),
            )
            .await
    }

    /// Mark a panel's page ready (`__rustcode_ready`) and flush any queued outbound messages FIFO.
    pub fn mark_panel_ready(&self, id: &str) -> Result<Vec<Value>, String> {
        {
            let guard = self.panels.read();
            let panel = guard
                .get(id)
                .ok_or_else(|| format!("Webview panel '{}' not found", id))?;
            if panel.is_disposed {
                return Err(format!("Webview panel '{}' is disposed", id));
            }
        }
        self.ready_panels.write().insert(id.to_string());
        let queued = self.queued_outbound.write().remove(id).unwrap_or_default();
        for msg in &queued {
            self.post_message_to_webview(id, msg.clone())?;
        }
        self.emit_lifecycle(WebviewLifecycleEvent::PanelReady {
            id: id.to_string(),
            flushed_messages: queued.len(),
        });
        Ok(queued)
    }

    /// Clear ready status (e.g. on HTML reload or non-retained hide).
    pub fn reset_panel_ready(&self, id: &str) {
        self.ready_panels.write().remove(id);
    }

    pub fn is_panel_ready(&self, id: &str) -> bool {
        self.ready_panels.read().contains(id)
    }

    pub fn queued_message_count(&self, id: &str) -> usize {
        self.queued_outbound
            .read()
            .get(id)
            .map_or(0, Vec::len)
    }

    /// Post a message to a panel if ready, or queue it in FIFO order until `mark_panel_ready`.
    pub fn post_message_when_ready(&self, id: &str, message: Value) -> Result<bool, String> {
        {
            let guard = self.panels.read();
            let panel = guard
                .get(id)
                .ok_or_else(|| format!("Webview panel '{}' not found", id))?;
            if panel.is_disposed {
                return Err(format!("Webview panel '{}' is disposed", id));
            }
        }
        if self.is_panel_ready(id) {
            self.post_message_to_webview(id, message)?;
            Ok(true)
        } else {
            self.queued_outbound
                .write()
                .entry(id.to_string())
                .or_default()
                .push(message);
            Ok(false)
        }
    }

    pub fn on_webview_event<F>(&self, listener: F)
    where
        F: Fn(&WebviewEvent) + Send + Sync + 'static,
    {
        self.event_listeners.write().push(Arc::new(listener));
    }

    fn emit_event(&self, event: WebviewEvent) {
        self.revision.fetch_add(1, Ordering::SeqCst);
        self.pending_events.write().push(event.clone());
        let listeners = self.event_listeners.read().clone();
        for listener in listeners {
            listener(&event);
        }
    }

    pub fn create_panel(
        &self,
        id: &str,
        view_type: &str,
        title: &str,
        options: WebviewOptions,
    ) -> WebviewPanelState {
        let state = WebviewPanelState {
            id: id.to_string(),
            view_type: view_type.to_string(),
            title: title.to_string(),
            html: String::new(),
            options,
            is_disposed: false,
        };
        self.panels.write().insert(id.to_string(), state.clone());
        self.emit_event(WebviewEvent::PanelCreated {
            id: id.to_string(),
            view_type: view_type.to_string(),
            title: title.to_string(),
        });
        state
    }

    pub fn dispose_panel(&self, id: &str) -> bool {
        let mut guard = self.panels.write();
        if let Some(panel) = guard.get_mut(id) {
            if panel.is_disposed {
                return false;
            }
            panel.is_disposed = true;
            drop(guard);
            self.ready_panels.write().remove(id);
            self.queued_outbound.write().remove(id);
            self.retain_context.write().remove(id);
            self.panel_states.write().remove(id);
            self.emit_event(WebviewEvent::PanelDisposed { id: id.to_string() });
            true
        } else {
            false
        }
    }

    pub fn set_html(&self, id: &str, html: &str) -> bool {
        let mut guard = self.panels.write();
        if let Some(panel) = guard.get_mut(id) {
            if panel.is_disposed {
                return false;
            }
            panel.html = html.to_string();
            drop(guard);
            self.emit_event(WebviewEvent::HtmlUpdated {
                id: id.to_string(),
                html: html.to_string(),
            });
            true
        } else {
            false
        }
    }

    pub fn get_panel(&self, id: &str) -> Option<WebviewPanelState> {
        self.panels.read().get(id).cloned()
    }

    pub fn list_active_panels(&self) -> Vec<WebviewPanelState> {
        self.panels
            .read()
            .values()
            .filter(|p| !p.is_disposed)
            .cloned()
            .collect()
    }

    /// Ext-host posts a message to the Webview.
    pub fn post_message_to_webview(&self, id: &str, message: Value) -> Result<(), String> {
        let guard = self.panels.read();
        let panel = guard.get(id).ok_or_else(|| format!("Webview panel '{}' not found", id))?;
        if panel.is_disposed {
            return Err(format!("Webview panel '{}' is disposed", id));
        }
        drop(guard);

        let listeners = self.outbound_listeners.read();
        if let Some(cbs) = listeners.get(id) {
            for cb in cbs {
                cb(message.clone());
            }
        }
        drop(listeners);
        self.emit_event(WebviewEvent::MessagePosted {
            id: id.to_string(),
            message,
        });
        Ok(())
    }

    /// Webview receives a message and sends it to the Ext-host.
    pub fn receive_message_from_webview(&self, id: &str, message: Value) -> Result<(), String> {
        let guard = self.panels.read();
        let panel = guard.get(id).ok_or_else(|| format!("Webview panel '{}' not found", id))?;
        if panel.is_disposed {
            return Err(format!("Webview panel '{}' is disposed", id));
        }
        drop(guard);

        self.inbound_messages
            .write()
            .entry(id.to_string())
            .or_default()
            .push(message.clone());

        let listeners = self.inbound_listeners.read().get(id).cloned();
        if let Some(cbs) = listeners {
            for cb in cbs {
                cb(message.clone());
            }
        }
        Ok(())
    }

    /// Drain buffered messages sent from the webview to the extension host.
    pub fn take_inbound_messages(&self, id: &str) -> Vec<Value> {
        self.inbound_messages
            .write()
            .remove(id)
            .unwrap_or_default()
    }

    /// Subscribe to messages coming from webview to ext-host.
    pub fn on_did_receive_message<F>(&self, id: &str, listener: F)
    where
        F: Fn(Value) + Send + Sync + 'static,
    {
        self.inbound_listeners
            .write()
            .entry(id.to_string())
            .or_default()
            .push(Arc::new(listener));
    }

    /// Subscribe to messages going out from ext-host to webview.
    pub fn on_post_message<F>(&self, id: &str, listener: F)
    where
        F: Fn(Value) + Send + Sync + 'static,
    {
        self.outbound_listeners
            .write()
            .entry(id.to_string())
            .or_default()
            .push(Arc::new(listener));
    }

    /// Resolve and validate a local resource path/URI for `panel_id` against its `localResourceRoots`.
    pub fn resolve_local_resource(&self, panel_id: &str, path_or_uri: &str) -> Result<PathBuf, String> {
        let roots = {
            let guard = self.panels.read();
            let panel = guard
                .get(panel_id)
                .ok_or_else(|| format!("Webview panel '{}' not found", panel_id))?;
            if panel.is_disposed {
                return Err(format!("Webview panel '{}' is disposed", panel_id));
            }
            panel.options.local_resource_roots.clone()
        };
        resolve_webview_local_resource(path_or_uri, &roots)
    }

    /// Map a validated local resource path/URI to a `rustcode-webview://local/...` URI for `panel_id`.
    pub fn as_webview_uri(&self, panel_id: &str, path_or_uri: &str) -> Result<String, String> {
        let roots = {
            let guard = self.panels.read();
            let panel = guard
                .get(panel_id)
                .ok_or_else(|| format!("Webview panel '{}' not found", panel_id))?;
            if panel.is_disposed {
                return Err(format!("Webview panel '{}' is disposed", panel_id));
            }
            panel.options.local_resource_roots.clone()
        };
        path_to_webview_uri(path_or_uri, &roots)
    }

    /// Dispatch RPC calls from JavaScript ext-host bridge.
    pub fn handle_rpc_call(&self, method: &str, params: Value) -> Result<Value, String> {
        match method {
            "window.createWebviewPanel" => {
                let id = params
                    .get("id")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .ok_or("Missing or empty id")?;
                let view_type = params
                    .get("viewType")
                    .and_then(|v| v.as_str())
                    .unwrap_or("customWebview");
                let title = params
                    .get("title")
                    .and_then(|v| v.as_str())
                    .unwrap_or("Webview");
                let options: WebviewOptions = match params.get("options") {
                    Some(v) if !v.is_null() => serde_json::from_value(v.clone())
                        .map_err(|e| format!("Invalid webview options: {}", e))?,
                    _ => WebviewOptions::default(),
                };

                let retain_context = params
                    .get("options")
                    .and_then(|o| o.get("retainContextWhenHidden"))
                    .and_then(|v| v.as_bool())
                    .or_else(|| {
                        params
                            .get("panelOptions")
                            .and_then(|o| o.get("retainContextWhenHidden"))
                            .and_then(|v| v.as_bool())
                    })
                    .unwrap_or(false);

                let state = self.create_panel(id, view_type, title, options);
                if retain_context {
                    self.set_retain_context_when_hidden(id, true);
                }
                serde_json::to_value(state).map_err(|e| e.to_string())
            }
            "window.setWebviewHtml" => {
                let id = params
                    .get("id")
                    .and_then(|v| v.as_str())
                    .ok_or("Missing id")?;
                let html = params
                    .get("html")
                    .and_then(|v| v.as_str())
                    .ok_or("Missing html")?;
                {
                    let mut guard = self.panels.write();
                    let panel = guard
                        .get_mut(id)
                        .ok_or_else(|| format!("Webview panel '{}' not found", id))?;
                    if panel.is_disposed {
                        return Err(format!("Webview panel '{}' is disposed", id));
                    }
                    panel.html = html.to_string();
                }
                self.emit_event(WebviewEvent::HtmlUpdated {
                    id: id.to_string(),
                    html: html.to_string(),
                });
                Ok(Value::Bool(true))
            }
            "window.setWebviewTitle" => {
                let id = params
                    .get("id")
                    .and_then(|v| v.as_str())
                    .ok_or("Missing id")?;
                let title = params
                    .get("title")
                    .and_then(|v| v.as_str())
                    .ok_or("Missing title")?;
                {
                    let mut guard = self.panels.write();
                    let panel = guard
                        .get_mut(id)
                        .ok_or_else(|| format!("Webview panel '{}' not found", id))?;
                    if panel.is_disposed {
                        return Err(format!("Webview panel '{}' is disposed", id));
                    }
                    panel.title = title.to_string();
                }
                self.pending_title_updates
                    .write()
                    .push((id.to_string(), title.to_string()));
                self.revision.fetch_add(1, Ordering::SeqCst);
                Ok(Value::Bool(true))
            }
            "window.postMessageToWebview" => {
                let id = params
                    .get("id")
                    .and_then(|v| v.as_str())
                    .ok_or("Missing id")?;
                let message = params
                    .get("message")
                    .cloned()
                    .unwrap_or(Value::Null);
                self.post_message_to_webview(id, message)?;
                Ok(Value::Bool(true))
            }
            "window.receiveMessageFromWebview" => {
                let id = params
                    .get("id")
                    .and_then(|v| v.as_str())
                    .ok_or("Missing id")?;
                let message = params
                    .get("message")
                    .cloned()
                    .unwrap_or(Value::Null);
                self.receive_message_from_webview(id, message)?;
                Ok(Value::Bool(true))
            }
            "window.disposeWebviewPanel" => {
                let id = params
                    .get("id")
                    .and_then(|v| v.as_str())
                    .ok_or("Missing id")?;
                {
                    let mut guard = self.panels.write();
                    let panel = guard
                        .get_mut(id)
                        .ok_or_else(|| format!("Webview panel '{}' not found", id))?;
                    if panel.is_disposed {
                        return Err(format!("Webview panel '{}' is disposed", id));
                    }
                    panel.is_disposed = true;
                }
                self.ready_panels.write().remove(id);
                self.queued_outbound.write().remove(id);
                self.retain_context.write().remove(id);
                self.panel_states.write().remove(id);
                self.emit_event(WebviewEvent::PanelDisposed { id: id.to_string() });
                Ok(Value::Bool(true))
            }
            "window.revealWebviewPanel" => {
                let id = params
                    .get("id")
                    .and_then(|v| v.as_str())
                    .ok_or("Missing id")?;
                let view_column = params
                    .get("viewColumn")
                    .and_then(|v| v.as_i64())
                    .map(|c| c as i32);
                let guard = self.panels.read();
                let panel = guard
                    .get(id)
                    .ok_or_else(|| format!("Webview panel '{}' not found", id))?;
                if panel.is_disposed {
                    return Err(format!("Webview panel '{}' is disposed", id));
                }
                drop(guard);
                self.emit_event(WebviewEvent::PanelRevealed {
                    id: id.to_string(),
                    view_column,
                });
                Ok(json!({ "revealed": true, "id": id }))
            }
            "window.resolveWebviewResource" => {
                let id = params
                    .get("id")
                    .and_then(|v| v.as_str())
                    .ok_or("Missing id")?;
                let resource = params
                    .get("uri")
                    .or_else(|| params.get("path"))
                    .and_then(|v| v.as_str())
                    .ok_or("Missing uri/path")?;
                let resolved = self.resolve_local_resource(id, resource)?;
                Ok(json!({ "path": resolved.to_string_lossy().into_owned() }))
            }
            "window.asWebviewUri" => {
                let id = params
                    .get("id")
                    .and_then(|v| v.as_str())
                    .ok_or("Missing id")?;
                let resource = params
                    .get("uri")
                    .or_else(|| params.get("path"))
                    .and_then(|v| v.as_str())
                    .ok_or("Missing uri/path")?;
                let uri = self.as_webview_uri(id, resource)?;
                Ok(json!({ "uri": uri }))
            }
            "window.registerWebviewPanelSerializer" => {
                let view_type = params
                    .get("viewType")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .ok_or("Missing or empty viewType")?;
                let info = self.register_panel_serializer(view_type);
                serde_json::to_value(info).map_err(|e| e.to_string())
            }
            "window.unregisterWebviewPanelSerializer" => {
                let view_type = params
                    .get("viewType")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .ok_or("Missing or empty viewType")?;
                let removed = self.unregister_panel_serializer(view_type);
                Ok(json!({ "unregistered": removed, "viewType": view_type }))
            }
            "window.setWebviewState" => {
                let id = params
                    .get("id")
                    .and_then(|v| v.as_str())
                    .ok_or("Missing id")?;
                let state = params.get("state").cloned().unwrap_or(Value::Null);
                self.set_persisted_state(id, state)?;
                Ok(Value::Bool(true))
            }
            "window.getWebviewState" => {
                let id = params
                    .get("id")
                    .and_then(|v| v.as_str())
                    .ok_or("Missing id")?;
                Ok(self.get_persisted_state(id).unwrap_or(Value::Null))
            }
            "window.markWebviewReady" => {
                let id = params
                    .get("id")
                    .and_then(|v| v.as_str())
                    .ok_or("Missing id")?;
                let flushed = self.mark_panel_ready(id)?;
                Ok(json!({ "ready": true, "flushed": flushed.len() }))
            }
            _ => Err(format!("Unknown webview RPC method '{}'", method)),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CustomEditorProviderInfo {
    pub view_type: String,
    pub webview_options: WebviewOptions,
    pub supports_multiple_editors_per_document: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CustomEditorSessionState {
    pub id: String,
    pub view_type: String,
    pub uri: String,
    pub title: String,
    pub panel_id: String,
    pub is_closed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum CustomEditorEvent {
    ProviderRegistered {
        view_type: String,
    },
    ProviderUnregistered {
        view_type: String,
    },
    SessionOpened {
        id: String,
        view_type: String,
        uri: String,
        panel_id: String,
    },
    SessionClosed {
        id: String,
    },
}

pub type CustomEditorEventListener = Arc<dyn Fn(&CustomEditorEvent) + Send + Sync>;

#[derive(Clone)]
pub struct ExtHostCustomEditorManager {
    providers: Arc<RwLock<HashMap<String, CustomEditorProviderInfo>>>,
    sessions: Arc<RwLock<HashMap<String, CustomEditorSessionState>>>,
    listeners: Arc<RwLock<Vec<CustomEditorEventListener>>>,
    pending_events: Arc<RwLock<Vec<CustomEditorEvent>>>,
    revision: Arc<AtomicU64>,
    next_session_id: Arc<AtomicU64>,
}

impl Default for ExtHostCustomEditorManager {
    fn default() -> Self {
        Self::new()
    }
}

impl ExtHostCustomEditorManager {
    pub fn new() -> Self {
        Self {
            providers: Arc::new(RwLock::new(HashMap::new())),
            sessions: Arc::new(RwLock::new(HashMap::new())),
            listeners: Arc::new(RwLock::new(Vec::new())),
            pending_events: Arc::new(RwLock::new(Vec::new())),
            revision: Arc::new(AtomicU64::new(0)),
            next_session_id: Arc::new(AtomicU64::new(1)),
        }
    }

    pub fn revision(&self) -> u64 {
        self.revision.load(Ordering::SeqCst)
    }

    pub fn take_pending_events(&self) -> Vec<CustomEditorEvent> {
        std::mem::take(&mut *self.pending_events.write())
    }

    pub fn on_custom_editor_event<F>(&self, listener: F)
    where
        F: Fn(&CustomEditorEvent) + Send + Sync + 'static,
    {
        self.listeners.write().push(Arc::new(listener));
    }

    fn emit(&self, event: CustomEditorEvent) {
        self.revision.fetch_add(1, Ordering::SeqCst);
        self.pending_events.write().push(event.clone());
        let listeners = self.listeners.read().clone();
        for listener in listeners {
            listener(&event);
        }
    }

    pub fn register_provider(
        &self,
        view_type: &str,
        webview_options: WebviewOptions,
        supports_multiple_editors_per_document: bool,
    ) -> CustomEditorProviderInfo {
        let info = CustomEditorProviderInfo {
            view_type: view_type.to_string(),
            webview_options,
            supports_multiple_editors_per_document,
        };
        self.providers
            .write()
            .insert(view_type.to_string(), info.clone());
        self.emit(CustomEditorEvent::ProviderRegistered {
            view_type: view_type.to_string(),
        });
        info
    }

    pub fn unregister_provider(&self, view_type: &str) -> bool {
        let removed = self.providers.write().remove(view_type).is_some();
        if removed {
            self.emit(CustomEditorEvent::ProviderUnregistered {
                view_type: view_type.to_string(),
            });
        }
        removed
    }

    pub fn get_provider(&self, view_type: &str) -> Option<CustomEditorProviderInfo> {
        self.providers.read().get(view_type).cloned()
    }

    pub fn list_providers(&self) -> Vec<CustomEditorProviderInfo> {
        self.providers.read().values().cloned().collect()
    }

    pub fn open_session(
        &self,
        id: Option<&str>,
        view_type: &str,
        uri: &str,
        title: Option<&str>,
        webview_manager: Option<&ExtHostWebviewManager>,
    ) -> CustomEditorSessionState {
        let session_id = id
            .map(ToString::to_string)
            .unwrap_or_else(|| {
                let seq = self.next_session_id.fetch_add(1, Ordering::SeqCst);
                format!("custom_editor_{}", seq)
            });
        let panel_id = session_id.clone();
        let resolved_title = title
            .map(ToString::to_string)
            .unwrap_or_else(|| {
                uri.rsplit(['/', '\\'])
                    .next()
                    .filter(|s| !s.is_empty())
                    .unwrap_or(view_type)
                    .to_string()
            });
        let options = self
            .get_provider(view_type)
            .map(|p| p.webview_options)
            .unwrap_or_default();

        if let Some(wv) = webview_manager {
            if wv.get_panel(&panel_id).is_none_or(|p| p.is_disposed) {
                wv.create_panel(&panel_id, view_type, &resolved_title, options);
            }
        }

        let session = CustomEditorSessionState {
            id: session_id.clone(),
            view_type: view_type.to_string(),
            uri: uri.to_string(),
            title: resolved_title,
            panel_id: panel_id.clone(),
            is_closed: false,
        };
        self.sessions.write().insert(session_id.clone(), session.clone());
        self.emit(CustomEditorEvent::SessionOpened {
            id: session_id,
            view_type: view_type.to_string(),
            uri: uri.to_string(),
            panel_id,
        });
        session
    }

    pub fn close_session(
        &self,
        id: &str,
        webview_manager: Option<&ExtHostWebviewManager>,
    ) -> bool {
        let mut sessions = self.sessions.write();
        if let Some(session) = sessions.get_mut(id) {
            if session.is_closed {
                return false;
            }
            session.is_closed = true;
            let panel_id = session.panel_id.clone();
            drop(sessions);
            if let Some(wv) = webview_manager {
                wv.dispose_panel(&panel_id);
            }
            self.emit(CustomEditorEvent::SessionClosed { id: id.to_string() });
            true
        } else {
            false
        }
    }

    pub fn get_session(&self, id: &str) -> Option<CustomEditorSessionState> {
        self.sessions.read().get(id).cloned()
    }

    pub fn find_session_by_uri(
        &self,
        uri: &str,
        view_type: Option<&str>,
    ) -> Option<CustomEditorSessionState> {
        self.sessions
            .read()
            .values()
            .find(|s| {
                !s.is_closed
                    && s.uri == uri
                    && view_type.is_none_or(|vt| s.view_type == vt)
            })
            .cloned()
    }

    pub fn find_session_by_panel_id(&self, panel_id: &str) -> Option<CustomEditorSessionState> {
        self.sessions
            .read()
            .values()
            .find(|s| !s.is_closed && s.panel_id == panel_id)
            .cloned()
    }

    pub fn list_active_sessions(&self) -> Vec<CustomEditorSessionState> {
        self.sessions
            .read()
            .values()
            .filter(|s| !s.is_closed)
            .cloned()
            .collect()
    }

    pub fn post_message_to_session(
        &self,
        session_id: &str,
        message: Value,
        webview_manager: &ExtHostWebviewManager,
    ) -> Result<(), String> {
        let session = self
            .get_session(session_id)
            .ok_or_else(|| format!("Custom editor session '{}' not found", session_id))?;
        if session.is_closed {
            return Err(format!("Custom editor session '{}' is closed", session_id));
        }
        webview_manager.post_message_to_webview(&session.panel_id, message)
    }

    pub fn handle_rpc_call(
        &self,
        method: &str,
        params: &Value,
        webview_manager: Option<&ExtHostWebviewManager>,
    ) -> Result<Value, String> {
        match method {
            "window.registerCustomEditorProvider" => {
                let view_type = params
                    .get("viewType")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .ok_or("Missing or empty viewType")?;
                let opts = match params.get("options") {
                    Some(v) if !v.is_null() => {
                        if !v.is_object() {
                            return Err("Invalid custom editor options: expected object".to_string());
                        }
                        v
                    }
                    _ => &Value::Null,
                };
                let webview_options: WebviewOptions = match opts.get("webviewOptions") {
                    Some(v) if !v.is_null() => serde_json::from_value(v.clone())
                        .map_err(|e| format!("Invalid webviewOptions: {}", e))?,
                    _ => WebviewOptions::default(),
                };
                let supports_multiple = opts
                    .get("supportsMultipleEditorsPerDocument")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let info = self.register_provider(view_type, webview_options, supports_multiple);
                serde_json::to_value(info).map_err(|e| e.to_string())
            }
            "window.unregisterCustomEditorProvider" => {
                let view_type = params
                    .get("viewType")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .ok_or("Missing or empty viewType")?;
                let ok = self.unregister_provider(view_type);
                Ok(json!({ "unregistered": ok, "viewType": view_type }))
            }
            "window.openCustomEditor" => {
                let view_type = params
                    .get("viewType")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .ok_or("Missing or empty viewType")?;
                let uri = params
                    .get("uri")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .ok_or("Missing or empty uri")?;
                let id = params.get("id").and_then(|v| v.as_str());
                let title = params.get("title").and_then(|v| v.as_str());
                let session = self.open_session(id, view_type, uri, title, webview_manager);
                serde_json::to_value(session).map_err(|e| e.to_string())
            }
            "window.closeCustomEditor" => {
                let id = params
                    .get("id")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .ok_or("Missing or empty id")?;
                let closed = self.close_session(id, webview_manager);
                Ok(json!({ "closed": closed, "id": id }))
            }
            _ => Err(format!("Unknown custom editor RPC method '{}'", method)),
        }
    }

    pub async fn request_resolve_custom_editor(
        &self,
        rpc_bridge: &RpcBridge,
        view_type: &str,
        uri: &str,
        panel_id: &str,
        title: &str,
        text: Option<&str>,
    ) -> Result<Value, String> {
        rpc_bridge
            .request(
                "window.resolveCustomEditor",
                json!({
                    "providerId": view_type,
                    "viewType": view_type,
                    "uri": uri,
                    "panelId": panel_id,
                    "title": title,
                    "text": text,
                }),
                std::time::Duration::from_millis(500),
            )
            .await
            .map_err(|e| {
                if e.starts_with("RPC request 'window.resolveCustomEditor' timed out") {
                    "resolveCustomEditor timed out".to_string()
                } else if e == "RPC response channel closed" {
                    "resolveCustomEditor channel dropped".to_string()
                } else {
                    format!("resolveCustomEditor RPC error: {}", e)
                }
            })
    }

    pub async fn request_open_custom_document(
        &self,
        rpc_bridge: &RpcBridge,
        view_type: &str,
        uri: &str,
        backup_id: Option<&str>,
    ) -> Result<Value, String> {
        rpc_bridge
            .request(
                "CustomEditor.openCustomDocument",
                json!({
                    "providerId": view_type,
                    "viewType": view_type,
                    "uri": uri,
                    "openContext": {
                        "backupId": backup_id,
                    },
                }),
                std::time::Duration::from_millis(500),
            )
            .await
            .map_err(|e| {
                if e.starts_with("RPC request 'CustomEditor.openCustomDocument' timed out") {
                    "openCustomDocument timed out".to_string()
                } else if e == "RPC response channel closed" {
                    "openCustomDocument channel dropped".to_string()
                } else {
                    format!("openCustomDocument RPC error: {}", e)
                }
            })
    }

    pub async fn request_save_custom_document(
        &self,
        rpc_bridge: &RpcBridge,
        view_type: &str,
        uri: &str,
    ) -> Result<Value, String> {
        rpc_bridge
            .request(
                "CustomEditor.saveCustomDocument",
                json!({
                    "providerId": view_type,
                    "viewType": view_type,
                    "uri": uri,
                }),
                std::time::Duration::from_millis(500),
            )
            .await
            .map_err(|e| {
                if e.starts_with("RPC request 'CustomEditor.saveCustomDocument' timed out") {
                    "saveCustomDocument timed out".to_string()
                } else if e == "RPC response channel closed" {
                    "saveCustomDocument channel dropped".to_string()
                } else {
                    format!("saveCustomDocument RPC error: {}", e)
                }
            })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct WebviewViewProviderInfo {
    pub view_id: String,
    #[serde(default)]
    pub retain_context_when_hidden: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct WebviewViewState {
    pub view_id: String,
    pub title: Option<String>,
    pub description: Option<String>,
    pub badge: Option<Value>,
    pub html: String,
    pub options: WebviewOptions,
    pub visible: bool,
    pub is_disposed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum WebviewViewEvent {
    ProviderRegistered {
        view_id: String,
        retain_context_when_hidden: bool,
    },
    ProviderUnregistered {
        view_id: String,
    },
    ViewResolved {
        view_id: String,
    },
    HtmlUpdated {
        view_id: String,
        html: String,
    },
    MessagePosted {
        view_id: String,
        message: Value,
    },
    VisibilityChanged {
        view_id: String,
        visible: bool,
    },
    Disposed {
        view_id: String,
    },
}

pub type WebviewViewEventListener = Arc<dyn Fn(&WebviewViewEvent) + Send + Sync>;

/// Manages `vscode.window.registerWebviewViewProvider` sidebar/panel webviews.
#[derive(Clone, Default)]
pub struct ExtHostWebviewViewManager {
    providers: Arc<RwLock<HashMap<String, WebviewViewProviderInfo>>>,
    views: Arc<RwLock<HashMap<String, WebviewViewState>>>,
    inbound_listeners: Arc<RwLock<HashMap<String, Vec<WebviewMessageListener>>>>,
    inbound_messages: Arc<RwLock<HashMap<String, Vec<Value>>>>,
    outbound_messages: Arc<RwLock<HashMap<String, Vec<Value>>>>,
    event_listeners: Arc<RwLock<Vec<WebviewViewEventListener>>>,
    pending_events: Arc<RwLock<Vec<WebviewViewEvent>>>,
    revision: Arc<AtomicU64>,
}

impl ExtHostWebviewViewManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn revision(&self) -> u64 {
        self.revision.load(Ordering::SeqCst)
    }

    pub fn on_webview_view_event<F>(&self, listener: F)
    where
        F: Fn(&WebviewViewEvent) + Send + Sync + 'static,
    {
        self.event_listeners.write().push(Arc::new(listener));
    }

    pub fn take_pending_events(&self) -> Vec<WebviewViewEvent> {
        std::mem::take(&mut *self.pending_events.write())
    }

    fn emit(&self, ev: WebviewViewEvent) {
        self.revision.fetch_add(1, Ordering::SeqCst);
        self.pending_events.write().push(ev.clone());
        let listeners = self.event_listeners.read().clone();
        for cb in listeners {
            cb(&ev);
        }
    }

    pub fn register_provider(
        &self,
        view_id: impl Into<String>,
        retain_context_when_hidden: bool,
    ) -> WebviewViewProviderInfo {
        let view_id = view_id.into();
        let info = WebviewViewProviderInfo {
            view_id: view_id.clone(),
            retain_context_when_hidden,
        };
        self.providers.write().insert(view_id.clone(), info.clone());
        self.views.write().entry(view_id.clone()).or_insert_with(|| WebviewViewState {
            view_id: view_id.clone(),
            title: None,
            description: None,
            badge: None,
            html: String::new(),
            options: WebviewOptions::default(),
            visible: true,
            is_disposed: false,
        });
        self.emit(WebviewViewEvent::ProviderRegistered {
            view_id,
            retain_context_when_hidden,
        });
        info
    }

    pub fn unregister_provider(&self, view_id: &str) -> bool {
        let removed = self.providers.write().remove(view_id).is_some();
        if removed {
            self.emit(WebviewViewEvent::ProviderUnregistered {
                view_id: view_id.to_string(),
            });
        }
        removed
    }

    pub fn has_provider(&self, view_id: &str) -> bool {
        self.providers.read().contains_key(view_id)
    }

    pub fn list_providers(&self) -> Vec<WebviewViewProviderInfo> {
        self.providers.read().values().cloned().collect()
    }

    pub fn get_view(&self, view_id: &str) -> Option<WebviewViewState> {
        self.views.read().get(view_id).cloned()
    }

    pub fn list_views(&self) -> Vec<WebviewViewState> {
        self.views
            .read()
            .values()
            .filter(|v| !v.is_disposed)
            .cloned()
            .collect()
    }

    pub fn set_html(&self, view_id: &str, html: impl Into<String>) -> bool {
        let html_str = html.into();
        {
            let mut views = self.views.write();
            let view = views.entry(view_id.to_string()).or_insert_with(|| WebviewViewState {
                view_id: view_id.to_string(),
                title: None,
                description: None,
                badge: None,
                html: String::new(),
                options: WebviewOptions::default(),
                visible: true,
                is_disposed: false,
            });
            if view.is_disposed {
                return false;
            }
            view.html = html_str.clone();
        }
        self.emit(WebviewViewEvent::HtmlUpdated {
            view_id: view_id.to_string(),
            html: html_str,
        });
        true
    }

    pub fn post_message_to_view(&self, view_id: &str, message: Value) -> Result<(), String> {
        let views = self.views.read();
        let Some(view) = views.get(view_id) else {
            return Err(format!("WebviewView '{}' not found", view_id));
        };
        if view.is_disposed {
            return Err(format!("WebviewView '{}' is disposed", view_id));
        }
        drop(views);
        self.outbound_messages
            .write()
            .entry(view_id.to_string())
            .or_default()
            .push(message.clone());
        self.emit(WebviewViewEvent::MessagePosted {
            view_id: view_id.to_string(),
            message,
        });
        Ok(())
    }

    pub fn receive_message_from_view(&self, view_id: &str, message: Value) -> Result<(), String> {
        if !self.views.read().contains_key(view_id) {
            return Err(format!("WebviewView '{}' not found", view_id));
        }
        self.inbound_messages
            .write()
            .entry(view_id.to_string())
            .or_default()
            .push(message.clone());
        let listeners = self
            .inbound_listeners
            .read()
            .get(view_id)
            .cloned()
            .unwrap_or_default();
        for cb in listeners {
            cb(message.clone());
        }
        Ok(())
    }

    pub fn drain_outbound_messages(&self, view_id: &str) -> Vec<Value> {
        self.outbound_messages
            .write()
            .remove(view_id)
            .unwrap_or_default()
    }

    pub fn drain_inbound_messages(&self, view_id: &str) -> Vec<Value> {
        self.inbound_messages
            .write()
            .remove(view_id)
            .unwrap_or_default()
    }

    pub fn handle_rpc_call(&self, method: &str, params: &Value) -> Result<Value, String> {
        match method {
            "window.registerWebviewViewProvider" => {
                let view_id = params
                    .get("viewId")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .ok_or("Missing or empty viewId")?;
                let retain = params
                    .get("options")
                    .and_then(|o| o.get("webviewOptions"))
                    .and_then(|w| w.get("retainContextWhenHidden"))
                    .and_then(|v| v.as_bool())
                    .or_else(|| {
                        params
                            .get("options")
                            .and_then(|o| o.get("retainContextWhenHidden"))
                            .and_then(|v| v.as_bool())
                    })
                    .unwrap_or(false);
                let info = self.register_provider(view_id, retain);
                serde_json::to_value(info).map_err(|e| e.to_string())
            }
            "window.unregisterWebviewViewProvider" => {
                let view_id = params
                    .get("viewId")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .ok_or("Missing or empty viewId")?;
                let removed = self.unregister_provider(view_id);
                Ok(json!({ "unregistered": removed, "viewId": view_id }))
            }
            "window.setWebviewViewHtml" => {
                let view_id = params
                    .get("viewId")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .ok_or("Missing or empty viewId")?;
                let html = params.get("html").and_then(|v| v.as_str()).unwrap_or("");
                let updated = self.set_html(view_id, html);
                Ok(json!({ "updated": updated, "viewId": view_id }))
            }
            "window.setWebviewViewMeta" => {
                let view_id = params
                    .get("viewId")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .ok_or("Missing or empty viewId")?;
                let mut views = self.views.write();
                if let Some(view) = views.get_mut(view_id) {
                    if let Some(t) = params.get("title").and_then(|v| v.as_str()) {
                        view.title = Some(t.to_string());
                    }
                    if let Some(d) = params.get("description").and_then(|v| v.as_str()) {
                        view.description = Some(d.to_string());
                    }
                    if let Some(b) = params.get("badge") {
                        view.badge = if b.is_null() { None } else { Some(b.clone()) };
                    }
                    if let Some(opts) = params.get("options") {
                        if let Ok(parsed) = serde_json::from_value::<WebviewOptions>(opts.clone()) {
                            view.options = parsed;
                        }
                    }
                }
                Ok(json!({ "updated": true, "viewId": view_id }))
            }
            "window.postMessageToWebviewView" => {
                let view_id = params
                    .get("viewId")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .ok_or("Missing or empty viewId")?;
                let msg = params.get("message").cloned().unwrap_or(Value::Null);
                self.post_message_to_view(view_id, msg)?;
                Ok(json!({ "posted": true, "viewId": view_id }))
            }
            "window.showWebviewView" | "window.revealWebviewView" => {
                let view_id = params
                    .get("viewId")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .ok_or("Missing or empty viewId")?;
                if let Some(v) = self.views.write().get_mut(view_id) {
                    v.visible = true;
                }
                self.emit(WebviewViewEvent::VisibilityChanged {
                    view_id: view_id.to_string(),
                    visible: true,
                });
                Ok(json!({ "shown": true, "viewId": view_id }))
            }
            _ => Err(format!("Unsupported webviewView RPC method '{}'", method)),
        }
    }

    pub async fn request_resolve_webview_view(
        &self,
        rpc_bridge: &RpcBridge,
        view_id: &str,
        title: Option<&str>,
    ) -> Result<Value, String> {
        let res = rpc_bridge
            .request(
                "window.resolveWebviewView",
                json!({
                    "viewId": view_id,
                    "title": title,
                }),
                std::time::Duration::from_millis(800),
            )
            .await?;
        self.emit(WebviewViewEvent::ViewResolved {
            view_id: view_id.to_string(),
        });
        Ok(res)
    }

    pub async fn dispatch_message_to_js(
        &self,
        rpc_bridge: &RpcBridge,
        view_id: &str,
        message: Value,
    ) -> Result<(), String> {
        self.receive_message_from_view(view_id, message.clone())?;
        rpc_bridge.notify(
            "window.onDidReceiveWebviewViewMessage",
            json!({
                "viewId": view_id,
                "message": message,
            }),
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn test_ext_host_webview_lifecycle_and_messaging() {
        let manager = ExtHostWebviewManager::new();

        // 1. Create panel
        let panel = manager.create_panel(
            "webview_1",
            "catCoding",
            "Cat Coding",
            WebviewOptions {
                enable_scripts: true,
                local_resource_roots: vec![],
            },
        );
        assert_eq!(panel.id, "webview_1");
        assert_eq!(panel.title, "Cat Coding");

        // 2. Set HTML
        assert!(manager.set_html("webview_1", "<h1>Hello Webview</h1>"));
        let state = manager.get_panel("webview_1").unwrap();
        assert_eq!(state.html, "<h1>Hello Webview</h1>");

        // 3. Bidirectional Messaging
        let received_by_webview = Arc::new(AtomicUsize::new(0));
        let r_clone = received_by_webview.clone();
        manager.on_post_message("webview_1", move |msg| {
            if msg["command"] == "alert" {
                r_clone.fetch_add(1, Ordering::SeqCst);
            }
        });

        let received_by_ext_host = Arc::new(AtomicUsize::new(0));
        let e_clone = received_by_ext_host.clone();
        manager.on_did_receive_message("webview_1", move |msg| {
            if msg["text"] == "meow" {
                e_clone.fetch_add(1, Ordering::SeqCst);
            }
        });

        // Ext-host -> Webview
        manager
            .post_message_to_webview("webview_1", json!({ "command": "alert" }))
            .unwrap();
        assert_eq!(received_by_webview.load(Ordering::SeqCst), 1);

        // Webview -> Ext-host
        manager
            .receive_message_from_webview("webview_1", json!({ "text": "meow" }))
            .unwrap();
        assert_eq!(received_by_ext_host.load(Ordering::SeqCst), 1);

        // 4. Dispose panel
        assert!(manager.dispose_panel("webview_1"));
        let state = manager.get_panel("webview_1").unwrap();
        assert!(state.is_disposed);

        // Messaging to disposed panel fails
        assert!(manager
            .post_message_to_webview("webview_1", json!({ "command": "alert" }))
            .is_err());
    }

    #[test]
    fn test_ext_host_webview_events_and_custom_editor_manager() {
        let wv = ExtHostWebviewManager::new();
        let ce = ExtHostCustomEditorManager::new();

        let info = ce
            .handle_rpc_call(
                "window.registerCustomEditorProvider",
                &json!({
                    "viewType": "catEdit.catScratch",
                    "options": {
                        "webviewOptions": { "enableScripts": true },
                        "supportsMultipleEditorsPerDocument": true
                    }
                }),
                Some(&wv),
            )
            .unwrap();
        assert_eq!(info["viewType"], "catEdit.catScratch");
        assert_eq!(ce.list_providers().len(), 1);

        let session_val = ce
            .handle_rpc_call(
                "window.openCustomEditor",
                &json!({
                    "id": "ce_panel_1",
                    "viewType": "catEdit.catScratch",
                    "uri": "file:///demo.cscratch",
                    "title": "demo.cscratch"
                }),
                Some(&wv),
            )
            .unwrap();
        assert_eq!(session_val["panelId"], "ce_panel_1");
        assert!(wv.get_panel("ce_panel_1").is_some());
        assert_eq!(ce.find_session_by_uri("file:///demo.cscratch", None).unwrap().id, "ce_panel_1");

        let revealed = wv
            .handle_rpc_call(
                "window.revealWebviewPanel",
                json!({ "id": "ce_panel_1", "viewColumn": 2 }),
            )
            .unwrap();
        assert_eq!(revealed["revealed"], true);
        assert!(wv.revision() >= 2);
        assert!(ce.revision() >= 2);
        assert!(!wv.take_pending_events().is_empty());
        assert!(!ce.take_pending_events().is_empty());

        assert!(ce.close_session("ce_panel_1", Some(&wv)));
        assert!(wv.get_panel("ce_panel_1").unwrap().is_disposed);
        assert!(ce.list_active_sessions().is_empty());

        let unreg = ce
            .handle_rpc_call(
                "window.unregisterCustomEditorProvider",
                &json!({ "viewType": "catEdit.catScratch" }),
                Some(&wv),
            )
            .unwrap();
        assert_eq!(unreg["unregistered"], true);
    }

    #[test]
    fn test_disposed_panel_guards_and_empty_input_rejection() {
        let wv = ExtHostWebviewManager::new();
        let ce = ExtHostCustomEditorManager::new();

        // Empty and whitespace-only id / viewType rejected
        assert!(wv
            .handle_rpc_call(
                "window.createWebviewPanel",
                json!({ "id": "", "viewType": "v", "title": "t" })
            )
            .is_err());
        assert!(wv
            .handle_rpc_call(
                "window.createWebviewPanel",
                json!({ "id": "   ", "viewType": "v", "title": "t" })
            )
            .is_err());
        assert!(ce
            .handle_rpc_call(
                "window.registerCustomEditorProvider",
                &json!({ "viewType": "" }),
                Some(&wv),
            )
            .is_err());
        assert!(ce
            .handle_rpc_call(
                "window.registerCustomEditorProvider",
                &json!({ "viewType": "   " }),
                Some(&wv),
            )
            .is_err());

        // Disposed panel guards for set_html and double dispose_panel
        wv.create_panel("p_guard", "cat", "Cat", WebviewOptions::default());
        assert!(wv.set_html("p_guard", "<h1>Alive</h1>"));
        let _ = wv.take_pending_events();

        assert!(wv.dispose_panel("p_guard"));
        assert!(!wv.dispose_panel("p_guard"));
        assert!(!wv.set_html("p_guard", "<h1>Zombie</h1>"));
        assert!(wv
            .handle_rpc_call(
                "window.setWebviewHtml",
                json!({ "id": "p_guard", "html": "<h1>Zombie</h1>" })
            )
            .is_err());
        assert!(wv
            .handle_rpc_call(
                "window.disposeWebviewPanel",
                json!({ "id": "p_guard" })
            )
            .is_err());
        assert!(wv
            .handle_rpc_call(
                "window.setWebviewHtml",
                json!({ "id": "missing_panel", "html": "<h1>Missing</h1>" })
            )
            .is_err());
        assert!(wv
            .handle_rpc_call(
                "window.disposeWebviewPanel",
                json!({ "id": "missing_panel" })
            )
            .is_err());
        assert_eq!(wv.get_panel("p_guard").unwrap().html, "<h1>Alive</h1>");

        let events = wv.take_pending_events();
        assert_eq!(events.len(), 1);
        assert!(matches!(&events[0], WebviewEvent::PanelDisposed { id } if id == "p_guard"));
    }

    #[test]
    fn test_custom_editor_post_message_and_inbound_buffer_roundtrip() {
        let wv = ExtHostWebviewManager::new();
        let ce = ExtHostCustomEditorManager::new();

        ce.register_provider("catEdit.hex", WebviewOptions { enable_scripts: true, local_resource_roots: vec![] }, false);
        let session = ce.open_session(Some("ce_hex_1"), "catEdit.hex", "file:///bin.dat", Some("bin.dat"), Some(&wv));

        // Host -> Custom Editor Webview
        let delivered = Arc::new(RwLock::new(Vec::new()));
        let delivered_clone = delivered.clone();
        wv.on_post_message(&session.panel_id, move |msg| {
            delivered_clone.write().push(msg);
        });
        ce.post_message_to_session(&session.id, json!({ "type": "init", "bytes": 16 }), &wv)
            .unwrap();
        assert_eq!(delivered.read().len(), 1);
        assert_eq!(delivered.read()[0]["bytes"], 16);

        // Webview -> Host via RPC + inbound polling buffer
        wv.handle_rpc_call(
            "window.receiveMessageFromWebview",
            json!({ "id": session.panel_id, "message": { "type": "edit", "offset": 4 } }),
        )
        .unwrap();
        let inbound = wv.take_inbound_messages(&session.panel_id);
        assert_eq!(inbound, vec![json!({ "type": "edit", "offset": 4 })]);
        assert!(wv.take_inbound_messages(&session.panel_id).is_empty());

        // Close via RPC disposes both session and panel
        let closed = ce
            .handle_rpc_call("window.closeCustomEditor", &json!({ "id": session.id }), Some(&wv))
            .unwrap();
        assert_eq!(closed["closed"], true);
        assert!(wv.get_panel(&session.panel_id).unwrap().is_disposed);
        assert!(ce
            .post_message_to_session(&session.id, json!({ "type": "fail" }), &wv)
            .is_err());
    }

    #[test]
    fn test_webview_local_resource_roots_sandbox_and_symlink_escape() {
        let base = std::env::temp_dir().join(format!(
            "rustcode_wv_sandbox_{}_{}",
            std::process::id(),
            super::resolve_webview_local_resource("bad", &[]).is_err() as u8
        ));
        let allowed = base.join("allowed");
        let outside = base.join("outside");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&allowed).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(allowed.join("style.css"), "body{}").unwrap();
        std::fs::write(outside.join("secret.txt"), "secret").unwrap();

        let wv = ExtHostWebviewManager::new();
        // Also verify Uri-like object deserialization for localResourceRoots
        let panel_val = wv
            .handle_rpc_call(
                "window.createWebviewPanel",
                json!({
                    "id": "wv_sandbox",
                    "viewType": "demo",
                    "title": "Demo",
                    "options": {
                        "enableScripts": false,
                        "localResourceRoots": [{ "scheme": "file", "fsPath": allowed.to_string_lossy() }]
                    }
                }),
            )
            .unwrap();
        assert_eq!(panel_val["id"], "wv_sandbox");

        // Valid resource inside root allowed (both raw path and file/rustcode-webview URI)
        let ok_path = wv
            .resolve_local_resource("wv_sandbox", &allowed.join("style.css").to_string_lossy())
            .unwrap();
        assert!(ok_path.ends_with("style.css"));
        let wv_uri = wv
            .as_webview_uri("wv_sandbox", &rustcode_platform::path_to_file_uri(&allowed.join("style.css")))
            .unwrap();
        assert!(wv_uri.starts_with("rustcode-webview://local"));
        assert!(wv.resolve_local_resource("wv_sandbox", &wv_uri).is_ok());

        // Traversal via .. and %2e%2e rejected even when pointing back outside or inside
        let trav = format!("{}/../outside/secret.txt", allowed.to_string_lossy());
        assert!(wv.resolve_local_resource("wv_sandbox", &trav).is_err());
        let enc_trav = format!("file://{}/%2e%2e/outside/secret.txt", allowed.to_string_lossy());
        assert!(wv.resolve_local_resource("wv_sandbox", &enc_trav).is_err());

        // Direct outside file rejected
        assert!(wv
            .resolve_local_resource("wv_sandbox", &outside.join("secret.txt").to_string_lossy())
            .is_err());

        // Empty localResourceRoots blocks everything
        wv.create_panel("wv_empty", "demo", "Empty", WebviewOptions::default());
        assert!(wv
            .resolve_local_resource("wv_empty", &allowed.join("style.css").to_string_lossy())
            .is_err());

        // Symlink / junction escape rejected
        #[cfg(unix)]
        {
            let link = allowed.join("escape_link");
            std::os::unix::fs::symlink(&outside, &link).unwrap();
            assert!(wv
                .resolve_local_resource("wv_sandbox", &link.join("secret.txt").to_string_lossy())
                .is_err());
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            let link = allowed.join("escape_junction");
            let cmd_line = format!(
                "\"mklink /J \"{}\" \"{}\"\"",
                link.display(),
                outside.display()
            );
            let status = std::process::Command::new("cmd.exe")
                .args(["/D", "/S", "/C"])
                .raw_arg(&cmd_line)
                .status()
                .expect("failed to execute mklink /J");
            assert!(status.success());
            assert!(wv
                .resolve_local_resource("wv_sandbox", &link.join("secret.txt").to_string_lossy())
                .is_err());
            let _ = std::fs::remove_dir(&link);
        }

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn test_webview_serializer_state_persistence_and_ready_queue() {
        let mgr = ExtHostWebviewManager::new();
        mgr.handle_rpc_call(
            "window.registerWebviewPanelSerializer",
            json!({ "viewType": "catCoding" }),
        )
        .unwrap();
        assert!(mgr.has_panel_serializer("catCoding"));

        mgr.handle_rpc_call(
            "window.createWebviewPanel",
            json!({
                "id": "p_persist",
                "viewType": "catCoding",
                "title": "Cat Coding",
                "options": { "enableScripts": true, "retainContextWhenHidden": true }
            }),
        )
        .unwrap();
        assert!(mgr.retain_context_when_hidden("p_persist"));

        // Queue messages before ready handshake
        let delivered = Arc::new(RwLock::new(Vec::<Value>::new()));
        let delivered_clone = Arc::clone(&delivered);
        mgr.on_post_message("p_persist", move |m| delivered_clone.write().push(m));
        assert!(!mgr.post_message_when_ready("p_persist", json!({ "seq": 1 })).unwrap());
        assert!(!mgr.post_message_when_ready("p_persist", json!({ "seq": 2 })).unwrap());
        assert_eq!(mgr.queued_message_count("p_persist"), 2);
        assert!(delivered.read().is_empty());

        // Ready flushes FIFO
        let res = mgr
            .handle_rpc_call("window.markWebviewReady", json!({ "id": "p_persist" }))
            .unwrap();
        assert_eq!(res["flushed"], 2);
        assert_eq!(delivered.read().len(), 2);
        assert_eq!(delivered.read()[0]["seq"], 1);
        assert_eq!(delivered.read()[1]["seq"], 2);
        assert!(mgr.post_message_when_ready("p_persist", json!({ "seq": 3 })).unwrap());
        assert_eq!(delivered.read()[2]["seq"], 3);

        // Save/restore state round-trip
        mgr.handle_rpc_call(
            "window.setWebviewState",
            json!({ "id": "p_persist", "state": { "tab": "preview", "zoom": 1.25 } }),
        )
        .unwrap();
        let store = mgr.export_persistence_store();
        let raw_json = store.to_json_pretty().unwrap();
        let reloaded_store = WebviewStatePersistenceStore::from_json(&raw_json).unwrap();

        let mgr2 = ExtHostWebviewManager::new();
        let restored = mgr2.restore_from_persistence_store(&reloaded_store);
        assert_eq!(restored.len(), 1);
        assert!(mgr2.retain_context_when_hidden("p_persist"));
        assert_eq!(
            mgr2.get_persisted_state("p_persist").unwrap(),
            json!({ "tab": "preview", "zoom": 1.25 })
        );
    }

    #[test]
    fn test_webview_resource_query_fragment_and_double_encoded_traversal() {
        let dir = std::env::temp_dir().join(format!(
            "rustcode_wv_qfrag_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("doc.pdf");
        std::fs::write(&file, b"%PDF-1.4").unwrap();

        let uri = path_to_webview_uri(&file.to_string_lossy(), std::slice::from_ref(&dir)).unwrap();
        let with_query = format!("{uri}?page=2#zoom=100");
        let resolved = resolve_webview_local_resource(&with_query, std::slice::from_ref(&dir)).unwrap();
        assert!(resolved.ends_with("doc.pdf"));

        let double_enc = format!("rustcode-webview://local/{}/%252e%252e/secret.txt", dir.display());
        assert!(resolve_webview_local_resource(&double_enc, std::slice::from_ref(&dir)).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
