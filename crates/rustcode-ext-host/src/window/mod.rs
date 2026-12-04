//! Extension Host Window UI Management (`vscode.window.show*Message`, `showQuickPick`, `showInputBox`).

use crate::rpc::RpcBridge;
use parking_lot::{Mutex, RwLock};
use rustcode_protocols::lsp::{LspPosition, LspRange};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::oneshot;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum NotificationSeverity {
    Info,
    Warning,
    Error,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct NotificationActionItem {
    pub title: String,
    pub is_close_affordance: bool,
    pub raw: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ExtNotificationState {
    pub id: String,
    pub severity: NotificationSeverity,
    pub message: String,
    pub detail: Option<String>,
    pub modal: bool,
    pub items: Vec<NotificationActionItem>,
    pub selected_action: Option<Value>,
    pub dismissed: bool,
    pub resolved: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "promptKind", rename_all = "camelCase")]
pub enum ExtPromptKind {
    QuickPick {
        items: Vec<Value>,
        #[serde(rename = "canPickMany")]
        can_pick_many: bool,
        #[serde(rename = "placeHolder")]
        place_holder: Option<String>,
        title: Option<String>,
        #[serde(default)]
        has_on_did_select_item: bool,
        options: Value,
    },
    InputBox {
        prompt: Option<String>,
        #[serde(rename = "placeHolder")]
        place_holder: Option<String>,
        value: Option<String>,
        password: bool,
        title: Option<String>,
        #[serde(default)]
        has_validate_input: bool,
        options: Value,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ExtPromptState {
    pub id: String,
    #[serde(default)]
    pub client_id: Option<String>,
    #[serde(flatten)]
    pub kind: ExtPromptKind,
    pub response: Option<Value>,
    pub resolved: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ExtSelection {
    pub anchor: LspPosition,
    pub active: LspPosition,
    pub start: LspPosition,
    pub end: LspPosition,
    pub is_reversed: bool,
}

impl ExtSelection {
    pub fn from_range(range: LspRange) -> Self {
        Self {
            anchor: range.start,
            active: range.end,
            start: range.start,
            end: range.end,
            is_reversed: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ExtTextEditorState {
    pub id: String,
    pub document: crate::provider::OpenDocumentSnapshot,
    pub selection: ExtSelection,
    pub selections: Vec<ExtSelection>,
    pub visible_ranges: Vec<LspRange>,
    pub view_column: Option<i32>,
    pub options: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ShowTextDocumentRequest {
    pub uri: String,
    pub view_column: Option<i32>,
    pub preserve_focus: bool,
    pub preview: Option<bool>,
    pub selection: Option<LspRange>,
}

/// Active progress notification tracked from `window.startProgress`/`reportProgress`/`endProgress`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ExtProgressState {
    pub id: String,
    pub location: Value,
    pub title: Option<String>,
    pub message: Option<String>,
    pub percentage: Option<f64>,
    pub cancellable: bool,
    pub cancelled: bool,
    pub completed: bool,
}

/// Stateful `QuickPick` / `InputBox` created via `window.createQuickPick` / `window.createInputBox`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ExtQuickInputState {
    pub id: String,
    pub kind: String,
    pub visible: bool,
    pub disposed: bool,
    pub state: Value,
}

/// Registered `TextEditorDecorationType` options (`window.createTextEditorDecorationType`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ExtDecorationTypeState {
    pub key: String,
    pub options: Value,
    pub disposed: bool,
}

/// Applied decorations for a `(uri, decoration_type_key)` pair (`window.setTextEditorDecorations`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ExtEditorDecorationEntry {
    pub editor_id: Option<String>,
    pub uri: String,
    pub decoration_type_key: String,
    pub ranges_or_options: Vec<Value>,
}

/// Kind of native/workbench dialog requested by an extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ExtDialogKind {
    OpenDialog,
    SaveDialog,
    WorkspaceFolderPick,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ExtDialogRequest {
    pub id: String,
    pub kind: ExtDialogKind,
    pub options: Value,
    pub response: Option<Value>,
    pub resolved: bool,
}

/// Active color theme snapshot returned by `window.getActiveColorTheme` (`1=Light, 2=Dark, 3=HighContrast, 4=HighContrastLight`).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ExtColorTheme {
    pub kind: u8,
}

impl Default for ExtColorTheme {
    fn default() -> Self {
        Self { kind: 2 }
    }
}

/// Window focus/active state returned by `window.getWindowState`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ExtWindowFocusState {
    pub focused: bool,
    pub active: bool,
}

impl Default for ExtWindowFocusState {
    fn default() -> Self {
        Self {
            focused: true,
            active: true,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ExtTabState {
    pub label: String,
    #[serde(default)]
    pub is_active: bool,
    #[serde(default)]
    pub is_dirty: bool,
    #[serde(default)]
    pub is_pinned: bool,
    #[serde(default)]
    pub is_preview: bool,
    #[serde(default)]
    pub input: Value,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ExtTabGroupState {
    pub view_column: i32,
    #[serde(default)]
    pub is_active: bool,
    #[serde(default)]
    pub tabs: Vec<ExtTabState>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum ExtWindowEvent {
    NotificationShown {
        id: String,
        severity: NotificationSeverity,
        message: String,
        detail: Option<String>,
        modal: bool,
        items: Vec<NotificationActionItem>,
    },
    NotificationResolved {
        id: String,
        selected: Option<Value>,
        dismissed: bool,
    },
    PromptRequested {
        id: String,
        prompt: ExtPromptKind,
    },
    PromptResolved {
        id: String,
        response: Option<Value>,
    },
    DialogRequested {
        id: String,
        kind: ExtDialogKind,
        options: Value,
    },
    DialogResolved {
        id: String,
        response: Option<Value>,
    },
    ProgressStarted {
        progress: ExtProgressState,
    },
    ProgressReported {
        id: String,
        message: Option<String>,
        increment: Option<f64>,
        percentage: Option<f64>,
    },
    ProgressEnded {
        id: String,
        cancelled: bool,
    },
    QuickInputChanged {
        quick_input: ExtQuickInputState,
    },
    DecorationTypeCreated {
        key: String,
        options: Value,
    },
    DecorationTypeDisposed {
        key: String,
    },
    EditorDecorationsUpdated {
        uri: String,
        decoration_type_key: String,
        count: usize,
    },
    TextEditorRevealRequested {
        editor_id: Option<String>,
        uri: String,
        range: Value,
        reveal_type: u8,
    },
    TextEditorSnippetRequested {
        editor_id: Option<String>,
        uri: String,
        snippet: String,
        location: Option<Value>,
    },
    TextEditorEolChanged {
        editor_id: Option<String>,
        uri: String,
        eol: u8,
    },
    TextEditorSelectionsChanged {
        editor_id: Option<String>,
        uri: String,
        selections: Value,
    },
    TextEditorOptionsChanged {
        editor_id: Option<String>,
        uri: String,
        options: Value,
    },
    FileDecorationsChanged {
        provider_id: String,
        uris: Option<Vec<String>>,
    },
    CloseTabsRequested {
        tabs: Vec<Value>,
    },
}

pub type WindowEventListener = Arc<dyn Fn(&ExtWindowEvent) + Send + Sync>;
pub type NotificationResponder = Arc<dyn Fn(&ExtNotificationState) -> Option<Value> + Send + Sync>;
pub type PromptResponder = Arc<dyn Fn(&ExtPromptState) -> Option<Value> + Send + Sync>;
pub type DialogResponder = Arc<dyn Fn(&ExtDialogRequest) -> Option<Value> + Send + Sync>;

#[derive(Clone, Default)]
pub struct ExtHostWindowManager {
    notifications: Arc<RwLock<HashMap<String, ExtNotificationState>>>,
    notification_order: Arc<RwLock<Vec<String>>>,
    prompts: Arc<RwLock<HashMap<String, ExtPromptState>>>,
    prompt_order: Arc<RwLock<Vec<String>>>,
    dialogs: Arc<RwLock<HashMap<String, ExtDialogRequest>>>,
    dialog_order: Arc<RwLock<Vec<String>>>,
    pending_events: Arc<RwLock<Vec<ExtWindowEvent>>>,
    listeners: Arc<RwLock<Vec<WindowEventListener>>>,
    revision: Arc<AtomicU64>,
    next_id: Arc<AtomicU64>,
    notification_responder: Arc<RwLock<Option<NotificationResponder>>>,
    prompt_responder: Arc<RwLock<Option<PromptResponder>>>,
    dialog_responder: Arc<RwLock<Option<DialogResponder>>>,
    await_responses: Arc<AtomicBool>,
    response_timeout: Arc<RwLock<Option<Duration>>>,
    pending_notification_waiters: Arc<Mutex<HashMap<String, oneshot::Sender<Option<Value>>>>>,
    pending_prompt_waiters: Arc<Mutex<HashMap<String, oneshot::Sender<Option<Value>>>>>,
    pending_dialog_waiters: Arc<Mutex<HashMap<String, oneshot::Sender<Option<Value>>>>>,
    cancelled_client_ids: Arc<Mutex<HashSet<String>>>,
    active_editor: Arc<RwLock<Option<ExtTextEditorState>>>,
    visible_editors: Arc<RwLock<Vec<ExtTextEditorState>>>,
    pending_show_document_requests: Arc<Mutex<Vec<ShowTextDocumentRequest>>>,
    progress_items: Arc<RwLock<HashMap<String, ExtProgressState>>>,
    quick_inputs: Arc<RwLock<HashMap<String, ExtQuickInputState>>>,
    decoration_types: Arc<RwLock<HashMap<String, ExtDecorationTypeState>>>,
    editor_decorations: Arc<RwLock<HashMap<(String, String), ExtEditorDecorationEntry>>>,
    color_theme: Arc<RwLock<ExtColorTheme>>,
    window_state: Arc<RwLock<ExtWindowFocusState>>,
    tab_groups: Arc<RwLock<Vec<ExtTabGroupState>>>,
    uri_handlers: Arc<RwLock<HashSet<String>>>,
    terminal_link_providers: Arc<RwLock<HashSet<String>>>,
    terminal_profile_providers: Arc<RwLock<HashSet<String>>>,
    file_decoration_providers: Arc<RwLock<HashSet<String>>>,
    webview_panel_serializers: Arc<RwLock<HashSet<String>>>,
}

impl ExtHostWindowManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// Production configuration for desktop/workbench wiring: awaits interactive UI responses
    /// (`showInformationMessage`, `showQuickPick`, `showInputBox`, dialogs) with a generous timeout.
    pub fn production_default() -> Self {
        let mgr = Self::new();
        mgr.set_await_responses(true);
        mgr.set_response_timeout(Some(Duration::from_secs(300)));
        mgr
    }

    pub fn with_await_responses(self, enabled: bool) -> Self {
        self.set_await_responses(enabled);
        self
    }

    pub fn await_responses(&self) -> bool {
        self.await_responses.load(Ordering::SeqCst)
    }

    pub fn set_dialog_responder<F>(&self, responder: F)
    where
        F: Fn(&ExtDialogRequest) -> Option<Value> + Send + Sync + 'static,
    {
        *self.dialog_responder.write() = Some(Arc::new(responder));
    }

    pub fn clear_dialog_responder(&self) {
        *self.dialog_responder.write() = None;
    }

    pub fn list_dialogs(&self) -> Vec<ExtDialogRequest> {
        let order = self.dialog_order.read();
        let map = self.dialogs.read();
        order.iter().filter_map(|id| map.get(id).cloned()).collect()
    }

    pub fn active_dialogs(&self) -> Vec<ExtDialogRequest> {
        self.list_dialogs()
            .into_iter()
            .filter(|d| !d.resolved)
            .collect()
    }

    pub fn respond_dialog(&self, id: &str, response: Option<Value>) -> bool {
        {
            let mut map = self.dialogs.write();
            let Some(req) = map.get_mut(id) else {
                return false;
            };
            if req.resolved {
                return false;
            }
            req.response = response.clone();
            req.resolved = true;
        }
        self.emit(ExtWindowEvent::DialogResolved {
            id: id.to_string(),
            response: response.clone(),
        });
        if let Some(tx) = self.pending_dialog_waiters.lock().remove(id) {
            let _ = tx.send(response);
        }
        true
    }

    // -------------------------------------------------------------------------
    // Progress, QuickInput, Decorations, Theme, WindowState, TabGroups, Providers
    // -------------------------------------------------------------------------

    pub fn list_progress(&self) -> Vec<ExtProgressState> {
        let mut out: Vec<_> = self.progress_items.read().values().cloned().collect();
        out.sort_by(|a, b| a.id.cmp(&b.id));
        out
    }

    pub fn active_progress(&self) -> Vec<ExtProgressState> {
        self.list_progress()
            .into_iter()
            .filter(|p| !p.completed)
            .collect()
    }

    pub fn get_progress(&self, id: &str) -> Option<ExtProgressState> {
        self.progress_items.read().get(id).cloned()
    }

    pub fn cancel_progress(&self, rpc: &RpcBridge, id: &str) -> bool {
        let mut found = false;
        if let Some(p) = self.progress_items.write().get_mut(id) {
            if p.cancellable && !p.completed {
                p.cancelled = true;
                found = true;
            }
        }
        if found {
            rpc.notify("window.cancelProgress", json!({ "id": id }));
            self.revision.fetch_add(1, Ordering::SeqCst);
        }
        found
    }

    pub fn list_quick_inputs(&self) -> Vec<ExtQuickInputState> {
        let mut out: Vec<_> = self.quick_inputs.read().values().cloned().collect();
        out.sort_by(|a, b| a.id.cmp(&b.id));
        out
    }

    pub fn get_quick_input(&self, id: &str) -> Option<ExtQuickInputState> {
        self.quick_inputs.read().get(id).cloned()
    }

    /// Emit a stateful `window.quickInputEvent` notification back to JS (`didChangeValue`,
    /// `didAccept`, `didHide`, `didChangeSelection`, `didChangeActive`, `didTriggerButton`,
    /// `didTriggerItemButton`). Also normalizes short aliases (`changeValue`, `accept`, etc.).
    pub fn emit_quick_input_event(
        &self,
        rpc: &RpcBridge,
        id: &str,
        event: &str,
        extra: Value,
    ) {
        let canonical = match event {
            "changeValue" => "didChangeValue",
            "accept" => "didAccept",
            "hide" => "didHide",
            "changeSelection" => "didChangeSelection",
            "changeActive" => "didChangeActive",
            "triggerButton" => "didTriggerButton",
            "triggerItemButton" => "didTriggerItemButton",
            other => other,
        };
        let mut obj = match extra {
            Value::Object(map) => map,
            _ => serde_json::Map::new(),
        };
        obj.insert("id".to_string(), Value::String(id.to_string()));
        obj.insert("event".to_string(), Value::String(canonical.to_string()));
        rpc.notify("window.quickInputEvent", Value::Object(obj));
    }

    pub fn list_decoration_types(&self) -> Vec<ExtDecorationTypeState> {
        let mut out: Vec<_> = self
            .decoration_types
            .read()
            .values()
            .filter(|d| !d.disposed)
            .cloned()
            .collect();
        out.sort_by(|a, b| a.key.cmp(&b.key));
        out
    }

    pub fn get_decoration_type(&self, key: &str) -> Option<ExtDecorationTypeState> {
        self.decoration_types.read().get(key).cloned()
    }

    pub fn decorations_for_uri(&self, uri: &str) -> Vec<ExtEditorDecorationEntry> {
        let mut out: Vec<_> = self
            .editor_decorations
            .read()
            .values()
            .filter(|e| e.uri == uri)
            .cloned()
            .collect();
        out.sort_by(|a, b| a.decoration_type_key.cmp(&b.decoration_type_key));
        out
    }

    pub fn active_color_theme(&self) -> ExtColorTheme {
        *self.color_theme.read()
    }

    pub fn set_active_color_theme(&self, theme: ExtColorTheme, rpc: Option<&RpcBridge>) {
        *self.color_theme.write() = theme;
        self.revision.fetch_add(1, Ordering::SeqCst);
        if let Some(rpc) = rpc {
            rpc.notify(
                "window.onDidChangeActiveColorTheme",
                json!({ "kind": theme.kind }),
            );
        }
    }

    pub fn window_focus_state(&self) -> ExtWindowFocusState {
        *self.window_state.read()
    }

    pub fn set_window_focus_state(&self, state: ExtWindowFocusState, rpc: Option<&RpcBridge>) {
        *self.window_state.write() = state;
        self.revision.fetch_add(1, Ordering::SeqCst);
        if let Some(rpc) = rpc {
            rpc.notify(
                "window.onDidChangeWindowState",
                json!({ "focused": state.focused, "active": state.active }),
            );
        }
    }

    pub fn tab_groups(&self) -> Vec<ExtTabGroupState> {
        self.tab_groups.read().clone()
    }

    pub fn set_tab_groups(&self, groups: Vec<ExtTabGroupState>, rpc: Option<&RpcBridge>) {
        let payload = serde_json::to_value(&groups).unwrap_or_else(|_| json!([]));
        *self.tab_groups.write() = groups;
        self.revision.fetch_add(1, Ordering::SeqCst);
        if let Some(rpc) = rpc {
            rpc.notify(
                "window.onDidChangeTabGroups",
                json!({ "all": payload, "opened": [], "closed": [], "changed": [] }),
            );
        }
    }

    pub fn notify_tabs_changed(
        &self,
        rpc: &RpcBridge,
        opened: Vec<Value>,
        closed: Vec<Value>,
        changed: Vec<Value>,
    ) {
        rpc.notify(
            "window.onDidChangeTabs",
            json!({ "opened": opened, "closed": closed, "changed": changed }),
        );
    }

    pub fn uri_handlers(&self) -> Vec<String> {
        let mut out: Vec<_> = self.uri_handlers.read().iter().cloned().collect();
        out.sort();
        out
    }

    pub fn terminal_link_providers(&self) -> Vec<String> {
        let mut out: Vec<_> = self.terminal_link_providers.read().iter().cloned().collect();
        out.sort();
        out
    }

    pub fn terminal_profile_providers(&self) -> Vec<String> {
        let mut out: Vec<_> = self
            .terminal_profile_providers
            .read()
            .iter()
            .cloned()
            .collect();
        out.sort();
        out
    }

    pub fn file_decoration_providers(&self) -> Vec<String> {
        let mut out: Vec<_> = self
            .file_decoration_providers
            .read()
            .iter()
            .cloned()
            .collect();
        out.sort();
        out
    }

    pub fn webview_panel_serializers(&self) -> Vec<String> {
        let mut out: Vec<_> = self
            .webview_panel_serializers
            .read()
            .iter()
            .cloned()
            .collect();
        out.sort();
        out
    }

    pub async fn request_handle_uri(
        &self,
        rpc: &RpcBridge,
        handler_id: &str,
        uri: &str,
        timeout: Duration,
    ) -> Result<Value, String> {
        rpc.request(
            "window.handleUri",
            json!({ "id": handler_id, "uri": uri }),
            timeout,
        )
        .await
    }

    pub async fn request_provide_terminal_links(
        &self,
        rpc: &RpcBridge,
        provider_id: &str,
        line: &str,
        terminal_id: Option<&str>,
        timeout: Duration,
    ) -> Result<Value, String> {
        rpc.request_cancellable(
            "window.provideTerminalLinks",
            json!({ "providerId": provider_id, "line": line, "terminalId": terminal_id }),
            timeout,
            None,
        )
        .await
    }

    pub async fn request_handle_terminal_link(
        &self,
        rpc: &RpcBridge,
        provider_id: &str,
        link: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        rpc.request(
            "window.handleTerminalLink",
            json!({ "providerId": provider_id, "link": link }),
            timeout,
        )
        .await
    }

    pub async fn request_provide_terminal_profile(
        &self,
        rpc: &RpcBridge,
        id: &str,
        timeout: Duration,
    ) -> Result<Value, String> {
        rpc.request_cancellable(
            "window.provideTerminalProfile",
            json!({ "id": id }),
            timeout,
            None,
        )
        .await
    }

    pub async fn request_provide_file_decoration(
        &self,
        rpc: &RpcBridge,
        provider_id: &str,
        uri: &str,
        timeout: Duration,
    ) -> Result<Value, String> {
        rpc.request_cancellable(
            "window.provideFileDecoration",
            json!({ "providerId": provider_id, "uri": uri }),
            timeout,
            None,
        )
        .await
    }

    pub async fn request_deserialize_webview_panel(
        &self,
        rpc: &RpcBridge,
        view_type: &str,
        panel_id: &str,
        title: &str,
        state: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        rpc.request(
            "window.deserializeWebviewPanel",
            json!({
                "viewType": view_type,
                "panelId": panel_id,
                "title": title,
                "state": state,
            }),
            timeout,
        )
        .await
    }

    pub fn revision(&self) -> u64 {
        self.revision.load(Ordering::SeqCst)
    }

    pub fn take_pending_events(&self) -> Vec<ExtWindowEvent> {
        std::mem::take(&mut *self.pending_events.write())
    }

    pub fn on_window_event<F>(&self, listener: F)
    where
        F: Fn(&ExtWindowEvent) + Send + Sync + 'static,
    {
        self.listeners.write().push(Arc::new(listener));
    }

    pub fn set_notification_responder<F>(&self, responder: F)
    where
        F: Fn(&ExtNotificationState) -> Option<Value> + Send + Sync + 'static,
    {
        *self.notification_responder.write() = Some(Arc::new(responder));
    }

    pub fn clear_notification_responder(&self) {
        *self.notification_responder.write() = None;
    }

    pub fn set_prompt_responder<F>(&self, responder: F)
    where
        F: Fn(&ExtPromptState) -> Option<Value> + Send + Sync + 'static,
    {
        *self.prompt_responder.write() = Some(Arc::new(responder));
    }

    pub fn clear_prompt_responder(&self) {
        *self.prompt_responder.write() = None;
    }

    pub fn set_await_responses(&self, enabled: bool) {
        self.await_responses.store(enabled, Ordering::SeqCst);
    }

    pub fn set_response_timeout(&self, timeout: Option<Duration>) {
        *self.response_timeout.write() = timeout;
    }

    fn emit(&self, event: ExtWindowEvent) {
        self.revision.fetch_add(1, Ordering::SeqCst);
        self.pending_events.write().push(event.clone());
        let listeners = self.listeners.read().clone();
        for listener in listeners {
            listener(&event);
        }
    }

    fn next_notif_id(&self) -> String {
        let n = self.next_id.fetch_add(1, Ordering::SeqCst) + 1;
        format!("notif_{}", n)
    }

    fn next_prompt_id(&self) -> String {
        let n = self.next_id.fetch_add(1, Ordering::SeqCst) + 1;
        format!("prompt_{}", n)
    }

    pub fn list_notifications(&self) -> Vec<ExtNotificationState> {
        let order = self.notification_order.read();
        let map = self.notifications.read();
        order.iter().filter_map(|id| map.get(id).cloned()).collect()
    }

    pub fn active_notifications(&self) -> Vec<ExtNotificationState> {
        self.list_notifications()
            .into_iter()
            .filter(|n| !n.dismissed && !n.resolved)
            .collect()
    }

    pub fn get_notification(&self, id: &str) -> Option<ExtNotificationState> {
        self.notifications.read().get(id).cloned()
    }

    pub fn list_prompts(&self) -> Vec<ExtPromptState> {
        let order = self.prompt_order.read();
        let map = self.prompts.read();
        order.iter().filter_map(|id| map.get(id).cloned()).collect()
    }

    pub fn active_prompts(&self) -> Vec<ExtPromptState> {
        self.list_prompts()
            .into_iter()
            .filter(|p| !p.resolved)
            .collect()
    }

    pub fn get_prompt(&self, id: &str) -> Option<ExtPromptState> {
        self.prompts.read().get(id).cloned()
    }

    pub fn cancel_prompt(&self, id_or_client_id: &str) -> bool {
        let target_id = {
            let map = self.prompts.read();
            if map.get(id_or_client_id).is_some_and(|p| !p.resolved) {
                Some(id_or_client_id.to_string())
            } else {
                map.values()
                    .find(|p| !p.resolved && p.client_id.as_deref() == Some(id_or_client_id))
                    .map(|p| p.id.clone())
            }
        };
        if let Some(id) = target_id {
            self.respond_prompt(&id, None)
        } else {
            self.cancelled_client_ids
                .lock()
                .insert(id_or_client_id.to_string());
            false
        }
    }

    pub fn active_editor(&self) -> Option<ExtTextEditorState> {
        self.active_editor.read().clone()
    }

    pub fn set_active_editor(&self, editor: Option<ExtTextEditorState>) {
        *self.active_editor.write() = editor;
    }

    pub fn visible_editors(&self) -> Vec<ExtTextEditorState> {
        self.visible_editors.read().clone()
    }

    pub fn set_visible_editors(&self, editors: Vec<ExtTextEditorState>) {
        *self.visible_editors.write() = editors;
    }

    pub fn push_show_document_request(&self, req: ShowTextDocumentRequest) {
        self.pending_show_document_requests.lock().push(req);
    }

    pub fn take_pending_show_document_requests(&self) -> Vec<ShowTextDocumentRequest> {
        std::mem::take(&mut *self.pending_show_document_requests.lock())
    }

    pub fn respond_notification(&self, id: &str, selection: Option<Value>) -> bool {
        let (normalized, dismissed) = {
            let mut map = self.notifications.write();
            let Some(state) = map.get_mut(id) else {
                return false;
            };
            if state.resolved {
                return false;
            }

            let (sel, is_dismissed) = match selection {
                None | Some(Value::Null) => (None, true),
                Some(Value::String(s)) => {
                    let matched = state
                        .items
                        .iter()
                        .find(|item| item.title == s)
                        .map(|item| item.raw.clone())
                        .unwrap_or(Value::String(s));
                    (Some(matched), false)
                }
                Some(other) => (Some(other), false),
            };

            state.selected_action = sel.clone();
            state.dismissed = is_dismissed;
            state.resolved = true;
            (sel, is_dismissed)
        };

        self.emit(ExtWindowEvent::NotificationResolved {
            id: id.to_string(),
            selected: normalized.clone(),
            dismissed,
        });

        if let Some(tx) = self.pending_notification_waiters.lock().remove(id) {
            let _ = tx.send(normalized);
        }
        true
    }

    pub fn dismiss_notification(&self, id: &str) -> bool {
        self.respond_notification(id, None)
    }

    pub fn respond_prompt(&self, id: &str, value: Option<Value>) -> bool {
        let normalized = {
            let mut map = self.prompts.write();
            let Some(state) = map.get_mut(id) else {
                return false;
            };
            if state.resolved {
                return false;
            }

            let norm = match &state.kind {
                ExtPromptKind::QuickPick {
                    items,
                    can_pick_many,
                    ..
                } => normalize_quick_pick_response(value, items, *can_pick_many),
                ExtPromptKind::InputBox { .. } => match value {
                    None | Some(Value::Null) => None,
                    Some(Value::String(s)) => Some(Value::String(s)),
                    Some(other) => Some(other),
                },
            };

            state.response = norm.clone();
            state.resolved = true;
            norm
        };

        self.emit(ExtWindowEvent::PromptResolved {
            id: id.to_string(),
            response: normalized.clone(),
        });

        if let Some(tx) = self.pending_prompt_waiters.lock().remove(id) {
            let _ = tx.send(normalized);
        }
        true
    }

    pub async fn handle_rpc_call(&self, method: &str, params: &Value) -> Result<Value, String> {
        match method {
            "window.showInformationMessage" => {
                self.handle_show_message(NotificationSeverity::Info, params)
                    .await
            }
            "window.showWarningMessage" => {
                self.handle_show_message(NotificationSeverity::Warning, params)
                    .await
            }
            "window.showErrorMessage" => {
                self.handle_show_message(NotificationSeverity::Error, params)
                    .await
            }
            "window.showQuickPick" => self.handle_show_quick_pick(params).await,
            "window.showInputBox" => self.handle_show_input_box(params).await,
            "window.cancelPrompt" => {
                let target = params
                    .get("id")
                    .or_else(|| params.get("clientId"))
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| "Missing string 'id' or 'clientId' parameter".to_string())?;
                let cancelled = self.cancel_prompt(target);
                Ok(json!({ "cancelled": cancelled }))
            }
            "window.showOpenDialog" => {
                self.dispatch_dialog(
                    ExtDialogKind::OpenDialog,
                    params.get("options").cloned().unwrap_or_else(|| json!({})),
                )
                .await
            }
            "window.showSaveDialog" => {
                self.dispatch_dialog(
                    ExtDialogKind::SaveDialog,
                    params.get("options").cloned().unwrap_or_else(|| json!({})),
                )
                .await
            }
            "window.showWorkspaceFolderPick" => {
                self.dispatch_dialog(
                    ExtDialogKind::WorkspaceFolderPick,
                    params.get("options").cloned().unwrap_or_else(|| json!({})),
                )
                .await
            }
            "window.startProgress" => {
                let id = params
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| {
                        let n = self.next_id.fetch_add(1, Ordering::SeqCst) + 1;
                        format!("progress_{n}")
                    });
                let state = ExtProgressState {
                    id: id.clone(),
                    location: params.get("location").cloned().unwrap_or(json!(15)),
                    title: params.get("title").and_then(Value::as_str).map(str::to_string),
                    message: None,
                    percentage: None,
                    cancellable: params
                        .get("cancellable")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                    cancelled: false,
                    completed: false,
                };
                self.progress_items.write().insert(id.clone(), state.clone());
                self.emit(ExtWindowEvent::ProgressStarted { progress: state });
                Ok(json!({ "started": true, "id": id }))
            }
            "window.reportProgress" => {
                let id = params
                    .get("id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "Missing string 'id' parameter".to_string())?;
                let message = params
                    .get("message")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let increment = params.get("increment").and_then(Value::as_f64);
                let percentage = {
                    let mut guard = self.progress_items.write();
                    if let Some(p) = guard.get_mut(id) {
                        if let Some(m) = &message {
                            p.message = Some(m.clone());
                        }
                        if let Some(inc) = increment {
                            let cur = p.percentage.unwrap_or(0.0);
                            p.percentage = Some((cur + inc).clamp(0.0, 100.0));
                        }
                        p.percentage
                    } else {
                        increment.map(|inc| inc.clamp(0.0, 100.0))
                    }
                };
                self.emit(ExtWindowEvent::ProgressReported {
                    id: id.to_string(),
                    message,
                    increment,
                    percentage,
                });
                Ok(json!({ "reported": true, "id": id, "percentage": percentage }))
            }
            "window.endProgress" => {
                let id = params
                    .get("id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "Missing string 'id' parameter".to_string())?;
                let cancelled = {
                    let mut guard = self.progress_items.write();
                    if let Some(p) = guard.get_mut(id) {
                        p.completed = true;
                        p.cancelled
                    } else {
                        false
                    }
                };
                self.emit(ExtWindowEvent::ProgressEnded {
                    id: id.to_string(),
                    cancelled,
                });
                Ok(json!({ "ended": true, "id": id }))
            }
            "window.createQuickInput" => {
                let id = params
                    .get("id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "Missing string 'id' parameter".to_string())?
                    .to_string();
                let kind = params
                    .get("kind")
                    .and_then(Value::as_str)
                    .unwrap_or("quickPick")
                    .to_string();
                let state = ExtQuickInputState {
                    id: id.clone(),
                    kind,
                    visible: false,
                    disposed: false,
                    state: params.get("state").cloned().unwrap_or_else(|| params.clone()),
                };
                self.quick_inputs.write().insert(id.clone(), state.clone());
                self.emit(ExtWindowEvent::QuickInputChanged { quick_input: state });
                Ok(json!({ "created": true, "id": id }))
            }
            "window.updateQuickInput" => {
                let id = params
                    .get("id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "Missing string 'id' parameter".to_string())?;
                let updated = {
                    let mut guard = self.quick_inputs.write();
                    let entry = guard.entry(id.to_string()).or_insert_with(|| ExtQuickInputState {
                        id: id.to_string(),
                        kind: "quickPick".to_string(),
                        visible: false,
                        disposed: false,
                        state: json!({}),
                    });
                    let st = params.get("state").unwrap_or(params);
                    entry.state = st.clone();
                    entry.clone()
                };
                self.emit(ExtWindowEvent::QuickInputChanged {
                    quick_input: updated,
                });
                Ok(json!({ "updated": true, "id": id }))
            }
            "window.showQuickInput" => {
                let id = params
                    .get("id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "Missing string 'id' parameter".to_string())?;
                let updated = {
                    let mut guard = self.quick_inputs.write();
                    let entry = guard.entry(id.to_string()).or_insert_with(|| ExtQuickInputState {
                        id: id.to_string(),
                        kind: params
                            .get("kind")
                            .and_then(Value::as_str)
                            .unwrap_or("quickPick")
                            .to_string(),
                        visible: true,
                        disposed: false,
                        state: json!({}),
                    });
                    entry.visible = true;
                    let st = params.get("state").unwrap_or(params);
                    entry.state = st.clone();
                    entry.clone()
                };
                self.emit(ExtWindowEvent::QuickInputChanged {
                    quick_input: updated,
                });
                Ok(json!({ "shown": true, "id": id }))
            }
            "window.hideQuickInput" => {
                let id = params
                    .get("id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "Missing string 'id' parameter".to_string())?;
                let updated = {
                    let mut guard = self.quick_inputs.write();
                    if let Some(entry) = guard.get_mut(id) {
                        entry.visible = false;
                        Some(entry.clone())
                    } else {
                        None
                    }
                };
                if let Some(qi) = updated {
                    self.emit(ExtWindowEvent::QuickInputChanged { quick_input: qi });
                }
                Ok(json!({ "hidden": true, "id": id }))
            }
            "window.disposeQuickInput" => {
                let id = params
                    .get("id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "Missing string 'id' parameter".to_string())?;
                let updated = {
                    let mut guard = self.quick_inputs.write();
                    if let Some(entry) = guard.get_mut(id) {
                        entry.visible = false;
                        entry.disposed = true;
                        Some(entry.clone())
                    } else {
                        None
                    }
                };
                if let Some(qi) = updated {
                    self.emit(ExtWindowEvent::QuickInputChanged { quick_input: qi });
                }
                Ok(json!({ "disposed": true, "id": id }))
            }
            "window.createTextEditorDecorationType" => {
                let key = params
                    .get("key")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "Missing string 'key' parameter".to_string())?
                    .to_string();
                let options = params.get("options").cloned().unwrap_or_else(|| json!({}));
                self.decoration_types.write().insert(
                    key.clone(),
                    ExtDecorationTypeState {
                        key: key.clone(),
                        options: options.clone(),
                        disposed: false,
                    },
                );
                self.emit(ExtWindowEvent::DecorationTypeCreated {
                    key: key.clone(),
                    options,
                });
                Ok(json!({ "created": true, "key": key }))
            }
            "window.disposeTextEditorDecorationType" => {
                let key = params
                    .get("key")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "Missing string 'key' parameter".to_string())?;
                if let Some(d) = self.decoration_types.write().get_mut(key) {
                    d.disposed = true;
                }
                self.editor_decorations
                    .write()
                    .retain(|(_, k), _| k != key);
                self.emit(ExtWindowEvent::DecorationTypeDisposed {
                    key: key.to_string(),
                });
                Ok(json!({ "disposed": true, "key": key }))
            }
            "window.setTextEditorDecorations" => {
                let uri = params
                    .get("uri")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let key = params
                    .get("decorationTypeKey")
                    .or_else(|| params.get("key"))
                    .and_then(Value::as_str)
                    .ok_or_else(|| "Missing 'decorationTypeKey' parameter".to_string())?
                    .to_string();
                let editor_id = params
                    .get("editorId")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let ranges_or_options = params
                    .get("decorations")
                    .or_else(|| params.get("rangesOrOptions"))
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let count = ranges_or_options.len();
                let map_key = (uri.clone(), key.clone());
                if ranges_or_options.is_empty() {
                    self.editor_decorations.write().remove(&map_key);
                } else {
                    self.editor_decorations.write().insert(
                        map_key,
                        ExtEditorDecorationEntry {
                            editor_id,
                            uri: uri.clone(),
                            decoration_type_key: key.clone(),
                            ranges_or_options,
                        },
                    );
                }
                self.emit(ExtWindowEvent::EditorDecorationsUpdated {
                    uri,
                    decoration_type_key: key,
                    count,
                });
                Ok(json!({ "updated": true, "count": count }))
            }
            "window.revealTextEditorRange" => {
                let editor_id = params
                    .get("editorId")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let uri = params
                    .get("uri")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let range = params.get("range").cloned().unwrap_or(Value::Null);
                let reveal_type = params
                    .get("revealType")
                    .and_then(Value::as_u64)
                    .unwrap_or(0) as u8;
                self.emit(ExtWindowEvent::TextEditorRevealRequested {
                    editor_id,
                    uri,
                    range,
                    reveal_type,
                });
                Ok(json!({ "revealed": true }))
            }
            "window.insertSnippet" => {
                let editor_id = params
                    .get("editorId")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let uri = params
                    .get("uri")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let snippet = params
                    .get("snippet")
                    .and_then(|v| {
                        v.as_str()
                            .or_else(|| v.get("value").and_then(Value::as_str))
                    })
                    .unwrap_or("")
                    .to_string();
                let location = params
                    .get("location")
                    .or_else(|| params.get("locations"))
                    .cloned();
                self.emit(ExtWindowEvent::TextEditorSnippetRequested {
                    editor_id,
                    uri,
                    snippet,
                    location,
                });
                Ok(json!(true))
            }
            "window.setTextEditorEol" => {
                let editor_id = params
                    .get("editorId")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let uri = params
                    .get("uri")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let eol = params.get("eol").and_then(Value::as_u64).unwrap_or(1) as u8;
                self.emit(ExtWindowEvent::TextEditorEolChanged {
                    editor_id,
                    uri,
                    eol,
                });
                Ok(json!(true))
            }
            "window.showTextEditor" => {
                let uri = params
                    .get("uri")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let view_column = params
                    .get("viewColumn")
                    .and_then(Value::as_i64)
                    .map(|c| c as i32);
                if !uri.is_empty() {
                    self.push_show_document_request(ShowTextDocumentRequest {
                        uri,
                        view_column,
                        preserve_focus: false,
                        preview: None,
                        selection: None,
                    });
                }
                Ok(json!({ "shown": true }))
            }
            "window.hideTextEditor" => Ok(json!({ "hidden": true })),
            "window.setTextEditorSelections" => {
                let editor_id = params
                    .get("editorId")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let uri = params
                    .get("uri")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let selections = params
                    .get("selections")
                    .cloned()
                    .unwrap_or_else(|| json!([]));
                self.emit(ExtWindowEvent::TextEditorSelectionsChanged {
                    editor_id,
                    uri,
                    selections,
                });
                Ok(json!({ "updated": true }))
            }
            "window.setTextEditorOptions" => {
                let editor_id = params
                    .get("editorId")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let uri = params
                    .get("uri")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let options = params.get("options").cloned().unwrap_or_else(|| json!({}));
                self.emit(ExtWindowEvent::TextEditorOptionsChanged {
                    editor_id,
                    uri,
                    options,
                });
                Ok(json!({ "updated": true }))
            }
            "window.registerUriHandler" => {
                if let Some(id) = params.get("id").and_then(Value::as_str) {
                    self.uri_handlers.write().insert(id.to_string());
                    self.revision.fetch_add(1, Ordering::SeqCst);
                }
                Ok(json!({ "registered": true }))
            }
            "window.unregisterUriHandler" => {
                if let Some(id) = params.get("id").and_then(Value::as_str) {
                    self.uri_handlers.write().remove(id);
                    self.revision.fetch_add(1, Ordering::SeqCst);
                }
                Ok(json!({ "unregistered": true }))
            }
            "window.registerTerminalLinkProvider" => {
                if let Some(id) = params.get("id").and_then(Value::as_str) {
                    self.terminal_link_providers.write().insert(id.to_string());
                    self.revision.fetch_add(1, Ordering::SeqCst);
                }
                Ok(json!({ "registered": true }))
            }
            "window.unregisterTerminalLinkProvider" => {
                if let Some(id) = params.get("id").and_then(Value::as_str) {
                    self.terminal_link_providers.write().remove(id);
                    self.revision.fetch_add(1, Ordering::SeqCst);
                }
                Ok(json!({ "unregistered": true }))
            }
            "window.registerTerminalProfileProvider" => {
                if let Some(id) = params.get("id").and_then(Value::as_str) {
                    self.terminal_profile_providers
                        .write()
                        .insert(id.to_string());
                    self.revision.fetch_add(1, Ordering::SeqCst);
                }
                Ok(json!({ "registered": true }))
            }
            "window.unregisterTerminalProfileProvider" => {
                if let Some(id) = params.get("id").and_then(Value::as_str) {
                    self.terminal_profile_providers.write().remove(id);
                    self.revision.fetch_add(1, Ordering::SeqCst);
                }
                Ok(json!({ "unregistered": true }))
            }
            "window.registerFileDecorationProvider" => {
                if let Some(id) = params.get("id").and_then(Value::as_str) {
                    self.file_decoration_providers
                        .write()
                        .insert(id.to_string());
                    self.revision.fetch_add(1, Ordering::SeqCst);
                }
                Ok(json!({ "registered": true }))
            }
            "window.unregisterFileDecorationProvider" => {
                if let Some(id) = params.get("id").and_then(Value::as_str) {
                    self.file_decoration_providers.write().remove(id);
                    self.revision.fetch_add(1, Ordering::SeqCst);
                }
                Ok(json!({ "unregistered": true }))
            }
            "window.onDidChangeFileDecorations" => {
                let provider_id = params
                    .get("providerId")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let uris = params.get("uris").and_then(Value::as_array).map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect()
                });
                self.emit(ExtWindowEvent::FileDecorationsChanged { provider_id, uris });
                Ok(json!({ "recorded": true }))
            }
            "window.registerWebviewPanelSerializer" => {
                if let Some(vt) = params.get("viewType").and_then(Value::as_str) {
                    self.webview_panel_serializers
                        .write()
                        .insert(vt.to_string());
                    self.revision.fetch_add(1, Ordering::SeqCst);
                }
                Ok(json!({ "registered": true }))
            }
            "window.unregisterWebviewPanelSerializer" => {
                if let Some(vt) = params.get("viewType").and_then(Value::as_str) {
                    self.webview_panel_serializers.write().remove(vt);
                    self.revision.fetch_add(1, Ordering::SeqCst);
                }
                Ok(json!({ "unregistered": true }))
            }
            "window.getActiveColorTheme" => {
                let theme = self.active_color_theme();
                Ok(json!({ "kind": theme.kind }))
            }
            "window.getWindowState" => {
                let st = self.window_focus_state();
                Ok(json!({ "focused": st.focused, "active": st.active }))
            }
            "window.getTabGroups" => {
                let groups = self.tab_groups();
                Ok(serde_json::to_value(groups).unwrap_or_else(|_| json!([])))
            }
            "window.closeTabs" => {
                let tabs = params
                    .get("tabs")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                self.emit(ExtWindowEvent::CloseTabsRequested { tabs });
                Ok(json!(true))
            }
            _ => Err(format!("Unsupported window RPC method: {}", method)),
        }
    }

    async fn dispatch_dialog(
        &self,
        kind: ExtDialogKind,
        options: Value,
    ) -> Result<Value, String> {
        let n = self.next_id.fetch_add(1, Ordering::SeqCst) + 1;
        let id = format!("dialog_{n}");
        let req = ExtDialogRequest {
            id: id.clone(),
            kind,
            options: options.clone(),
            response: None,
            resolved: false,
        };

        let should_await =
            self.dialog_responder.read().is_none() && self.await_responses.load(Ordering::SeqCst);
        let rx_opt = if should_await {
            let (tx, rx) = oneshot::channel();
            self.pending_dialog_waiters.lock().insert(id.clone(), tx);
            Some(rx)
        } else {
            None
        };

        {
            self.dialogs.write().insert(id.clone(), req.clone());
            self.dialog_order.write().push(id.clone());
        }
        self.emit(ExtWindowEvent::DialogRequested {
            id: id.clone(),
            kind,
            options,
        });

        let responder_opt = self.dialog_responder.read().clone();
        if let Some(responder) = responder_opt {
            let result = responder(&req);
            self.respond_dialog(&id, result);
            let final_val = self
                .dialogs
                .read()
                .get(&id)
                .and_then(|d| d.response.clone())
                .unwrap_or(Value::Null);
            return Ok(final_val);
        }

        if let Some(rx) = rx_opt {
            let timeout_opt = *self.response_timeout.read();
            let resolved = match timeout_opt {
                Some(dur) => match tokio::time::timeout(dur, rx).await {
                    Ok(Ok(val)) => val,
                    _ => {
                        self.pending_dialog_waiters.lock().remove(&id);
                        self.respond_dialog(&id, None);
                        None
                    }
                },
                None => match rx.await {
                    Ok(val) => val,
                    Err(_) => {
                        self.pending_dialog_waiters.lock().remove(&id);
                        self.respond_dialog(&id, None);
                        None
                    }
                },
            };
            return Ok(resolved.unwrap_or(Value::Null));
        }

        Ok(Value::Null)
    }

    async fn handle_show_message(
        &self,
        severity: NotificationSeverity,
        params: &Value,
    ) -> Result<Value, String> {
        let message = params
            .get("message")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        let mut modal = params
            .get("options")
            .and_then(|o| o.get("modal"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let mut detail = params
            .get("options")
            .and_then(|o| o.get("detail"))
            .and_then(|v| v.as_str())
            .map(ToString::to_string);

        let raw_items = params
            .get("items")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();

        let mut action_slice: &[Value] = &raw_items;
        if let Some(first) = raw_items.first() {
            if is_message_options_object(first) {
                if let Some(m) = first.get("modal").and_then(|v| v.as_bool()) {
                    modal = m;
                }
                if detail.is_none() {
                    detail = first
                        .get("detail")
                        .and_then(|v| v.as_str())
                        .map(ToString::to_string);
                }
                action_slice = &raw_items[1..];
            }
        }

        let items: Vec<NotificationActionItem> = action_slice
            .iter()
            .filter_map(parse_notification_action_item)
            .collect();

        let id = self.next_notif_id();
        let state = ExtNotificationState {
            id: id.clone(),
            severity,
            message: message.clone(),
            detail: detail.clone(),
            modal,
            items: items.clone(),
            selected_action: None,
            dismissed: false,
            resolved: false,
        };

        let should_await = self.notification_responder.read().is_none()
            && self.await_responses.load(Ordering::SeqCst);
        let rx_opt = if should_await {
            let (tx, rx) = oneshot::channel();
            self.pending_notification_waiters
                .lock()
                .insert(id.clone(), tx);
            Some(rx)
        } else {
            None
        };

        {
            self.notifications.write().insert(id.clone(), state.clone());
            self.notification_order.write().push(id.clone());
        }

        self.emit(ExtWindowEvent::NotificationShown {
            id: id.clone(),
            severity,
            message,
            detail,
            modal,
            items,
        });

        let responder_opt = self.notification_responder.read().clone();
        if let Some(responder) = responder_opt {
            let result = responder(&state);
            self.respond_notification(&id, result);
            let final_val = self
                .notifications
                .read()
                .get(&id)
                .and_then(|s| s.selected_action.clone())
                .unwrap_or(Value::Null);
            return Ok(final_val);
        }

        if let Some(rx) = rx_opt {
            struct NotificationWaiterGuard<'a> {
                mgr: &'a ExtHostWindowManager,
                id: String,
                active: bool,
            }
            impl Drop for NotificationWaiterGuard<'_> {
                fn drop(&mut self) {
                    if self.active {
                        self.mgr.pending_notification_waiters.lock().remove(&self.id);
                        self.mgr.dismiss_notification(&self.id);
                    }
                }
            }

            let mut guard = NotificationWaiterGuard {
                mgr: self,
                id: id.clone(),
                active: true,
            };
            let timeout_opt = *self.response_timeout.read();
            let resolved = match timeout_opt {
                Some(dur) => match tokio::time::timeout(dur, rx).await {
                    Ok(Ok(val)) => {
                        guard.active = false;
                        val
                    }
                    _ => {
                        drop(guard);
                        None
                    }
                },
                None => match rx.await {
                    Ok(val) => {
                        guard.active = false;
                        val
                    }
                    Err(_) => {
                        drop(guard);
                        None
                    }
                },
            };
            return Ok(resolved.unwrap_or(Value::Null));
        }

        Ok(Value::Null)
    }

    async fn handle_show_quick_pick(&self, params: &Value) -> Result<Value, String> {
        let items: Vec<Value> = params
            .get("items")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .map(|item| match item {
                        Value::String(s) => json!({ "label": s }),
                        other => other.clone(),
                    })
                    .collect()
            })
            .unwrap_or_default();

        let options = params.get("options").cloned().unwrap_or_else(|| json!({}));
        let can_pick_many = options
            .get("canPickMany")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let place_holder = options
            .get("placeHolder")
            .and_then(|v| v.as_str())
            .map(ToString::to_string);
        let title = options
            .get("title")
            .and_then(|v| v.as_str())
            .map(ToString::to_string);
        let has_on_did_select_item = params
            .get("hasOnDidSelectItem")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let client_id = params
            .get("clientId")
            .and_then(|v| v.as_str())
            .map(ToString::to_string);

        let kind = ExtPromptKind::QuickPick {
            items,
            can_pick_many,
            place_holder,
            title,
            has_on_did_select_item,
            options,
        };
        self.dispatch_prompt(kind, client_id).await
    }

    async fn handle_show_input_box(&self, params: &Value) -> Result<Value, String> {
        let options = params.get("options").cloned().unwrap_or_else(|| json!({}));
        let prompt = options
            .get("prompt")
            .and_then(|v| v.as_str())
            .map(ToString::to_string);
        let place_holder = options
            .get("placeHolder")
            .and_then(|v| v.as_str())
            .map(ToString::to_string);
        let value = options
            .get("value")
            .and_then(|v| v.as_str())
            .map(ToString::to_string);
        let password = options
            .get("password")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let title = options
            .get("title")
            .and_then(|v| v.as_str())
            .map(ToString::to_string);
        let has_validate_input = params
            .get("hasValidateInput")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let client_id = params
            .get("clientId")
            .and_then(|v| v.as_str())
            .map(ToString::to_string);

        let kind = ExtPromptKind::InputBox {
            prompt,
            place_holder,
            value,
            password,
            title,
            has_validate_input,
            options,
        };
        self.dispatch_prompt(kind, client_id).await
    }

    async fn dispatch_prompt(
        &self,
        kind: ExtPromptKind,
        client_id: Option<String>,
    ) -> Result<Value, String> {
        let id = self.next_prompt_id();
        let pre_cancelled = client_id
            .as_deref()
            .is_some_and(|cid| self.cancelled_client_ids.lock().remove(cid));
        let state = ExtPromptState {
            id: id.clone(),
            client_id: client_id.clone(),
            kind: kind.clone(),
            response: None,
            resolved: pre_cancelled,
        };

        if pre_cancelled {
            {
                self.prompts.write().insert(id.clone(), state);
                self.prompt_order.write().push(id.clone());
            }
            self.emit(ExtWindowEvent::PromptRequested {
                id: id.clone(),
                prompt: kind,
            });
            self.emit(ExtWindowEvent::PromptResolved { id, response: None });
            return Ok(Value::Null);
        }

        let should_await =
            self.prompt_responder.read().is_none() && self.await_responses.load(Ordering::SeqCst);
        let rx_opt = if should_await {
            let (tx, rx) = oneshot::channel();
            self.pending_prompt_waiters.lock().insert(id.clone(), tx);
            Some(rx)
        } else {
            None
        };

        {
            self.prompts.write().insert(id.clone(), state.clone());
            self.prompt_order.write().push(id.clone());
        }

        self.emit(ExtWindowEvent::PromptRequested {
            id: id.clone(),
            prompt: kind,
        });

        // Re-check cancelled_client_ids after inserting into self.prompts to close
        // the pre-insertion TOCTOU window with concurrent cancel_prompt(client_id).
        if client_id
            .as_deref()
            .is_some_and(|cid| self.cancelled_client_ids.lock().remove(cid))
        {
            self.respond_prompt(&id, None);
            return Ok(Value::Null);
        }

        let responder_opt = self.prompt_responder.read().clone();
        if let Some(responder) = responder_opt {
            let result = responder(&state);
            self.respond_prompt(&id, result);
            let final_val = self
                .prompts
                .read()
                .get(&id)
                .and_then(|s| s.response.clone())
                .unwrap_or(Value::Null);
            return Ok(final_val);
        }

        if let Some(rx) = rx_opt {
            struct PromptWaiterGuard<'a> {
                mgr: &'a ExtHostWindowManager,
                id: String,
                active: bool,
            }
            impl Drop for PromptWaiterGuard<'_> {
                fn drop(&mut self) {
                    if self.active {
                        self.mgr.pending_prompt_waiters.lock().remove(&self.id);
                        self.mgr.respond_prompt(&self.id, None);
                    }
                }
            }

            let mut guard = PromptWaiterGuard {
                mgr: self,
                id: id.clone(),
                active: true,
            };
            let timeout_opt = *self.response_timeout.read();
            let resolved = match timeout_opt {
                Some(dur) => match tokio::time::timeout(dur, rx).await {
                    Ok(Ok(val)) => {
                        guard.active = false;
                        val
                    }
                    _ => {
                        drop(guard);
                        None
                    }
                },
                None => match rx.await {
                    Ok(val) => {
                        guard.active = false;
                        val
                    }
                    Err(_) => {
                        drop(guard);
                        None
                    }
                },
            };
            return Ok(resolved.unwrap_or(Value::Null));
        }

        Ok(Value::Null)
    }
}

fn is_message_options_object(val: &Value) -> bool {
    let Some(obj) = val.as_object() else {
        return false;
    };
    !obj.contains_key("title") && (obj.contains_key("modal") || obj.contains_key("detail"))
}

fn parse_notification_action_item(val: &Value) -> Option<NotificationActionItem> {
    match val {
        Value::String(s) => Some(NotificationActionItem {
            title: s.clone(),
            is_close_affordance: false,
            raw: Value::String(s.clone()),
        }),
        Value::Object(obj) => {
            let title = obj.get("title").and_then(|v| v.as_str())?.to_string();
            let is_close_affordance = obj
                .get("isCloseAffordance")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            Some(NotificationActionItem {
                title,
                is_close_affordance,
                raw: val.clone(),
            })
        }
        _ => None,
    }
}

fn resolve_quick_pick_item_by_label(val: Value, items: &[Value]) -> Value {
    match val {
        Value::String(s) => items
            .iter()
            .find(|item| item.get("label").and_then(|v| v.as_str()) == Some(s.as_str()))
            .cloned()
            .unwrap_or(Value::String(s)),
        other => other,
    }
}

fn normalize_quick_pick_response(
    value: Option<Value>,
    items: &[Value],
    can_pick_many: bool,
) -> Option<Value> {
    match value {
        None | Some(Value::Null) => None,
        Some(Value::Array(arr)) => {
            if can_pick_many {
                let normalized: Vec<Value> = arr
                    .into_iter()
                    .map(|v| resolve_quick_pick_item_by_label(v, items))
                    .collect();
                Some(Value::Array(normalized))
            } else {
                arr.into_iter()
                    .next()
                    .map(|v| resolve_quick_pick_item_by_label(v, items))
            }
        }
        Some(single) => {
            let resolved = resolve_quick_pick_item_by_label(single, items);
            if can_pick_many {
                Some(Value::Array(vec![resolved]))
            } else {
                Some(resolved)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_window_notifications_headless_options_and_events() {
        let mgr = ExtHostWindowManager::new();
        assert_eq!(mgr.revision(), 0);

        let res_info = mgr
            .handle_rpc_call(
                "window.showInformationMessage",
                &json!({
                    "message": "Build succeeded",
                    "items": [
                        { "modal": true, "detail": "All 42 targets built" },
                        "Open Log",
                        { "title": "Dismiss", "isCloseAffordance": true }
                    ]
                }),
            )
            .await
            .unwrap();
        assert_eq!(res_info, Value::Null);
        assert_eq!(mgr.revision(), 1);

        let notifs = mgr.list_notifications();
        assert_eq!(notifs.len(), 1);
        assert_eq!(notifs[0].severity, NotificationSeverity::Info);
        assert_eq!(notifs[0].message, "Build succeeded");
        assert!(notifs[0].modal);
        assert_eq!(notifs[0].detail.as_deref(), Some("All 42 targets built"));
        assert_eq!(notifs[0].items.len(), 2);
        assert_eq!(notifs[0].items[0].title, "Open Log");
        assert!(notifs[0].items[1].is_close_affordance);
        assert_eq!(mgr.active_notifications().len(), 1);

        let events = mgr.take_pending_events();
        assert_eq!(events.len(), 1);
        assert!(matches!(
            &events[0],
            ExtWindowEvent::NotificationShown {
                severity: NotificationSeverity::Info,
                ..
            }
        ));

        // Subsequent manual response resolves and marks inactive
        assert!(mgr.respond_notification(&notifs[0].id, Some(json!("Dismiss"))));
        let updated = mgr.get_notification(&notifs[0].id).unwrap();
        assert!(updated.resolved);
        assert!(!updated.dismissed);
        assert_eq!(
            updated.selected_action,
            Some(json!({ "title": "Dismiss", "isCloseAffordance": true }))
        );
        assert!(mgr.active_notifications().is_empty());

        let warn_res = mgr
            .handle_rpc_call(
                "window.showWarningMessage",
                &json!({ "message": "Watch out", "items": ["Ignore"] }),
            )
            .await
            .unwrap();
        assert_eq!(warn_res, Value::Null);

        let err_res = mgr
            .handle_rpc_call(
                "window.showErrorMessage",
                &json!({ "message": "Boom", "items": [] }),
            )
            .await
            .unwrap();
        assert_eq!(err_res, Value::Null);

        let all = mgr.list_notifications();
        assert_eq!(all.len(), 3);
        assert_eq!(all[1].severity, NotificationSeverity::Warning);
        assert_eq!(all[2].severity, NotificationSeverity::Error);
    }

    #[tokio::test]
    async fn test_window_sync_responders_and_quickpick_inputbox() {
        let mgr = ExtHostWindowManager::new();
        mgr.set_notification_responder(|state| {
            state.items.first().map(|item| item.raw.clone())
        });

        let selected = mgr
            .handle_rpc_call(
                "window.showInformationMessage",
                &json!({ "message": "Choose", "items": ["Retry", "Cancel"] }),
            )
            .await
            .unwrap();
        assert_eq!(selected, json!("Retry"));

        mgr.set_prompt_responder(|prompt| match &prompt.kind {
            ExtPromptKind::QuickPick {
                can_pick_many,
                items,
                ..
            } => {
                if *can_pick_many {
                    Some(json!(["Alpha"]))
                } else {
                    items.last().cloned()
                }
            }
            ExtPromptKind::InputBox { .. } => Some(json!("")),
        });

        let qp_single = mgr
            .handle_rpc_call(
                "window.showQuickPick",
                &json!({
                    "items": ["Alpha", { "label": "Beta", "description": "Second" }],
                    "options": { "placeHolder": "Pick one" }
                }),
            )
            .await
            .unwrap();
        assert_eq!(qp_single, json!({ "label": "Beta", "description": "Second" }));

        let qp_many = mgr
            .handle_rpc_call(
                "window.showQuickPick",
                &json!({
                    "items": ["Alpha", "Beta"],
                    "options": { "canPickMany": true }
                }),
            )
            .await
            .unwrap();
        assert_eq!(qp_many, json!([{ "label": "Alpha" }]));

        // Empty string InputBox submission is preserved (not converted to Null)
        let input_empty = mgr
            .handle_rpc_call(
                "window.showInputBox",
                &json!({ "options": { "prompt": "Name", "password": true } }),
            )
            .await
            .unwrap();
        assert_eq!(input_empty, json!(""));

        // Cancel returns Null
        mgr.set_prompt_responder(|_| None);
        let input_cancel = mgr
            .handle_rpc_call(
                "window.showInputBox",
                &json!({ "options": { "prompt": "Cancelled" } }),
            )
            .await
            .unwrap();
        assert_eq!(input_cancel, Value::Null);
    }

    #[tokio::test]
    async fn test_window_async_oneshot_and_timeout() {
        let mgr = ExtHostWindowManager::new();
        mgr.set_await_responses(true);
        mgr.set_response_timeout(Some(Duration::from_secs(2)));

        let mgr_bg = mgr.clone();
        let waiter = tokio::spawn(async move {
            mgr_bg
                .handle_rpc_call(
                    "window.showQuickPick",
                    &json!({
                        "items": ["One", "Two"],
                        "options": { "canPickMany": true }
                    }),
                )
                .await
                .unwrap()
        });

        tokio::task::yield_now().await;
        let prompts = mgr.list_prompts();
        assert_eq!(prompts.len(), 1);
        // Single item string normalizes to array of item object when canPickMany is true
        assert!(mgr.respond_prompt(&prompts[0].id, Some(json!("Two"))));

        let res = waiter.await.unwrap();
        assert_eq!(res, json!([{ "label": "Two" }]));

        // Timeout resolves cleanly to Null and cleans up state
        mgr.set_response_timeout(Some(Duration::from_millis(20)));
        let timed_out = mgr
            .handle_rpc_call(
                "window.showInformationMessage",
                &json!({ "message": "Timeout test", "items": ["OK"] }),
            )
            .await
            .unwrap();
        assert_eq!(timed_out, Value::Null);
        assert!(mgr.active_notifications().is_empty());
    }

    #[tokio::test]
    async fn test_window_post_resolution_immutable_and_abort_cleans_waiters() {
        let mgr = ExtHostWindowManager::new();
        mgr.set_await_responses(true);
        mgr.set_response_timeout(Some(Duration::from_millis(15)));

        let timed_out = mgr
            .handle_rpc_call(
                "window.showInformationMessage",
                &json!({ "message": "Late test", "items": ["OK"] }),
            )
            .await
            .unwrap();
        assert_eq!(timed_out, Value::Null);

        let rev_before = mgr.revision();
        let _ = mgr.take_pending_events();
        let notif_id = mgr.list_notifications()[0].id.clone();

        // Late respond_notification after timeout must return false and not mutate state
        assert!(!mgr.respond_notification(&notif_id, Some(json!("OK"))));
        assert_eq!(mgr.revision(), rev_before);
        assert!(mgr.take_pending_events().is_empty());
        let final_notif = mgr.get_notification(&notif_id).unwrap();
        assert!(final_notif.resolved);
        assert!(final_notif.dismissed);
        assert_eq!(final_notif.selected_action, None);

        // Same for prompt after timeout
        let prompt_timed_out = mgr
            .handle_rpc_call(
                "window.showInputBox",
                &json!({ "options": { "prompt": "Late prompt" } }),
            )
            .await
            .unwrap();
        assert_eq!(prompt_timed_out, Value::Null);
        let rev_prompt = mgr.revision();
        let _ = mgr.take_pending_events();
        let prompt_id = mgr.list_prompts()[0].id.clone();
        assert!(!mgr.respond_prompt(&prompt_id, Some(json!("late"))));
        assert_eq!(mgr.revision(), rev_prompt);
        assert!(mgr.take_pending_events().is_empty());
        assert_eq!(mgr.get_prompt(&prompt_id).unwrap().response, None);

        // Aborting/dropping a pending future with response_timeout = None cleans up waiters
        mgr.set_response_timeout(None);
        let mgr_notif = mgr.clone();
        let notif_task = tokio::spawn(async move {
            let _ = mgr_notif
                .handle_rpc_call(
                    "window.showInformationMessage",
                    &json!({ "message": "Abort notif", "items": ["A"] }),
                )
                .await;
        });
        let mgr_prompt = mgr.clone();
        let prompt_task = tokio::spawn(async move {
            let _ = mgr_prompt
                .handle_rpc_call(
                    "window.showInputBox",
                    &json!({ "options": { "prompt": "Abort prompt" } }),
                )
                .await;
        });

        tokio::task::yield_now().await;
        assert_eq!(mgr.pending_notification_waiters.lock().len(), 1);
        assert_eq!(mgr.pending_prompt_waiters.lock().len(), 1);

        notif_task.abort();
        prompt_task.abort();
        let _ = notif_task.await;
        let _ = prompt_task.await;

        assert!(mgr.pending_notification_waiters.lock().is_empty());
        assert!(mgr.pending_prompt_waiters.lock().is_empty());
        assert!(mgr.active_notifications().is_empty());
        assert!(mgr.list_prompts().iter().all(|p| p.resolved));
    }

    #[tokio::test]
    async fn test_window_cancel_prompt_mid_flight_and_race_guard_and_flags() {
        let mgr = ExtHostWindowManager::new();
        mgr.set_await_responses(true);
        mgr.set_response_timeout(Some(Duration::from_secs(2)));

        // 1. Mid-flight cancelPrompt by clientId
        let mgr_bg = mgr.clone();
        let prompt_task = tokio::spawn(async move {
            mgr_bg
                .handle_rpc_call(
                    "window.showInputBox",
                    &json!({
                        "clientId": "cid_1",
                        "hasValidateInput": true,
                        "options": { "prompt": "Enter name" }
                    }),
                )
                .await
                .unwrap()
        });

        tokio::task::yield_now().await;
        let active = mgr.active_prompts();
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].client_id.as_deref(), Some("cid_1"));
        assert!(matches!(
            active[0].kind,
            ExtPromptKind::InputBox {
                has_validate_input: true,
                ..
            }
        ));

        let cancel_res = mgr
            .handle_rpc_call("window.cancelPrompt", &json!({ "clientId": "cid_1" }))
            .await
            .unwrap();
        assert_eq!(cancel_res["cancelled"], json!(true));
        assert_eq!(prompt_task.await.unwrap(), Value::Null);
        assert!(mgr.active_prompts().is_empty());

        // 2. Pre-arrival cancelPrompt race guard
        let pre_cancel = mgr
            .handle_rpc_call("window.cancelPrompt", &json!({ "clientId": "cid_race" }))
            .await
            .unwrap();
        assert_eq!(pre_cancel["cancelled"], json!(false));

        let raced_res = mgr
            .handle_rpc_call(
                "window.showQuickPick",
                &json!({
                    "clientId": "cid_race",
                    "hasOnDidSelectItem": true,
                    "items": ["A", "B"]
                }),
            )
            .await
            .unwrap();
        assert_eq!(raced_res, Value::Null);
        assert!(mgr.active_prompts().is_empty());
        let last = mgr.list_prompts().pop().unwrap();
        assert!(matches!(
            last.kind,
            ExtPromptKind::QuickPick {
                has_on_did_select_item: true,
                ..
            }
        ));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_dispatch_prompt_concurrent_cancel_never_loses_cancellation() {
        let mgr = ExtHostWindowManager::new();
        mgr.set_await_responses(true);
        mgr.set_response_timeout(Some(Duration::from_secs(2)));

        for i in 0..25 {
            let cid = format!("cid_concurrent_{}", i);
            let mgr_a = mgr.clone();
            let cid_a = cid.clone();
            let prompt_fut = tokio::spawn(async move {
                mgr_a
                    .handle_rpc_call(
                        "window.showInputBox",
                        &json!({ "clientId": cid_a, "options": { "prompt": "race" } }),
                    )
                    .await
                    .unwrap()
            });

            let mgr_b = mgr.clone();
            let cid_b = cid.clone();
            let cancel_fut = tokio::spawn(async move {
                mgr_b
                    .handle_rpc_call("window.cancelPrompt", &json!({ "clientId": cid_b }))
                    .await
                    .unwrap()
            });

            let (prompt_res, cancel_res) = tokio::join!(prompt_fut, cancel_fut);
            assert_eq!(prompt_res.unwrap(), Value::Null);
            assert!(cancel_res.is_ok());
        }
        assert!(mgr.active_prompts().is_empty());
        assert!(mgr.pending_prompt_waiters.lock().is_empty());
    }
}
