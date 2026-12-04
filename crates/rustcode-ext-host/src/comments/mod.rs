//! Extension Host Comments API (`vscode.comments`, `M2.3`).
//!
//! Manages CommentControllers, CommentThreads, commenting ranges, and reactions
//! matching `ext-host-js/vscode-api/comments.js` and `ext-host-js/rpc-bridge.js`.

use crate::rpc::RpcBridge;
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CommentAuthor {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub icon_path: Option<Value>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CommentReaction {
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub icon_path: Option<Value>,
    #[serde(default)]
    pub count: u32,
    #[serde(default)]
    pub author_has_reacted: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CommentData {
    #[serde(default)]
    pub body: Value,
    #[serde(default)]
    pub mode: u8,
    #[serde(default)]
    pub author: CommentAuthor,
    #[serde(default)]
    pub context_value: Option<String>,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub timestamp: Option<String>,
    #[serde(default)]
    pub reactions: Vec<CommentReaction>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CommentControllerState {
    pub id: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub options: Option<Value>,
    #[serde(default)]
    pub has_commenting_range_provider: bool,
    #[serde(default)]
    pub has_reaction_handler: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CommentThreadState {
    pub id: String,
    pub controller_id: String,
    pub uri: String,
    #[serde(default)]
    pub range: Option<Value>,
    #[serde(default)]
    pub comments: Vec<CommentData>,
    #[serde(default)]
    pub collapsible_state: u8,
    #[serde(default = "default_true")]
    pub can_reply: bool,
    #[serde(default)]
    pub context_value: Option<String>,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub state: Option<u8>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum ExtCommentEvent {
    ControllerCreated { controller: CommentControllerState },
    ControllerUpdated { controller: CommentControllerState },
    ControllerDisposed { id: String },
    ThreadCreated { thread: CommentThreadState },
    ThreadUpdated { thread: CommentThreadState },
    ThreadDisposed { id: String, controller_id: String },
}

pub type CommentEventListener = Arc<dyn Fn(&ExtCommentEvent) + Send + Sync>;

#[derive(Clone, Default)]
pub struct ExtHostCommentsManager {
    controllers: Arc<RwLock<HashMap<String, CommentControllerState>>>,
    threads: Arc<RwLock<HashMap<String, CommentThreadState>>>,
    pending_events: Arc<RwLock<Vec<ExtCommentEvent>>>,
    listeners: Arc<RwLock<Vec<CommentEventListener>>>,
    revision: Arc<AtomicU64>,
}

impl ExtHostCommentsManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn revision(&self) -> u64 {
        self.revision.load(Ordering::SeqCst)
    }

    pub fn take_pending_events(&self) -> Vec<ExtCommentEvent> {
        std::mem::take(&mut *self.pending_events.write())
    }

    pub fn on_comment_event<F>(&self, listener: F)
    where
        F: Fn(&ExtCommentEvent) + Send + Sync + 'static,
    {
        self.listeners.write().push(Arc::new(listener));
    }

    fn emit(&self, event: ExtCommentEvent) {
        self.revision.fetch_add(1, Ordering::SeqCst);
        self.pending_events.write().push(event.clone());
        let listeners = self.listeners.read().clone();
        for listener in listeners {
            listener(&event);
        }
    }

    pub fn list_controllers(&self) -> Vec<CommentControllerState> {
        let mut out: Vec<_> = self.controllers.read().values().cloned().collect();
        out.sort_by(|a, b| a.id.cmp(&b.id));
        out
    }

    pub fn get_controller(&self, id: &str) -> Option<CommentControllerState> {
        self.controllers.read().get(id).cloned()
    }

    pub fn list_threads(&self) -> Vec<CommentThreadState> {
        let mut out: Vec<_> = self.threads.read().values().cloned().collect();
        out.sort_by(|a, b| a.id.cmp(&b.id));
        out
    }

    pub fn get_thread(&self, id: &str) -> Option<CommentThreadState> {
        self.threads.read().get(id).cloned()
    }

    pub fn threads_for_uri(&self, uri: &str) -> Vec<CommentThreadState> {
        let mut out: Vec<_> = self
            .threads
            .read()
            .values()
            .filter(|t| t.uri == uri)
            .cloned()
            .collect();
        out.sort_by(|a, b| a.id.cmp(&b.id));
        out
    }

    pub fn threads_for_controller(&self, controller_id: &str) -> Vec<CommentThreadState> {
        let mut out: Vec<_> = self
            .threads
            .read()
            .values()
            .filter(|t| t.controller_id == controller_id)
            .cloned()
            .collect();
        out.sort_by(|a, b| a.id.cmp(&b.id));
        out
    }

    pub fn clear(&self) {
        self.controllers.write().clear();
        self.threads.write().clear();
        self.revision.fetch_add(1, Ordering::SeqCst);
    }

    pub fn handle_rpc_call(&self, method: &str, params: &Value) -> Result<Value, String> {
        match method {
            "comments.createCommentController" => {
                let id = params
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| "Missing 'id' parameter".to_string())?
                    .to_string();
                let label = params
                    .get("label")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let state = CommentControllerState {
                    id: id.clone(),
                    label,
                    options: params.get("options").cloned(),
                    has_commenting_range_provider: params
                        .get("hasCommentingRangeProvider")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                    has_reaction_handler: params
                        .get("hasReactionHandler")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                };
                self.controllers.write().insert(id.clone(), state.clone());
                self.emit(ExtCommentEvent::ControllerCreated { controller: state });
                Ok(json!({ "created": true, "id": id }))
            }
            "comments.updateCommentController" => {
                let id = params
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| "Missing 'id' parameter".to_string())?;
                let updated = {
                    let mut guard = self.controllers.write();
                    let entry = guard.entry(id.to_string()).or_insert_with(|| {
                        CommentControllerState {
                            id: id.to_string(),
                            ..Default::default()
                        }
                    });
                    if let Some(label) = params.get("label").and_then(Value::as_str) {
                        entry.label = label.to_string();
                    }
                    if let Some(opts) = params.get("options") {
                        entry.options = Some(opts.clone());
                    }
                    if let Some(v) = params
                        .get("hasCommentingRangeProvider")
                        .and_then(Value::as_bool)
                    {
                        entry.has_commenting_range_provider = v;
                    }
                    if let Some(v) = params.get("hasReactionHandler").and_then(Value::as_bool) {
                        entry.has_reaction_handler = v;
                    }
                    entry.clone()
                };
                self.emit(ExtCommentEvent::ControllerUpdated {
                    controller: updated,
                });
                Ok(json!({ "updated": true, "id": id }))
            }
            "comments.disposeCommentController" => {
                let id = params
                    .get("id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "Missing 'id' parameter".to_string())?;
                self.controllers.write().remove(id);
                let removed_threads: Vec<String> = {
                    let mut threads = self.threads.write();
                    let to_remove: Vec<String> = threads
                        .values()
                        .filter(|t| t.controller_id == id)
                        .map(|t| t.id.clone())
                        .collect();
                    for tid in &to_remove {
                        threads.remove(tid);
                    }
                    to_remove
                };
                for tid in removed_threads {
                    self.emit(ExtCommentEvent::ThreadDisposed {
                        id: tid,
                        controller_id: id.to_string(),
                    });
                }
                self.emit(ExtCommentEvent::ControllerDisposed { id: id.to_string() });
                Ok(json!({ "disposed": true }))
            }
            "comments.createCommentThread" => {
                let id = params
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| "Missing 'id' parameter".to_string())?
                    .to_string();
                let controller_id = params
                    .get("controllerId")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let uri = params
                    .get("uri")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let thread = CommentThreadState {
                    id: id.clone(),
                    controller_id,
                    uri,
                    range: params.get("range").cloned().filter(|v| !v.is_null()),
                    comments: parse_comments_array(params.get("comments")),
                    collapsible_state: params
                        .get("collapsibleState")
                        .and_then(Value::as_u64)
                        .unwrap_or(0) as u8,
                    can_reply: params
                        .get("canReply")
                        .and_then(Value::as_bool)
                        .unwrap_or(true),
                    context_value: params
                        .get("contextValue")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    label: params
                        .get("label")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    state: params
                        .get("state")
                        .and_then(Value::as_u64)
                        .map(|v| v as u8),
                };
                self.threads.write().insert(id.clone(), thread.clone());
                self.emit(ExtCommentEvent::ThreadCreated { thread });
                Ok(json!({ "created": true, "id": id }))
            }
            "comments.updateCommentThread" => {
                let id = params
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| "Missing 'id' parameter".to_string())?;
                let updated = {
                    let mut guard = self.threads.write();
                    let entry = guard.entry(id.to_string()).or_insert_with(|| CommentThreadState {
                        id: id.to_string(),
                        controller_id: params
                            .get("controllerId")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                        uri: params
                            .get("uri")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                        can_reply: true,
                        ..Default::default()
                    });
                    if let Some(uri) = params.get("uri").and_then(Value::as_str) {
                        entry.uri = uri.to_string();
                    }
                    if let Some(range) = params.get("range") {
                        entry.range = if range.is_null() {
                            None
                        } else {
                            Some(range.clone())
                        };
                    }
                    if let Some(comments) = params.get("comments") {
                        entry.comments = parse_comments_array(Some(comments));
                    }
                    if let Some(cs) = params.get("collapsibleState").and_then(Value::as_u64) {
                        entry.collapsible_state = cs as u8;
                    }
                    if let Some(can_reply) = params.get("canReply").and_then(Value::as_bool) {
                        entry.can_reply = can_reply;
                    }
                    if let Some(cv) = params.get("contextValue") {
                        entry.context_value = cv.as_str().map(str::to_string);
                    }
                    if let Some(lbl) = params.get("label") {
                        entry.label = lbl.as_str().map(str::to_string);
                    }
                    if let Some(st) = params.get("state") {
                        entry.state = st.as_u64().map(|v| v as u8);
                    }
                    entry.clone()
                };
                self.emit(ExtCommentEvent::ThreadUpdated { thread: updated });
                Ok(json!({ "updated": true, "id": id }))
            }
            "comments.disposeCommentThread" => {
                let id = params
                    .get("id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "Missing 'id' parameter".to_string())?;
                let removed = self.threads.write().remove(id);
                let controller_id = removed
                    .map(|t| t.controller_id)
                    .or_else(|| {
                        params
                            .get("controllerId")
                            .and_then(Value::as_str)
                            .map(str::to_string)
                    })
                    .unwrap_or_default();
                self.emit(ExtCommentEvent::ThreadDisposed {
                    id: id.to_string(),
                    controller_id,
                });
                Ok(json!({ "disposed": true }))
            }
            _ => Err(format!("Unsupported comments RPC method: {method}")),
        }
    }

    /// Invoke JS `comments.provideCommentingRanges` for `controller_id` and `document`.
    pub async fn request_commenting_ranges(
        &self,
        rpc: &RpcBridge,
        controller_id: &str,
        uri: &str,
        document: Option<Value>,
        timeout: Duration,
    ) -> Result<Value, String> {
        let mut params = json!({
            "controllerId": controller_id,
            "uri": uri,
        });
        if let (Some(doc), Some(obj)) = (document, params.as_object_mut()) {
            obj.insert("document".to_string(), doc);
        }
        rpc.request_cancellable("comments.provideCommentingRanges", params, timeout, None)
            .await
    }

    /// Invoke JS `comments.handleReaction` on a comment inside a thread.
    pub async fn request_handle_reaction(
        &self,
        rpc: &RpcBridge,
        controller_id: &str,
        thread_id: &str,
        comment_index: usize,
        reaction: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        rpc.request(
            "comments.handleReaction",
            json!({
                "controllerId": controller_id,
                "threadId": thread_id,
                "commentIndex": comment_index,
                "reaction": reaction,
            }),
            timeout,
        )
        .await
    }
}

fn parse_comments_array(raw: Option<&Value>) -> Vec<CommentData> {
    let Some(arr) = raw.and_then(Value::as_array) else {
        return Vec::new();
    };
    arr.iter()
        .map(|item| {
            let author_val = item.get("author");
            let author = CommentAuthor {
                name: author_val
                    .and_then(|a| a.get("name"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                icon_path: author_val.and_then(|a| a.get("iconPath")).cloned(),
            };
            let reactions = item
                .get("reactions")
                .and_then(Value::as_array)
                .map(|r_arr| {
                    r_arr
                        .iter()
                        .map(|r| CommentReaction {
                            label: r
                                .get("label")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string(),
                            icon_path: r.get("iconPath").cloned(),
                            count: r.get("count").and_then(Value::as_u64).unwrap_or(0) as u32,
                            author_has_reacted: r
                                .get("authorHasReacted")
                                .and_then(Value::as_bool)
                                .unwrap_or(false),
                        })
                        .collect()
                })
                .unwrap_or_default();
            CommentData {
                body: item.get("body").cloned().unwrap_or(Value::String(String::new())),
                mode: item.get("mode").and_then(Value::as_u64).unwrap_or(1) as u8,
                author,
                context_value: item
                    .get("contextValue")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                label: item
                    .get("label")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                timestamp: item
                    .get("timestamp")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                reactions,
            }
        })
        .collect()
}
