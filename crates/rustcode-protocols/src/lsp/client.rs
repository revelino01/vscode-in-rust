//! LSP 3.17 client process lifecycle, bidirectional JSON-RPC 2.0 routing, and stderr capture.

use super::types::*;
use crate::codec::{read_framed_message, write_framed_message, CodecError};
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use thiserror::Error;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, BufReader};
use tokio::sync::{broadcast, mpsc, oneshot};

const MAX_STDERR_BUFFER_LINES: usize = 1000;

#[derive(Debug, Error)]
pub enum LspError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("Codec error: {0}")]
    Codec(#[from] CodecError),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("LSP server error: code {code}: {message}")]
    ServerError { code: i64, message: String },
    #[error("LSP client not running")]
    NotRunning,
    #[error("Request cancelled or channel closed")]
    ChannelClosed,
    #[error("Timeout waiting for response")]
    Timeout,
    /// The server stopped while starting; carries the program's own words (its stderr) or
    /// how it exited.
    #[error("{0}")]
    StartFailed(String),
}

type PendingMap = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, LspError>>>>>;

pub type DiagnosticsListener = Arc<dyn Fn(&str, &[LspDiagnostic]) + Send + Sync>;
pub type StderrListener = Arc<dyn Fn(&str) + Send + Sync>;
pub type ProgressListener = Arc<dyn Fn(&ProgressParams) + Send + Sync>;
pub type ShowMessageListener = Arc<dyn Fn(&ShowMessageParams) + Send + Sync>;
pub type LogMessageListener = Arc<dyn Fn(&LogMessageParams) + Send + Sync>;
pub type RefreshListener = Arc<dyn Fn(LspRefreshKind) + Send + Sync>;
pub type NotificationListener = Arc<dyn Fn(&str, &Value) + Send + Sync>;
pub type ServerRequestHandler =
    Arc<dyn Fn(Value) -> Result<Value, JsonRpcError> + Send + Sync>;
pub type ConfigurationProvider =
    Arc<dyn Fn(&ConfigurationParams) -> Vec<Value> + Send + Sync>;
pub type ApplyEditHandler =
    Arc<dyn Fn(&ApplyWorkspaceEditParams) -> ApplyWorkspaceEditResponse + Send + Sync>;
pub type ShowMessageRequestHandler =
    Arc<dyn Fn(&ShowMessageRequestParams) -> Option<MessageActionItem> + Send + Sync>;

struct ServerDispatchState {
    request_handlers: Mutex<HashMap<String, ServerRequestHandler>>,
    config_provider: Mutex<Option<ConfigurationProvider>>,
    config_sections: Mutex<HashMap<String, Value>>,
    apply_edit_handler: Mutex<Option<ApplyEditHandler>>,
    show_message_request_handler: Mutex<Option<ShowMessageRequestHandler>>,
    dynamic_registrations: Mutex<HashMap<String, Registration>>,
    active_progress: Mutex<HashMap<ProgressToken, WorkDoneProgressValue>>,
    progress_listeners: Mutex<Vec<ProgressListener>>,
    show_message_listeners: Mutex<Vec<ShowMessageListener>>,
    log_message_listeners: Mutex<Vec<LogMessageListener>>,
    refresh_listeners: Mutex<Vec<RefreshListener>>,
    notification_listeners: Mutex<Vec<NotificationListener>>,
}

impl ServerDispatchState {
    fn new() -> Self {
        Self {
            request_handlers: Mutex::new(HashMap::new()),
            config_provider: Mutex::new(None),
            config_sections: Mutex::new(HashMap::new()),
            apply_edit_handler: Mutex::new(None),
            show_message_request_handler: Mutex::new(None),
            dynamic_registrations: Mutex::new(HashMap::new()),
            active_progress: Mutex::new(HashMap::new()),
            progress_listeners: Mutex::new(Vec::new()),
            show_message_listeners: Mutex::new(Vec::new()),
            log_message_listeners: Mutex::new(Vec::new()),
            refresh_listeners: Mutex::new(Vec::new()),
            notification_listeners: Mutex::new(Vec::new()),
        }
    }

    fn dispatch_server_request(&self, method: &str, params: Value) -> Result<Value, JsonRpcError> {
        // 1. Custom registered handler overrides defaults
        let custom = self.request_handlers.lock().get(method).cloned();
        if let Some(handler) = custom {
            return handler(params);
        }

        // 2. Spec-compliant LSP 3.17 built-in Server->Client handlers
        match method {
            "workspace/configuration" => {
                let cfg_params: ConfigurationParams =
                    serde_json::from_value(params).unwrap_or_default();
                let provider = self.config_provider.lock().clone();
                let results = if let Some(p) = provider {
                    let mut vals = p(&cfg_params);
                    vals.resize(cfg_params.items.len(), Value::Null);
                    vals
                } else {
                    let sections = self.config_sections.lock();
                    cfg_params
                        .items
                        .iter()
                        .map(|item| {
                            item.section
                                .as_deref()
                                .and_then(|s| sections.get(s).cloned())
                                .unwrap_or(Value::Null)
                        })
                        .collect()
                };
                Ok(Value::Array(results))
            }
            "client/registerCapability" => {
                let reg_params: RegistrationParams = serde_json::from_value(params)
                    .map_err(|e| JsonRpcError::invalid_params(e.to_string()))?;
                let mut regs = self.dynamic_registrations.lock();
                for reg in reg_params.registrations {
                    regs.insert(reg.id.clone(), reg);
                }
                Ok(Value::Null)
            }
            "client/unregisterCapability" => {
                let unreg_params: UnregistrationParams = serde_json::from_value(params)
                    .map_err(|e| JsonRpcError::invalid_params(e.to_string()))?;
                let mut regs = self.dynamic_registrations.lock();
                for unreg in unreg_params.unregisterations {
                    regs.remove(&unreg.id);
                }
                Ok(Value::Null)
            }
            "window/workDoneProgress/create" => {
                let create_params: WorkDoneProgressCreateParams = serde_json::from_value(params)
                    .map_err(|e| JsonRpcError::invalid_params(e.to_string()))?;
                self.active_progress.lock().entry(create_params.token).or_insert_with(|| {
                    WorkDoneProgressValue::Begin(WorkDoneProgressBegin {
                        title: String::new(),
                        cancellable: None,
                        message: None,
                        percentage: None,
                    })
                });
                Ok(Value::Null)
            }
            "workspace/applyEdit" => {
                let edit_params: ApplyWorkspaceEditParams = serde_json::from_value(params)
                    .map_err(|e| JsonRpcError::invalid_params(e.to_string()))?;
                let handler = self.apply_edit_handler.lock().clone();
                let resp = if let Some(h) = handler {
                    h(&edit_params)
                } else {
                    ApplyWorkspaceEditResponse {
                        applied: false,
                        failure_reason: Some("No workspace/applyEdit handler registered".to_string()),
                        failed_change: None,
                    }
                };
                serde_json::to_value(resp)
                    .map_err(|e| JsonRpcError::internal_error(e.to_string()))
            }
            "window/showMessageRequest" => {
                let req_params: ShowMessageRequestParams = serde_json::from_value(params)
                    .map_err(|e| JsonRpcError::invalid_params(e.to_string()))?;
                let show_params = ShowMessageParams {
                    typ: req_params.typ,
                    message: req_params.message.clone(),
                };
                let show_listeners = self.show_message_listeners.lock().clone();
                for listener in show_listeners {
                    listener(&show_params);
                }
                let handler = self.show_message_request_handler.lock().clone();
                if let Some(h) = handler {
                    match h(&req_params) {
                        Some(item) => serde_json::to_value(item)
                            .map_err(|e| JsonRpcError::internal_error(e.to_string())),
                        None => Ok(Value::Null),
                    }
                } else {
                    Ok(Value::Null)
                }
            }
            "workspace/semanticTokens/refresh" => {
                self.emit_refresh(LspRefreshKind::SemanticTokens);
                Ok(Value::Null)
            }
            "workspace/inlayHint/refresh" => {
                self.emit_refresh(LspRefreshKind::InlayHint);
                Ok(Value::Null)
            }
            "workspace/codeLens/refresh" => {
                self.emit_refresh(LspRefreshKind::CodeLens);
                Ok(Value::Null)
            }
            "workspace/diagnostic/refresh" => {
                self.emit_refresh(LspRefreshKind::Diagnostic);
                Ok(Value::Null)
            }
            "workspace/foldingRange/refresh" => {
                self.emit_refresh(LspRefreshKind::FoldingRange);
                Ok(Value::Null)
            }
            _ => Err(JsonRpcError::method_not_found(method)),
        }
    }

    fn emit_refresh(&self, kind: LspRefreshKind) {
        let listeners = self.refresh_listeners.lock().clone();
        for listener in listeners {
            listener(kind);
        }
    }
}

pub struct LspClient {
    next_id: AtomicU64,
    pending: PendingMap,
    tx_outbound: mpsc::Sender<Vec<u8>>,
    capabilities: Arc<Mutex<Option<ServerCapabilities>>>,
    is_running: Arc<AtomicBool>,
    diagnostics: Arc<Mutex<HashMap<String, Vec<LspDiagnostic>>>>,
    diagnostics_listeners: Arc<Mutex<Vec<DiagnosticsListener>>>,
    dispatch: Arc<ServerDispatchState>,
    stderr_lines: Arc<Mutex<VecDeque<String>>>,
    stderr_listeners: Arc<Mutex<Vec<StderrListener>>>,
    stderr_tx: broadcast::Sender<String>,
    /// Set once the server's stderr stream has ended (or when there is none).
    stderr_closed: Arc<AtomicBool>,
    child: Arc<Mutex<Option<tokio::process::Child>>>,
}

impl LspClient {
    /// Spawns a language server process (e.g. `rust-analyzer`, `pyright`, etc.)
    /// with stdio communication and continuous `stderr` capture.
    pub fn spawn_process(
        command: &str,
        args: &[&str],
        cwd: Option<PathBuf>,
    ) -> Result<Self, LspError> {
        let mut cmd = tokio::process::Command::new(command);
        cmd.args(args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);

        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        if let Some(dir) = cwd {
            cmd.current_dir(dir);
        }

        let mut child = cmd.spawn()?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| std::io::Error::other("Failed to open child stdout"))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| std::io::Error::other("Failed to open child stdin"))?;
        let stderr = child.stderr.take();

        let client = Self::from_io_with_stderr(stdout, stdin, stderr);
        *client.child.lock() = Some(child);
        Ok(client)
    }

    /// Creates an LSP client connected to custom async reader/writer streams.
    /// Ideal for unit tests using `tokio::io::duplex`.
    pub fn from_io<R, W>(reader: R, writer: W) -> Self
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        Self::from_io_with_stderr::<R, W, tokio::io::Empty>(reader, writer, None)
    }

    /// Creates an LSP client connected to custom async reader/writer streams and an optional
    /// async `stderr` stream drained continuously in the background.
    pub fn from_io_with_stderr<R, W, E>(reader: R, mut writer: W, stderr: Option<E>) -> Self
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
        E: AsyncRead + Unpin + Send + 'static,
    {
        let pending: PendingMap = Arc::new(Mutex::new(HashMap::new()));
        let (tx_outbound, mut rx_outbound) = mpsc::channel::<Vec<u8>>(256);
        let capabilities = Arc::new(Mutex::new(None));
        let is_running = Arc::new(AtomicBool::new(true));
        let diagnostics = Arc::new(Mutex::new(HashMap::new()));
        let diagnostics_listeners: Arc<Mutex<Vec<DiagnosticsListener>>> =
            Arc::new(Mutex::new(Vec::new()));
        let dispatch = Arc::new(ServerDispatchState::new());
        let stderr_lines = Arc::new(Mutex::new(VecDeque::new()));
        let stderr_listeners: Arc<Mutex<Vec<StderrListener>>> = Arc::new(Mutex::new(Vec::new()));
        let (stderr_tx, _) = broadcast::channel::<String>(256);
        let stderr_closed = Arc::new(AtomicBool::new(stderr.is_none()));

        // Continuous stderr drain task (prevents child stderr pipe deadlocks)
        if let Some(err_stream) = stderr {
            let err_lines = stderr_lines.clone();
            let err_listeners = stderr_listeners.clone();
            let err_tx = stderr_tx.clone();
            let err_closed = stderr_closed.clone();
            tokio::spawn(async move {
                let mut reader = BufReader::new(err_stream);
                let mut raw = Vec::new();
                loop {
                    raw.clear();
                    match reader.read_until(b'\n', &mut raw).await {
                        Ok(0) => break,
                        Ok(_) => {
                            let line = String::from_utf8_lossy(&raw)
                                .trim_end_matches(['\r', '\n'])
                                .to_string();
                            {
                                let mut buf = err_lines.lock();
                                if buf.len() >= MAX_STDERR_BUFFER_LINES {
                                    buf.pop_front();
                                }
                                buf.push_back(line.clone());
                            }
                            let _ = err_tx.send(line.clone());
                            let listeners = err_listeners.lock().clone();
                            for listener in listeners {
                                listener(&line);
                            }
                        }
                        Err(_) => break,
                    }
                }
                err_closed.store(true, Ordering::SeqCst);
            });
        }

        // Outbound writer loop
        let is_running_clone = is_running.clone();
        tokio::spawn(async move {
            while let Some(msg) = rx_outbound.recv().await {
                if let Err(_e) = write_framed_message(&mut writer, &msg).await {
                    break;
                }
            }
            is_running_clone.store(false, Ordering::SeqCst);
        });

        // Inbound reader loop (JSON-RPC 2.0 compliant: separates Server->Client requests
        // from Client->Server responses so Server request IDs never collide with pending client IDs!)
        let pending_clone = pending.clone();
        let is_running_reader = is_running.clone();
        let diags_clone = diagnostics.clone();
        let listeners_clone = diagnostics_listeners.clone();
        let dispatch_clone = dispatch.clone();
        let tx_outbound_reader = tx_outbound.clone();
        tokio::spawn(async move {
            let mut reader = reader;
            let mut buf = Vec::new();
            loop {
                match read_framed_message(&mut reader, &mut buf).await {
                    Ok(Some(bytes)) => {
                        if let Ok(val) = serde_json::from_slice::<Value>(&bytes) {
                            let method_opt = val
                                .get("method")
                                .and_then(|m| m.as_str())
                                .map(ToString::to_string);
                            let id_val = val.get("id").filter(|v| !v.is_null());

                            if let Some(method) = method_opt {
                                let params = val.get("params").cloned().unwrap_or(Value::Null);
                                if let Some(raw_id) = id_val {
                                    // Server -> Client JSON-RPC Request (integer OR string id)
                                    if let Ok(req_id) =
                                        serde_json::from_value::<JsonRpcId>(raw_id.clone())
                                    {
                                        let disp = dispatch_clone.clone();
                                        let tx = tx_outbound_reader.clone();
                                        tokio::spawn(async move {
                                            let response =
                                                match disp.dispatch_server_request(&method, params)
                                                {
                                                    Ok(result) => json!({
                                                        "jsonrpc": "2.0",
                                                        "id": req_id,
                                                        "result": result,
                                                    }),
                                                    Err(error) => json!({
                                                        "jsonrpc": "2.0",
                                                        "id": req_id,
                                                        "error": error,
                                                    }),
                                                };
                                            if let Ok(resp_bytes) = serde_json::to_vec(&response) {
                                                let _ = tx.send(resp_bytes).await;
                                            }
                                        });
                                    }
                                } else {
                                    // Server -> Client JSON-RPC Notification
                                    match method.as_str() {
                                        "textDocument/publishDiagnostics" => {
                                            if let (Some(uri), Some(diags)) = (
                                                params.get("uri").and_then(|u| u.as_str()),
                                                params.get("diagnostics"),
                                            ) {
                                                if let Ok(parsed) =
                                                    serde_json::from_value::<Vec<LspDiagnostic>>(
                                                        diags.clone(),
                                                    )
                                                {
                                                    diags_clone
                                                        .lock()
                                                        .insert(uri.to_string(), parsed.clone());
                                                    let listeners = listeners_clone.lock().clone();
                                                    for listener in listeners {
                                                        listener(uri, &parsed);
                                                    }
                                                }
                                            }
                                        }
                                        "$/progress" => {
                                            if let Ok(progress) =
                                                serde_json::from_value::<ProgressParams>(
                                                    params.clone(),
                                                )
                                            {
                                                {
                                                    let mut map =
                                                        dispatch_clone.active_progress.lock();
                                                    match &progress.value {
                                                        WorkDoneProgressValue::End(_) => {
                                                            map.remove(&progress.token);
                                                        }
                                                        other => {
                                                            map.insert(
                                                                progress.token.clone(),
                                                                other.clone(),
                                                            );
                                                        }
                                                    }
                                                }
                                                let listeners =
                                                    dispatch_clone.progress_listeners.lock().clone();
                                                for listener in listeners {
                                                    listener(&progress);
                                                }
                                            }
                                        }
                                        "window/showMessage" => {
                                            if let Ok(show) =
                                                serde_json::from_value::<ShowMessageParams>(
                                                    params.clone(),
                                                )
                                            {
                                                let listeners = dispatch_clone
                                                    .show_message_listeners
                                                    .lock()
                                                    .clone();
                                                for listener in listeners {
                                                    listener(&show);
                                                }
                                            }
                                        }
                                        "window/logMessage" => {
                                            if let Ok(log) =
                                                serde_json::from_value::<LogMessageParams>(
                                                    params.clone(),
                                                )
                                            {
                                                let listeners = dispatch_clone
                                                    .log_message_listeners
                                                    .lock()
                                                    .clone();
                                                for listener in listeners {
                                                    listener(&log);
                                                }
                                            }
                                        }
                                        _ => {}
                                    }

                                    let notif_listeners =
                                        dispatch_clone.notification_listeners.lock().clone();
                                    for listener in notif_listeners {
                                        listener(&method, &params);
                                    }
                                }
                            } else if let Some(id) = id_val.and_then(|i| i.as_u64()) {
                                // Response to an outgoing Client -> Server request
                                let tx_opt = pending_clone.lock().remove(&id);
                                if let Some(tx) = tx_opt {
                                    if let Some(err) = val.get("error") {
                                        let code =
                                            err.get("code").and_then(|c| c.as_i64()).unwrap_or(-1);
                                        let msg = err
                                            .get("message")
                                            .and_then(|m| m.as_str())
                                            .unwrap_or("unknown LSP error")
                                            .to_string();
                                        let _ =
                                            tx.send(Err(LspError::ServerError { code, message: msg }));
                                    } else {
                                        let res =
                                            val.get("result").cloned().unwrap_or(Value::Null);
                                        let _ = tx.send(Ok(res));
                                    }
                                }
                            }
                        }
                    }
                    Ok(None) => break,
                    Err(_e) => {
                        break;
                    }
                }
            }
            is_running_reader.store(false, Ordering::SeqCst);
            let mut map = pending_clone.lock();
            for (_id, tx) in map.drain() {
                let _ = tx.send(Err(LspError::NotRunning));
            }
        });

        Self {
            next_id: AtomicU64::new(1),
            pending,
            tx_outbound,
            capabilities,
            is_running,
            diagnostics,
            diagnostics_listeners,
            dispatch,
            stderr_lines,
            stderr_listeners,
            stderr_tx,
            stderr_closed,
            child: Arc::new(Mutex::new(None)),
        }
    }

    /// Why a server that stopped while starting did so, in its own words: what it printed on
    /// stderr (such as rustup's "unknown binary 'rust-analyzer'"), or else how it exited.
    /// Waits briefly for the process to exit and its stderr to end. `None` while it still runs.
    pub async fn startup_failure_detail(&self) -> Option<String> {
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(1500);
        let mut exit_status = None;
        loop {
            let has_child = {
                let mut child = self.child.lock();
                if let (None, Some(c)) = (exit_status, child.as_mut()) {
                    exit_status = c.try_wait().ok().flatten();
                }
                child.is_some()
            };
            let exited = exit_status.is_some() || !has_child;
            if exited && self.stderr_closed.load(Ordering::SeqCst) {
                break;
            }
            if std::time::Instant::now() >= deadline {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        if self.is_running() && exit_status.is_none() {
            return None;
        }
        let said: Vec<String> = self
            .recent_stderr()
            .into_iter()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect();
        let tail = &said[said.len().saturating_sub(6)..];
        if !tail.is_empty() {
            return Some(tail.join("\n"));
        }
        exit_status.map(|status| match status.code() {
            Some(code) => format!("the program exited with code {code}"),
            None => format!("the program exited ({status})"),
        })
    }

    pub fn is_running(&self) -> bool {
        self.is_running.load(Ordering::SeqCst)
    }

    pub fn server_capabilities(&self) -> Option<ServerCapabilities> {
        self.capabilities.lock().clone()
    }

    // --- Server -> Client Handler & Event Registration ---

    /// Register a custom handler for any Server -> Client JSON-RPC request method.
    pub fn register_request_handler<F>(&self, method: impl Into<String>, handler: F)
    where
        F: Fn(Value) -> Result<Value, JsonRpcError> + Send + Sync + 'static,
    {
        self.dispatch
            .request_handlers
            .lock()
            .insert(method.into(), Arc::new(handler));
    }

    /// Set a dynamic provider for `workspace/configuration` requests.
    pub fn set_configuration_provider<F>(&self, provider: F)
    where
        F: Fn(&ConfigurationParams) -> Vec<Value> + Send + Sync + 'static,
    {
        *self.dispatch.config_provider.lock() = Some(Arc::new(provider));
    }

    /// Store a static configuration section returned to `workspace/configuration` requests.
    pub fn set_configuration_section(&self, section: impl Into<String>, value: Value) {
        self.dispatch
            .config_sections
            .lock()
            .insert(section.into(), value);
    }

    /// Set the handler invoked when the server sends `workspace/applyEdit`.
    pub fn on_apply_edit<F>(&self, handler: F)
    where
        F: Fn(&ApplyWorkspaceEditParams) -> ApplyWorkspaceEditResponse + Send + Sync + 'static,
    {
        *self.dispatch.apply_edit_handler.lock() = Some(Arc::new(handler));
    }

    /// Set the handler invoked when the server sends `window/showMessageRequest`.
    pub fn on_show_message_request<F>(&self, handler: F)
    where
        F: Fn(&ShowMessageRequestParams) -> Option<MessageActionItem> + Send + Sync + 'static,
    {
        *self.dispatch.show_message_request_handler.lock() = Some(Arc::new(handler));
    }

    /// Subscribe to server-initiated `workspace/*/refresh` requests.
    pub fn on_refresh<F>(&self, listener: F)
    where
        F: Fn(LspRefreshKind) + Send + Sync + 'static,
    {
        self.dispatch
            .refresh_listeners
            .lock()
            .push(Arc::new(listener));
    }

    /// Subscribe to `$/progress` notifications.
    pub fn on_progress<F>(&self, listener: F)
    where
        F: Fn(&ProgressParams) + Send + Sync + 'static,
    {
        self.dispatch
            .progress_listeners
            .lock()
            .push(Arc::new(listener));
    }

    /// Subscribe to `window/showMessage` notifications (and `showMessageRequest` prompts).
    pub fn on_show_message<F>(&self, listener: F)
    where
        F: Fn(&ShowMessageParams) + Send + Sync + 'static,
    {
        self.dispatch
            .show_message_listeners
            .lock()
            .push(Arc::new(listener));
    }

    /// Subscribe to `window/logMessage` notifications.
    pub fn on_log_message<F>(&self, listener: F)
    where
        F: Fn(&LogMessageParams) + Send + Sync + 'static,
    {
        self.dispatch
            .log_message_listeners
            .lock()
            .push(Arc::new(listener));
    }

    /// Subscribe to any Server -> Client JSON-RPC notification.
    pub fn on_notification<F>(&self, listener: F)
    where
        F: Fn(&str, &Value) + Send + Sync + 'static,
    {
        self.dispatch
            .notification_listeners
            .lock()
            .push(Arc::new(listener));
    }

    /// Subscribe to lines emitted on the language server's `stderr`.
    pub fn on_stderr<F>(&self, listener: F)
    where
        F: Fn(&str) + Send + Sync + 'static,
    {
        self.stderr_listeners.lock().push(Arc::new(listener));
    }

    /// Returns a broadcast receiver streaming captured `stderr` lines for Output channels.
    pub fn subscribe_stderr(&self) -> broadcast::Receiver<String> {
        self.stderr_tx.subscribe()
    }

    /// Returns recently captured `stderr` lines from the language server.
    pub fn recent_stderr(&self) -> Vec<String> {
        self.stderr_lines.lock().iter().cloned().collect()
    }

    /// Returns currently registered dynamic capabilities from `client/registerCapability`.
    pub fn registered_capabilities(&self) -> Vec<Registration> {
        self.dispatch
            .dynamic_registrations
            .lock()
            .values()
            .cloned()
            .collect()
    }

    /// Returns active work-done progress entries tracked via `$/progress`.
    pub fn active_progress(&self) -> HashMap<ProgressToken, WorkDoneProgressValue> {
        self.dispatch.active_progress.lock().clone()
    }

    // --- Diagnostics State ---

    pub fn get_diagnostics(&self, uri: &str) -> Vec<LspDiagnostic> {
        self.diagnostics.lock().get(uri).cloned().unwrap_or_default()
    }

    pub fn get_all_diagnostics(&self) -> HashMap<String, Vec<LspDiagnostic>> {
        self.diagnostics.lock().clone()
    }

    pub fn on_diagnostics<F>(&self, listener: F)
    where
        F: Fn(&str, &[LspDiagnostic]) + Send + Sync + 'static,
    {
        self.diagnostics_listeners.lock().push(Arc::new(listener));
    }

    pub fn set_diagnostics(&self, uri: &str, diags: Vec<LspDiagnostic>) {
        self.diagnostics.lock().insert(uri.to_string(), diags.clone());
        let listeners = self.diagnostics_listeners.lock().clone();
        for listener in listeners {
            listener(uri, &diags);
        }
    }

    pub fn clear_diagnostics(&self, uri: &str) {
        self.diagnostics.lock().remove(uri);
        let listeners = self.diagnostics_listeners.lock().clone();
        for listener in listeners {
            listener(uri, &[]);
        }
    }

    pub fn clear_all_diagnostics(&self) {
        let keys: Vec<String> = self.diagnostics.lock().keys().cloned().collect();
        self.diagnostics.lock().clear();
        let listeners = self.diagnostics_listeners.lock().clone();
        for key in keys {
            for listener in &listeners {
                listener(&key, &[]);
            }
        }
    }

    // --- Low-Level JSON-RPC 2.0 Transport ---

    /// Sends a JSON-RPC request and returns both the assigned client request ID (for `$/cancelRequest`)
    /// and a oneshot receiver awaiting the response.
    pub async fn start_request(
        &self,
        method: &str,
        params: Value,
    ) -> Result<(u64, oneshot::Receiver<Result<Value, LspError>>), LspError> {
        if !self.is_running() {
            return Err(LspError::NotRunning);
        }

        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let req = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });

        let (tx, rx) = oneshot::channel();
        self.pending.lock().insert(id, tx);

        let bytes = serde_json::to_vec(&req)?;
        if self.tx_outbound.send(bytes).await.is_err() {
            self.pending.lock().remove(&id);
            return Err(LspError::ChannelClosed);
        }

        Ok((id, rx))
    }

    /// Send a low-level JSON-RPC request and wait for the response.
    pub async fn send_request(&self, method: &str, params: Value) -> Result<Value, LspError> {
        let (_id, rx) = self.start_request(method, params).await?;
        rx.await.map_err(|_| LspError::ChannelClosed)?
    }

    /// Send a low-level JSON-RPC notification.
    pub async fn send_notification(&self, method: &str, params: Value) -> Result<(), LspError> {
        if !self.is_running() {
            return Err(LspError::NotRunning);
        }

        let notif = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        });

        let bytes = serde_json::to_vec(&notif)?;
        self.tx_outbound
            .send(bytes)
            .await
            .map_err(|_| LspError::ChannelClosed)?;
        Ok(())
    }

    /// Sends `$/cancelRequest` for an in-flight request ID.
    pub async fn cancel_request(&self, id: impl Into<JsonRpcId>) -> Result<(), LspError> {
        let params = CancelParams { id: id.into() };
        self.send_notification("$/cancelRequest", serde_json::to_value(params)?)
            .await
    }

    // --- Lifecycle Operations ---

    pub async fn initialize(&self, params: InitializeParams) -> Result<ServerCapabilities, LspError> {
        let val = self
            .send_request("initialize", serde_json::to_value(params)?)
            .await?;
        let result: InitializeResult = serde_json::from_value(val)?;
        *self.capabilities.lock() = Some(result.capabilities.clone());
        Ok(result.capabilities)
    }

    pub async fn initialized(&self) -> Result<(), LspError> {
        self.send_notification("initialized", json!({})).await
    }

    pub async fn shutdown(&self) -> Result<(), LspError> {
        self.send_request("shutdown", Value::Null).await?;
        Ok(())
    }

    pub async fn exit(&self) -> Result<(), LspError> {
        self.send_notification("exit", Value::Null).await
    }

    // --- Document Synchronization ---

    pub async fn did_open(
        &self,
        uri: &str,
        language_id: &str,
        version: i32,
        text: &str,
    ) -> Result<(), LspError> {
        let params = DidOpenTextDocumentParams {
            text_document: TextDocumentItem {
                uri: uri.to_string(),
                language_id: language_id.to_string(),
                version,
                text: text.to_string(),
            },
        };
        self.send_notification("textDocument/didOpen", serde_json::to_value(params)?)
            .await
    }

    pub async fn did_change_full(
        &self,
        uri: &str,
        version: i32,
        text: &str,
    ) -> Result<(), LspError> {
        let params = DidChangeTextDocumentParams {
            text_document: VersionedTextDocumentIdentifier {
                uri: uri.to_string(),
                version,
            },
            content_changes: vec![TextDocumentContentChangeEvent::full(text)],
        };
        self.send_notification("textDocument/didChange", serde_json::to_value(params)?)
            .await
    }

    pub async fn did_change_incremental(
        &self,
        uri: &str,
        version: i32,
        range: LspRange,
        text: &str,
    ) -> Result<(), LspError> {
        self.did_change_incremental_batch(
            uri,
            version,
            vec![TextDocumentContentChangeEvent::incremental(range, text)],
        )
        .await
    }

    /// Sends one or more incremental `TextDocumentContentChangeEvent` deltas in a single
    /// `textDocument/didChange` notification.
    pub async fn did_change_incremental_batch(
        &self,
        uri: &str,
        version: i32,
        changes: Vec<TextDocumentContentChangeEvent>,
    ) -> Result<(), LspError> {
        let params = DidChangeTextDocumentParams {
            text_document: VersionedTextDocumentIdentifier {
                uri: uri.to_string(),
                version,
            },
            content_changes: changes,
        };
        self.send_notification("textDocument/didChange", serde_json::to_value(params)?)
            .await
    }

    /// Synchronizes a document change according to the server's negotiated `TextDocumentSyncKind`:
    /// sends incremental `range` + `text` deltas when `Incremental` is supported, full text when
    /// `Full`, and skips sending when `None`.
    pub async fn did_change_smart(
        &self,
        uri: &str,
        version: i32,
        incremental_changes: Vec<TextDocumentContentChangeEvent>,
        full_text: &str,
    ) -> Result<(), LspError> {
        let sync_kind = self
            .server_capabilities()
            .map(|c| c.text_document_sync_kind())
            .unwrap_or(TextDocumentSyncKind::Full);
        match sync_kind {
            TextDocumentSyncKind::None => Ok(()),
            TextDocumentSyncKind::Incremental if !incremental_changes.is_empty() => {
                self.did_change_incremental_batch(uri, version, incremental_changes)
                    .await
            }
            _ => self.did_change_full(uri, version, full_text).await,
        }
    }

    /// Sends `textDocument/didSave` with optional document text.
    pub async fn did_save(&self, uri: &str, text: Option<&str>) -> Result<(), LspError> {
        let params = DidSaveTextDocumentParams {
            text_document: TextDocumentIdentifier {
                uri: uri.to_string(),
            },
            text: text.map(ToString::to_string),
        };
        self.send_notification("textDocument/didSave", serde_json::to_value(params)?)
            .await
    }

    pub async fn did_close(&self, uri: &str) -> Result<(), LspError> {
        let params = DidCloseTextDocumentParams {
            text_document: TextDocumentIdentifier {
                uri: uri.to_string(),
            },
        };
        self.send_notification("textDocument/didClose", serde_json::to_value(params)?)
            .await
    }

    // --- Language Features Routing ---

    pub async fn completion(
        &self,
        uri: &str,
        position: LspPosition,
        context: Option<CompletionContext>,
    ) -> Result<Vec<LspCompletionItem>, LspError> {
        let mut params = json!({
            "textDocument": { "uri": uri },
            "position": position,
        });

        if let Some(ctx) = context {
            params["context"] = serde_json::to_value(ctx)?;
        }

        let res = self.send_request("textDocument/completion", params).await?;

        if res.is_null() {
            return Ok(Vec::new());
        }

        // Response can be CompletionList or Vec<LspCompletionItem>
        if let Ok(list) = serde_json::from_value::<CompletionList>(res.clone()) {
            Ok(list.items)
        } else if let Ok(items) = serde_json::from_value::<Vec<LspCompletionItem>>(res) {
            Ok(items)
        } else {
            Ok(Vec::new())
        }
    }

    pub async fn completion_item_resolve(
        &self,
        item: &LspCompletionItem,
    ) -> Result<LspCompletionItem, LspError> {
        let res = self
            .send_request("completionItem/resolve", serde_json::to_value(item)?)
            .await?;
        Ok(serde_json::from_value(res)?)
    }

    pub async fn hover(
        &self,
        uri: &str,
        position: LspPosition,
    ) -> Result<Option<Hover>, LspError> {
        let params = json!({
            "textDocument": { "uri": uri },
            "position": position,
        });

        let res = self.send_request("textDocument/hover", params).await?;
        if res.is_null() {
            return Ok(None);
        }

        let hover: Option<Hover> = serde_json::from_value(res)?;
        Ok(hover)
    }

    fn parse_goto_response(res: Value) -> Option<GotoDefinitionResponse> {
        if res.is_null() {
            return None;
        }
        serde_json::from_value::<GotoDefinitionResponse>(res).ok()
    }

    fn parse_locations(res: Value) -> Vec<LspLocation> {
        Self::parse_goto_response(res)
            .map(GotoDefinitionResponse::into_locations)
            .unwrap_or_default()
    }

    pub async fn declaration(
        &self,
        uri: &str,
        position: LspPosition,
    ) -> Result<Vec<LspLocation>, LspError> {
        let params = json!({
            "textDocument": { "uri": uri },
            "position": position,
        });
        let res = self.send_request("textDocument/declaration", params).await?;
        Ok(Self::parse_locations(res))
    }

    pub async fn declaration_links(
        &self,
        uri: &str,
        position: LspPosition,
    ) -> Result<Vec<LocationLink>, LspError> {
        let params = json!({
            "textDocument": { "uri": uri },
            "position": position,
        });
        let res = self.send_request("textDocument/declaration", params).await?;
        Ok(Self::parse_goto_response(res)
            .map(GotoDefinitionResponse::into_location_links)
            .unwrap_or_default())
    }

    pub async fn definition(
        &self,
        uri: &str,
        position: LspPosition,
    ) -> Result<Vec<LspLocation>, LspError> {
        let params = json!({
            "textDocument": { "uri": uri },
            "position": position,
        });

        let res = self.send_request("textDocument/definition", params).await?;
        Ok(Self::parse_locations(res))
    }

    pub async fn definition_links(
        &self,
        uri: &str,
        position: LspPosition,
    ) -> Result<Vec<LocationLink>, LspError> {
        let params = json!({
            "textDocument": { "uri": uri },
            "position": position,
        });
        let res = self.send_request("textDocument/definition", params).await?;
        Ok(Self::parse_goto_response(res)
            .map(GotoDefinitionResponse::into_location_links)
            .unwrap_or_default())
    }

    pub async fn signature_help(
        &self,
        uri: &str,
        position: LspPosition,
    ) -> Result<Option<SignatureHelp>, LspError> {
        let params = json!({
            "textDocument": { "uri": uri },
            "position": position,
        });
        let res = self
            .send_request("textDocument/signatureHelp", params)
            .await?;
        if res.is_null() {
            return Ok(None);
        }
        Ok(serde_json::from_value(res).ok())
    }

    pub async fn references(
        &self,
        uri: &str,
        position: LspPosition,
        include_declaration: bool,
    ) -> Result<Vec<LspLocation>, LspError> {
        let params = json!({
            "textDocument": { "uri": uri },
            "position": position,
            "context": ReferenceContext { include_declaration },
        });
        let res = self
            .send_request("textDocument/references", params)
            .await?;
        Ok(Self::parse_locations(res))
    }

    pub async fn implementation(
        &self,
        uri: &str,
        position: LspPosition,
    ) -> Result<Vec<LspLocation>, LspError> {
        let params = json!({
            "textDocument": { "uri": uri },
            "position": position,
        });
        let res = self
            .send_request("textDocument/implementation", params)
            .await?;
        Ok(Self::parse_locations(res))
    }

    pub async fn implementation_links(
        &self,
        uri: &str,
        position: LspPosition,
    ) -> Result<Vec<LocationLink>, LspError> {
        let params = json!({
            "textDocument": { "uri": uri },
            "position": position,
        });
        let res = self
            .send_request("textDocument/implementation", params)
            .await?;
        Ok(Self::parse_goto_response(res)
            .map(GotoDefinitionResponse::into_location_links)
            .unwrap_or_default())
    }

    pub async fn type_definition(
        &self,
        uri: &str,
        position: LspPosition,
    ) -> Result<Vec<LspLocation>, LspError> {
        let params = json!({
            "textDocument": { "uri": uri },
            "position": position,
        });
        let res = self
            .send_request("textDocument/typeDefinition", params)
            .await?;
        Ok(Self::parse_locations(res))
    }

    pub async fn type_definition_links(
        &self,
        uri: &str,
        position: LspPosition,
    ) -> Result<Vec<LocationLink>, LspError> {
        let params = json!({
            "textDocument": { "uri": uri },
            "position": position,
        });
        let res = self
            .send_request("textDocument/typeDefinition", params)
            .await?;
        Ok(Self::parse_goto_response(res)
            .map(GotoDefinitionResponse::into_location_links)
            .unwrap_or_default())
    }

    pub async fn prepare_rename(
        &self,
        uri: &str,
        position: LspPosition,
    ) -> Result<Option<PrepareRenameResult>, LspError> {
        let params = json!({
            "textDocument": { "uri": uri },
            "position": position,
        });
        let res = self
            .send_request("textDocument/prepareRename", params)
            .await?;
        if res.is_null() {
            return Ok(None);
        }
        Ok(serde_json::from_value(res).ok())
    }

    pub async fn rename(
        &self,
        uri: &str,
        position: LspPosition,
        new_name: &str,
    ) -> Result<Option<WorkspaceEdit>, LspError> {
        let params = json!({
            "textDocument": { "uri": uri },
            "position": position,
            "newName": new_name,
        });
        let res = self.send_request("textDocument/rename", params).await?;
        if res.is_null() {
            return Ok(None);
        }
        Ok(serde_json::from_value(res).ok())
    }

    pub async fn semantic_tokens_full(&self, uri: &str) -> Result<Option<SemanticTokens>, LspError> {
        let params = json!({
            "textDocument": { "uri": uri },
        });
        let res = self
            .send_request("textDocument/semanticTokens/full", params)
            .await?;
        if res.is_null() {
            return Ok(None);
        }
        Ok(serde_json::from_value(res).ok())
    }

    pub async fn semantic_tokens_full_delta(
        &self,
        uri: &str,
        previous_result_id: &str,
    ) -> Result<Option<Value>, LspError> {
        let params = json!({
            "textDocument": { "uri": uri },
            "previousResultId": previous_result_id,
        });
        let res = self
            .send_request("textDocument/semanticTokens/full/delta", params)
            .await?;
        if res.is_null() {
            return Ok(None);
        }
        Ok(Some(res))
    }

    pub async fn semantic_tokens_range(
        &self,
        uri: &str,
        range: LspRange,
    ) -> Result<Option<SemanticTokens>, LspError> {
        let params = json!({
            "textDocument": { "uri": uri },
            "range": range,
        });
        let res = self
            .send_request("textDocument/semanticTokens/range", params)
            .await?;
        if res.is_null() {
            return Ok(None);
        }
        Ok(serde_json::from_value(res).ok())
    }

    pub async fn inlay_hints(
        &self,
        uri: &str,
        range: LspRange,
    ) -> Result<Vec<InlayHint>, LspError> {
        let params = json!({
            "textDocument": { "uri": uri },
            "range": range,
        });
        let res = self
            .send_request("textDocument/inlayHint", params)
            .await?;
        if res.is_null() {
            return Ok(Vec::new());
        }
        Ok(serde_json::from_value(res).unwrap_or_default())
    }

    pub async fn inlay_hint_resolve(&self, hint: &InlayHint) -> Result<InlayHint, LspError> {
        let res = self
            .send_request("inlayHint/resolve", serde_json::to_value(hint)?)
            .await?;
        Ok(serde_json::from_value(res)?)
    }

    pub async fn code_lens(&self, uri: &str) -> Result<Vec<CodeLens>, LspError> {
        let params = json!({
            "textDocument": { "uri": uri },
        });
        let res = self.send_request("textDocument/codeLens", params).await?;
        if res.is_null() {
            return Ok(Vec::new());
        }
        Ok(serde_json::from_value(res).unwrap_or_default())
    }

    pub async fn code_lens_resolve(&self, lens: &CodeLens) -> Result<CodeLens, LspError> {
        let res = self
            .send_request("codeLens/resolve", serde_json::to_value(lens)?)
            .await?;
        Ok(serde_json::from_value(res)?)
    }

    pub async fn document_links(&self, uri: &str) -> Result<Vec<DocumentLink>, LspError> {
        let params = json!({
            "textDocument": { "uri": uri },
        });
        let res = self
            .send_request("textDocument/documentLink", params)
            .await?;
        if res.is_null() {
            return Ok(Vec::new());
        }
        Ok(serde_json::from_value(res).unwrap_or_default())
    }

    pub async fn document_link_resolve(
        &self,
        link: &DocumentLink,
    ) -> Result<DocumentLink, LspError> {
        let res = self
            .send_request("documentLink/resolve", serde_json::to_value(link)?)
            .await?;
        Ok(serde_json::from_value(res)?)
    }

    pub async fn folding_range(&self, uri: &str) -> Result<Vec<FoldingRange>, LspError> {
        let params = FoldingRangeParams {
            text_document: TextDocumentIdentifier {
                uri: uri.to_string(),
            },
        };
        let res = self
            .send_request("textDocument/foldingRange", serde_json::to_value(params)?)
            .await?;
        if res.is_null() {
            return Ok(Vec::new());
        }
        Ok(serde_json::from_value(res).unwrap_or_default())
    }

    pub async fn selection_range(
        &self,
        uri: &str,
        positions: Vec<LspPosition>,
    ) -> Result<Vec<SelectionRange>, LspError> {
        let params = SelectionRangeParams {
            text_document: TextDocumentIdentifier {
                uri: uri.to_string(),
            },
            positions,
        };
        let res = self
            .send_request("textDocument/selectionRange", serde_json::to_value(params)?)
            .await?;
        if res.is_null() {
            return Ok(Vec::new());
        }
        Ok(serde_json::from_value(res).unwrap_or_default())
    }

    pub async fn document_highlight(
        &self,
        uri: &str,
        position: LspPosition,
    ) -> Result<Vec<DocumentHighlight>, LspError> {
        let params = json!({
            "textDocument": { "uri": uri },
            "position": position,
        });
        let res = self
            .send_request("textDocument/documentHighlight", params)
            .await?;
        if res.is_null() {
            return Ok(Vec::new());
        }
        Ok(serde_json::from_value(res).unwrap_or_default())
    }

    pub async fn linked_editing_range(
        &self,
        uri: &str,
        position: LspPosition,
    ) -> Result<Option<LinkedEditingRanges>, LspError> {
        let params = json!({
            "textDocument": { "uri": uri },
            "position": position,
        });
        let res = self
            .send_request("textDocument/linkedEditingRange", params)
            .await?;
        if res.is_null() {
            return Ok(None);
        }
        Ok(serde_json::from_value(res).ok())
    }

    pub async fn document_color(&self, uri: &str) -> Result<Vec<ColorInformation>, LspError> {
        let params = json!({
            "textDocument": { "uri": uri },
        });
        let res = self
            .send_request("textDocument/documentColor", params)
            .await?;
        if res.is_null() {
            return Ok(Vec::new());
        }
        Ok(serde_json::from_value(res).unwrap_or_default())
    }

    pub async fn color_presentation(
        &self,
        uri: &str,
        color: LspColor,
        range: LspRange,
    ) -> Result<Vec<ColorPresentation>, LspError> {
        let params = ColorPresentationParams {
            text_document: TextDocumentIdentifier {
                uri: uri.to_string(),
            },
            color,
            range,
        };
        let res = self
            .send_request(
                "textDocument/colorPresentation",
                serde_json::to_value(params)?,
            )
            .await?;
        if res.is_null() {
            return Ok(Vec::new());
        }
        Ok(serde_json::from_value(res).unwrap_or_default())
    }

    pub async fn prepare_call_hierarchy(
        &self,
        uri: &str,
        position: LspPosition,
    ) -> Result<Vec<CallHierarchyItem>, LspError> {
        let params = json!({
            "textDocument": { "uri": uri },
            "position": position,
        });
        let res = self
            .send_request("textDocument/prepareCallHierarchy", params)
            .await?;
        if res.is_null() {
            return Ok(Vec::new());
        }
        Ok(serde_json::from_value(res).unwrap_or_default())
    }

    pub async fn call_hierarchy_incoming(
        &self,
        item: &CallHierarchyItem,
    ) -> Result<Vec<CallHierarchyIncomingCall>, LspError> {
        let params = json!({ "item": item });
        let res = self
            .send_request("callHierarchy/incomingCalls", params)
            .await?;
        if res.is_null() {
            return Ok(Vec::new());
        }
        Ok(serde_json::from_value(res).unwrap_or_default())
    }

    pub async fn call_hierarchy_outgoing(
        &self,
        item: &CallHierarchyItem,
    ) -> Result<Vec<CallHierarchyOutgoingCall>, LspError> {
        let params = json!({ "item": item });
        let res = self
            .send_request("callHierarchy/outgoingCalls", params)
            .await?;
        if res.is_null() {
            return Ok(Vec::new());
        }
        Ok(serde_json::from_value(res).unwrap_or_default())
    }

    pub async fn prepare_type_hierarchy(
        &self,
        uri: &str,
        position: LspPosition,
    ) -> Result<Vec<TypeHierarchyItem>, LspError> {
        let params = json!({
            "textDocument": { "uri": uri },
            "position": position,
        });
        let res = self
            .send_request("textDocument/prepareTypeHierarchy", params)
            .await?;
        if res.is_null() {
            return Ok(Vec::new());
        }
        Ok(serde_json::from_value(res).unwrap_or_default())
    }

    pub async fn type_hierarchy_supertypes(
        &self,
        item: &TypeHierarchyItem,
    ) -> Result<Vec<TypeHierarchyItem>, LspError> {
        let params = json!({ "item": item });
        let res = self
            .send_request("typeHierarchy/supertypes", params)
            .await?;
        if res.is_null() {
            return Ok(Vec::new());
        }
        Ok(serde_json::from_value(res).unwrap_or_default())
    }

    pub async fn type_hierarchy_subtypes(
        &self,
        item: &TypeHierarchyItem,
    ) -> Result<Vec<TypeHierarchyItem>, LspError> {
        let params = json!({ "item": item });
        let res = self
            .send_request("typeHierarchy/subtypes", params)
            .await?;
        if res.is_null() {
            return Ok(Vec::new());
        }
        Ok(serde_json::from_value(res).unwrap_or_default())
    }

    pub async fn formatting(
        &self,
        uri: &str,
        options: FormattingOptions,
    ) -> Result<Vec<LspTextEdit>, LspError> {
        let params = DocumentFormattingParams {
            text_document: TextDocumentIdentifier {
                uri: uri.to_string(),
            },
            options,
        };

        let res = self
            .send_request("textDocument/formatting", serde_json::to_value(params)?)
            .await?;

        if res.is_null() {
            return Ok(Vec::new());
        }

        if let Ok(edits) = serde_json::from_value::<Vec<LspTextEdit>>(res) {
            Ok(edits)
        } else {
            Ok(Vec::new())
        }
    }

    pub async fn range_formatting(
        &self,
        uri: &str,
        range: LspRange,
        options: FormattingOptions,
    ) -> Result<Vec<LspTextEdit>, LspError> {
        let params = DocumentRangeFormattingParams {
            text_document: TextDocumentIdentifier {
                uri: uri.to_string(),
            },
            range,
            options,
        };
        let res = self
            .send_request(
                "textDocument/rangeFormatting",
                serde_json::to_value(params)?,
            )
            .await?;
        if res.is_null() {
            return Ok(Vec::new());
        }
        Ok(serde_json::from_value(res).unwrap_or_default())
    }

    pub async fn on_type_formatting(
        &self,
        uri: &str,
        position: LspPosition,
        ch: &str,
        options: FormattingOptions,
    ) -> Result<Vec<LspTextEdit>, LspError> {
        let params = DocumentOnTypeFormattingParams {
            text_document: TextDocumentIdentifier {
                uri: uri.to_string(),
            },
            position,
            ch: ch.to_string(),
            options,
        };
        let res = self
            .send_request(
                "textDocument/onTypeFormatting",
                serde_json::to_value(params)?,
            )
            .await?;
        if res.is_null() {
            return Ok(Vec::new());
        }
        Ok(serde_json::from_value(res).unwrap_or_default())
    }

    pub async fn document_diagnostic(
        &self,
        uri: &str,
        identifier: Option<&str>,
        previous_result_id: Option<&str>,
    ) -> Result<Option<DocumentDiagnosticReport>, LspError> {
        let params = DocumentDiagnosticParams {
            text_document: TextDocumentIdentifier {
                uri: uri.to_string(),
            },
            identifier: identifier.map(ToString::to_string),
            previous_result_id: previous_result_id.map(ToString::to_string),
        };
        let res = self
            .send_request("textDocument/diagnostic", serde_json::to_value(params)?)
            .await?;
        if res.is_null() {
            return Ok(None);
        }
        let report: DocumentDiagnosticReport = serde_json::from_value(res)?;
        if let DocumentDiagnosticReport::Full { ref items, .. } = report {
            self.set_diagnostics(uri, items.clone());
        }
        Ok(Some(report))
    }

    pub async fn workspace_diagnostic(
        &self,
        identifier: Option<&str>,
        previous_result_ids: Vec<PreviousResultId>,
    ) -> Result<WorkspaceDiagnosticReport, LspError> {
        let params = WorkspaceDiagnosticParams {
            identifier: identifier.map(ToString::to_string),
            previous_result_ids,
        };
        let res = self
            .send_request("workspace/diagnostic", serde_json::to_value(params)?)
            .await?;
        if res.is_null() {
            return Ok(WorkspaceDiagnosticReport::default());
        }
        let report: WorkspaceDiagnosticReport = serde_json::from_value(res)?;
        for item in &report.items {
            if let WorkspaceDocumentDiagnosticReport::Full { uri, items, .. } = item {
                self.set_diagnostics(uri, items.clone());
            }
        }
        Ok(report)
    }

    pub async fn code_action(
        &self,
        uri: &str,
        range: LspRange,
        context: CodeActionContext,
    ) -> Result<Vec<CodeAction>, LspError> {
        let actions = self.code_action_resolvable(uri, range, context).await?;
        Ok(actions.into_iter().map(Into::into).collect())
    }

    /// Requests `textDocument/codeAction` preserving `data` for subsequent `codeAction/resolve`.
    pub async fn code_action_resolvable(
        &self,
        uri: &str,
        range: LspRange,
        context: CodeActionContext,
    ) -> Result<Vec<ResolvableCodeAction>, LspError> {
        let params = CodeActionParams {
            text_document: TextDocumentIdentifier {
                uri: uri.to_string(),
            },
            range,
            context,
        };

        let res = self
            .send_request("textDocument/codeAction", serde_json::to_value(params)?)
            .await?;

        if res.is_null() {
            return Ok(Vec::new());
        }

        if let Ok(actions) = serde_json::from_value::<Vec<ResolvableCodeAction>>(res.clone()) {
            Ok(actions)
        } else if let Ok(commands) = serde_json::from_value::<Vec<LspCommand>>(res) {
            Ok(commands
                .into_iter()
                .map(|cmd| ResolvableCodeAction {
                    title: cmd.title.clone(),
                    kind: Some(CodeActionKind::QUICKFIX.to_string()),
                    diagnostics: None,
                    is_preferred: None,
                    edit: None,
                    command: Some(cmd),
                    data: None,
                })
                .collect())
        } else {
            Ok(Vec::new())
        }
    }

    pub async fn code_action_resolve(&self, action: &CodeAction) -> Result<CodeAction, LspError> {
        let res = self
            .send_request("codeAction/resolve", serde_json::to_value(action)?)
            .await?;
        Ok(serde_json::from_value(res)?)
    }

    pub async fn code_action_resolve_full(
        &self,
        action: &ResolvableCodeAction,
    ) -> Result<ResolvableCodeAction, LspError> {
        let res = self
            .send_request("codeAction/resolve", serde_json::to_value(action)?)
            .await?;
        Ok(serde_json::from_value(res)?)
    }

    // --- Symbols, Workspace, File Operations & Notebooks ---

    pub async fn workspace_symbol(
        &self,
        query: &str,
    ) -> Result<Vec<SymbolInformation>, LspError> {
        let params = WorkspaceSymbolParams {
            query: query.to_string(),
        };

        let res = self
            .send_request("workspace/symbol", serde_json::to_value(params)?)
            .await?;

        if res.is_null() {
            return Ok(Vec::new());
        }

        if let Ok(symbols) = serde_json::from_value::<Vec<SymbolInformation>>(res) {
            Ok(symbols)
        } else {
            Ok(Vec::new())
        }
    }

    pub async fn document_symbol(
        &self,
        uri: &str,
    ) -> Result<Vec<SymbolInformation>, LspError> {
        let params = DocumentSymbolParams {
            text_document: TextDocumentIdentifier {
                uri: uri.to_string(),
            },
        };

        let res = self
            .send_request("textDocument/documentSymbol", serde_json::to_value(params)?)
            .await?;

        if res.is_null() {
            return Ok(Vec::new());
        }

        // Response can be Vec<SymbolInformation> or Vec<DocumentSymbol> (hierarchical)
        if let Ok(infos) = serde_json::from_value::<Vec<SymbolInformation>>(res.clone()) {
            Ok(infos)
        } else if let Ok(doc_symbols) = serde_json::from_value::<Vec<DocumentSymbol>>(res) {
            let mut list = Vec::new();
            Self::flatten_document_symbols(&doc_symbols, uri, None, &mut list);
            Ok(list)
        } else {
            Ok(Vec::new())
        }
    }

    pub async fn document_symbol_hierarchical(
        &self,
        uri: &str,
    ) -> Result<Vec<DocumentSymbol>, LspError> {
        let params = DocumentSymbolParams {
            text_document: TextDocumentIdentifier {
                uri: uri.to_string(),
            },
        };
        let res = self
            .send_request("textDocument/documentSymbol", serde_json::to_value(params)?)
            .await?;
        if res.is_null() {
            return Ok(Vec::new());
        }
        if let Ok(doc_symbols) = serde_json::from_value::<Vec<DocumentSymbol>>(res.clone()) {
            Ok(doc_symbols)
        } else if let Ok(infos) = serde_json::from_value::<Vec<SymbolInformation>>(res) {
            Ok(infos
                .into_iter()
                .map(|i| DocumentSymbol {
                    name: i.name,
                    detail: i.container_name,
                    kind: i.kind,
                    tags: i.tags,
                    deprecated: i.deprecated,
                    range: i.location.range,
                    selection_range: i.location.range,
                    children: None,
                })
                .collect())
        } else {
            Ok(Vec::new())
        }
    }

    fn flatten_document_symbols(
        symbols: &[DocumentSymbol],
        uri: &str,
        container_name: Option<String>,
        acc: &mut Vec<SymbolInformation>,
    ) {
        for s in symbols {
            acc.push(SymbolInformation {
                name: s.name.clone(),
                kind: s.kind,
                tags: s.tags.clone(),
                deprecated: s.deprecated,
                location: LspLocation {
                    uri: uri.to_string(),
                    range: s.range,
                },
                container_name: container_name.clone(),
            });
            if let Some(children) = &s.children {
                Self::flatten_document_symbols(children, uri, Some(s.name.clone()), acc);
            }
        }
    }

    pub async fn did_change_workspace_folders(
        &self,
        added: Vec<WorkspaceFolder>,
        removed: Vec<WorkspaceFolder>,
    ) -> Result<(), LspError> {
        let params = DidChangeWorkspaceFoldersParams {
            event: WorkspaceFoldersChangeEvent { added, removed },
        };
        self.send_notification(
            "workspace/didChangeWorkspaceFolders",
            serde_json::to_value(params)?,
        )
        .await
    }

    pub async fn did_change_configuration(&self, settings: Value) -> Result<(), LspError> {
        let params = DidChangeConfigurationParams { settings };
        self.send_notification(
            "workspace/didChangeConfiguration",
            serde_json::to_value(params)?,
        )
        .await
    }

    pub async fn did_change_watched_files(
        &self,
        changes: Vec<FileEvent>,
    ) -> Result<(), LspError> {
        let params = DidChangeWatchedFilesParams { changes };
        self.send_notification(
            "workspace/didChangeWatchedFiles",
            serde_json::to_value(params)?,
        )
        .await
    }

    pub async fn execute_command(
        &self,
        command: &str,
        arguments: Option<Vec<Value>>,
    ) -> Result<Value, LspError> {
        let params = ExecuteCommandParams {
            command: command.to_string(),
            arguments,
        };
        self.send_request("workspace/executeCommand", serde_json::to_value(params)?)
            .await
    }

    pub async fn will_create_files(
        &self,
        files: Vec<FileCreate>,
    ) -> Result<Option<WorkspaceEdit>, LspError> {
        let params = CreateFilesParams { files };
        let res = self
            .send_request("workspace/willCreateFiles", serde_json::to_value(params)?)
            .await?;
        if res.is_null() {
            return Ok(None);
        }
        Ok(serde_json::from_value(res).ok())
    }

    pub async fn did_create_files(&self, files: Vec<FileCreate>) -> Result<(), LspError> {
        let params = CreateFilesParams { files };
        self.send_notification("workspace/didCreateFiles", serde_json::to_value(params)?)
            .await
    }

    pub async fn will_rename_files(
        &self,
        files: Vec<FileRename>,
    ) -> Result<Option<WorkspaceEdit>, LspError> {
        let params = RenameFilesParams { files };
        let res = self
            .send_request("workspace/willRenameFiles", serde_json::to_value(params)?)
            .await?;
        if res.is_null() {
            return Ok(None);
        }
        Ok(serde_json::from_value(res).ok())
    }

    pub async fn did_rename_files(&self, files: Vec<FileRename>) -> Result<(), LspError> {
        let params = RenameFilesParams { files };
        self.send_notification("workspace/didRenameFiles", serde_json::to_value(params)?)
            .await
    }

    pub async fn will_delete_files(
        &self,
        files: Vec<FileDelete>,
    ) -> Result<Option<WorkspaceEdit>, LspError> {
        let params = DeleteFilesParams { files };
        let res = self
            .send_request("workspace/willDeleteFiles", serde_json::to_value(params)?)
            .await?;
        if res.is_null() {
            return Ok(None);
        }
        Ok(serde_json::from_value(res).ok())
    }

    pub async fn did_delete_files(&self, files: Vec<FileDelete>) -> Result<(), LspError> {
        let params = DeleteFilesParams { files };
        self.send_notification("workspace/didDeleteFiles", serde_json::to_value(params)?)
            .await
    }

    // --- Notebook Document Synchronization (LSP 3.17) ---

    pub async fn notebook_did_open(
        &self,
        params: DidOpenNotebookDocumentParams,
    ) -> Result<(), LspError> {
        self.send_notification("notebookDocument/didOpen", serde_json::to_value(params)?)
            .await
    }

    pub async fn notebook_did_change(
        &self,
        params: DidChangeNotebookDocumentParams,
    ) -> Result<(), LspError> {
        self.send_notification("notebookDocument/didChange", serde_json::to_value(params)?)
            .await
    }

    pub async fn notebook_did_save(
        &self,
        params: DidSaveNotebookDocumentParams,
    ) -> Result<(), LspError> {
        self.send_notification("notebookDocument/didSave", serde_json::to_value(params)?)
            .await
    }

    pub async fn notebook_did_close(
        &self,
        params: DidCloseNotebookDocumentParams,
    ) -> Result<(), LspError> {
        self.send_notification("notebookDocument/didClose", serde_json::to_value(params)?)
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::duplex;

    #[tokio::test]
    async fn test_lsp_client_lifecycle_and_features_mock() {
        let (client_read, mut server_write) = duplex(4096);
        let (mut server_read, client_write) = duplex(4096);

        let client = LspClient::from_io(client_read, client_write);

        // Server mock task
        tokio::spawn(async move {
            let mut buf = Vec::new();

            // 1. Expect initialize request
            let msg = read_framed_message(&mut server_read, &mut buf).await.unwrap().unwrap();
            let req: Value = serde_json::from_slice(&msg).unwrap();
            assert_eq!(req["method"], "initialize");
            let id = req["id"].as_u64().unwrap();

            let resp = json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "capabilities": {
                        "textDocumentSync": 1,
                        "completionProvider": { "triggerCharacters": [".", ":"] },
                        "hoverProvider": true,
                        "definitionProvider": true
                    }
                }
            });
            write_framed_message(&mut server_write, &serde_json::to_vec(&resp).unwrap()).await.unwrap();

            // 2. Expect initialized notification
            let msg = read_framed_message(&mut server_read, &mut buf).await.unwrap().unwrap();
            let notif: Value = serde_json::from_slice(&msg).unwrap();
            assert_eq!(notif["method"], "initialized");

            // 3. Expect didOpen notification
            let msg = read_framed_message(&mut server_read, &mut buf).await.unwrap().unwrap();
            let open: Value = serde_json::from_slice(&msg).unwrap();
            assert_eq!(open["method"], "textDocument/didOpen");
            assert_eq!(open["params"]["textDocument"]["languageId"], "rust");

            // 4. Expect completion request
            let msg = read_framed_message(&mut server_read, &mut buf).await.unwrap().unwrap();
            let comp_req: Value = serde_json::from_slice(&msg).unwrap();
            assert_eq!(comp_req["method"], "textDocument/completion");
            let comp_id = comp_req["id"].as_u64().unwrap();

            let comp_resp = json!({
                "jsonrpc": "2.0",
                "id": comp_id,
                "result": [
                    {
                        "label": "clone",
                        "kind": 2,
                        "detail": "fn(&self) -> Self",
                        "documentation": "Returns a copy of the value.",
                        "insertText": "clone()"
                    }
                ]
            });
            write_framed_message(&mut server_write, &serde_json::to_vec(&comp_resp).unwrap()).await.unwrap();

            // 5. Expect hover request
            let msg = read_framed_message(&mut server_read, &mut buf).await.unwrap().unwrap();
            let hover_req: Value = serde_json::from_slice(&msg).unwrap();
            assert_eq!(hover_req["method"], "textDocument/hover");
            let hover_id = hover_req["id"].as_u64().unwrap();

            let hover_resp = json!({
                "jsonrpc": "2.0",
                "id": hover_id,
                "result": {
                    "contents": {
                        "kind": "markdown",
                        "value": "```rust\npub fn clone(&self) -> Self\n```"
                    }
                }
            });
            write_framed_message(&mut server_write, &serde_json::to_vec(&hover_resp).unwrap()).await.unwrap();

            // 6. Expect definition request
            let msg = read_framed_message(&mut server_read, &mut buf).await.unwrap().unwrap();
            let def_req: Value = serde_json::from_slice(&msg).unwrap();
            assert_eq!(def_req["method"], "textDocument/definition");
            let def_id = def_req["id"].as_u64().unwrap();

            let def_resp = json!({
                "jsonrpc": "2.0",
                "id": def_id,
                "result": [{
                    "uri": "file:///workspace/main.rs",
                    "range": {
                        "start": { "line": 0, "character": 4 },
                        "end": { "line": 0, "character": 8 }
                    }
                }]
            });
            write_framed_message(&mut server_write, &serde_json::to_vec(&def_resp).unwrap()).await.unwrap();
        });

        // Client execution
        let caps = client.initialize(InitializeParams::default()).await.unwrap();
        assert!(caps.completion_provider.is_some());
        client.initialized().await.unwrap();

        client.did_open("file:///workspace/main.rs", "rust", 1, "fn main() {}").await.unwrap();

        let items = client.completion("file:///workspace/main.rs", LspPosition::new(0, 5), None).await.unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].label, "clone");
        assert_eq!(items[0].insert_text, Some("clone()".to_string()));

        let hover = client.hover("file:///workspace/main.rs", LspPosition::new(0, 5)).await.unwrap().unwrap();
        assert_eq!(hover.contents.kind, MarkupKind::Markdown);
        assert!(hover.contents.value.contains("pub fn clone"));

        let defs = client.definition("file:///workspace/main.rs", LspPosition::new(0, 5)).await.unwrap();
        assert_eq!(defs.len(), 1);
        assert_eq!(defs[0].uri, "file:///workspace/main.rs");
        assert_eq!(defs[0].range.start.line, 0);
    }

    #[tokio::test]
    async fn test_lsp_client_incremental_sync_and_server_error() {
        let (client_read, mut server_write) = duplex(4096);
        let (mut server_read, client_write) = duplex(4096);

        let client = LspClient::from_io(client_read, client_write);

        tokio::spawn(async move {
            let mut buf = Vec::new();

            // 1. Receive incremental didChange
            let msg = read_framed_message(&mut server_read, &mut buf).await.unwrap().unwrap();
            let change: Value = serde_json::from_slice(&msg).unwrap();
            assert_eq!(change["method"], "textDocument/didChange");
            assert_eq!(change["params"]["textDocument"]["version"], 2);
            assert_eq!(change["params"]["contentChanges"][0]["text"], "x");

            // 2. Receive hover request and return error
            let msg = read_framed_message(&mut server_read, &mut buf).await.unwrap().unwrap();
            let req: Value = serde_json::from_slice(&msg).unwrap();
            assert_eq!(req["method"], "textDocument/hover");
            let id = req["id"].as_u64().unwrap();

            let err_resp = json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": {
                    "code": -32603,
                    "message": "Internal error occurred"
                }
            });
            write_framed_message(&mut server_write, &serde_json::to_vec(&err_resp).unwrap()).await.unwrap();
        });

        let change_range = LspRange::new(LspPosition::new(1, 4), LspPosition::new(1, 5));
        client.did_change_incremental("file:///a.rs", 2, change_range, "x").await.unwrap();

        let hover_res = client.hover("file:///a.rs", LspPosition::new(1, 4)).await;
        assert!(matches!(hover_res, Err(LspError::ServerError { code: -32603, .. })));
    }

    #[tokio::test]
    async fn test_lsp_client_disconnect_fails_pending_requests() {
        let (client_read, server_write) = duplex(4096);
        let (server_read, client_write) = duplex(4096);

        let client = LspClient::from_io(client_read, client_write);

        // Abruptly drop server read and write streams to simulate server crash / EOF
        drop(server_write);
        drop(server_read);

        // Give reader task a moment to detect EOF
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;

        let res = client.send_request("test/ping", Value::Null).await;
        assert!(res.is_err());
    }

    #[tokio::test]
    async fn test_lsp_client_formatting_and_code_action() {
        let (client_read, mut server_write) = duplex(4096);
        let (mut server_read, client_write) = duplex(4096);

        let client = LspClient::from_io(client_read, client_write);

        tokio::spawn(async move {
            let mut buf = Vec::new();

            // 1. Formatting request
            let msg = read_framed_message(&mut server_read, &mut buf).await.unwrap().unwrap();
            let req: Value = serde_json::from_slice(&msg).unwrap();
            assert_eq!(req["method"], "textDocument/formatting");
            assert_eq!(req["params"]["options"]["tabSize"], 4);
            let id = req["id"].as_u64().unwrap();

            let resp = json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": [
                    {
                        "range": {
                            "start": { "line": 0, "character": 0 },
                            "end": { "line": 0, "character": 5 }
                        },
                        "newText": "    "
                    }
                ]
            });
            write_framed_message(&mut server_write, &serde_json::to_vec(&resp).unwrap()).await.unwrap();

            // 2. Code Action request
            let msg = read_framed_message(&mut server_read, &mut buf).await.unwrap().unwrap();
            let req: Value = serde_json::from_slice(&msg).unwrap();
            assert_eq!(req["method"], "textDocument/codeAction");
            let id = req["id"].as_u64().unwrap();

            let resp = json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": [
                    {
                        "title": "Fix typo",
                        "kind": "quickfix",
                        "edit": {
                            "changes": {
                                "file:///test.rs": [
                                    {
                                        "range": {
                                            "start": { "line": 0, "character": 0 },
                                            "end": { "line": 0, "character": 4 }
                                        },
                                        "newText": "fixed"
                                    }
                                ]
                            }
                        }
                    }
                ]
            });
            write_framed_message(&mut server_write, &serde_json::to_vec(&resp).unwrap()).await.unwrap();
        });

        let edits = client
            .formatting("file:///test.rs", FormattingOptions::new(4, true))
            .await
            .unwrap();
        assert_eq!(edits.len(), 1);
        assert_eq!(edits[0].new_text, "    ");

        let actions = client
            .code_action(
                "file:///test.rs",
                LspRange::new(LspPosition::new(0, 0), LspPosition::new(0, 4)),
                CodeActionContext::default(),
            )
            .await
            .unwrap();
        assert_eq!(actions.len(), 1);
        assert_eq!(actions[0].title, "Fix typo");
        assert_eq!(actions[0].kind.as_deref(), Some("quickfix"));
        assert!(actions[0].edit.is_some());
    }

    #[tokio::test]
    async fn test_lsp_client_phase9_m1_endpoints() {
        let (client_read, mut server_write) = duplex(8192);
        let (mut server_read, client_write) = duplex(8192);

        let client = LspClient::from_io(client_read, client_write);

        tokio::spawn(async move {
            let mut buf = Vec::new();
            while let Ok(Some(msg)) = read_framed_message(&mut server_read, &mut buf).await {
                let req: Value = serde_json::from_slice(&msg).unwrap();
                let id = req["id"].as_u64().unwrap();
                let method = req["method"].as_str().unwrap();
                let result = match method {
                    "textDocument/signatureHelp" => json!({
                        "signatures": [{ "label": "fn sum(a: i32, b: i32)" }],
                        "activeSignature": 0,
                        "activeParameter": 1
                    }),
                    "textDocument/references" | "textDocument/implementation" | "textDocument/typeDefinition" => json!([{
                        "uri": "file:///lib.rs",
                        "range": { "start": { "line": 4, "character": 2 }, "end": { "line": 4, "character": 5 } }
                    }]),
                    "textDocument/prepareRename" => json!({
                        "range": { "start": { "line": 1, "character": 4 }, "end": { "line": 1, "character": 7 } },
                        "placeholder": "sum"
                    }),
                    "textDocument/rename" => json!({
                        "changes": {
                            "file:///lib.rs": [{
                                "range": { "start": { "line": 1, "character": 4 }, "end": { "line": 1, "character": 7 } },
                                "newText": "total"
                            }]
                        }
                    }),
                    "textDocument/semanticTokens/full" => json!({
                        "resultId": "1",
                        "data": [0, 4, 3, 0, 1]
                    }),
                    "textDocument/inlayHint" => json!([{
                        "position": { "line": 1, "character": 10 },
                        "label": ": i32",
                        "kind": 1
                    }]),
                    "textDocument/codeLens" => json!([{
                        "range": { "start": { "line": 0, "character": 0 }, "end": { "line": 0, "character": 6 } },
                        "command": { "title": "Run Test", "command": "rust.run" }
                    }]),
                    "textDocument/documentLink" => json!([{
                        "range": { "start": { "line": 2, "character": 3 }, "end": { "line": 2, "character": 18 } },
                        "target": "https://rust-lang.org"
                    }]),
                    "textDocument/prepareCallHierarchy" => json!([{
                        "name": "main",
                        "kind": 12,
                        "uri": "file:///main.rs",
                        "range": { "start": { "line": 0, "character": 0 }, "end": { "line": 5, "character": 1 } },
                        "selectionRange": { "start": { "line": 0, "character": 3 }, "end": { "line": 0, "character": 7 } }
                    }]),
                    "callHierarchy/incomingCalls" => json!([{
                        "from": {
                            "name": "entry",
                            "kind": 12,
                            "uri": "file:///lib.rs",
                            "range": { "start": { "line": 10, "character": 0 }, "end": { "line": 12, "character": 1 } },
                            "selectionRange": { "start": { "line": 10, "character": 3 }, "end": { "line": 10, "character": 8 } }
                        },
                        "fromRanges": [{ "start": { "line": 11, "character": 4 }, "end": { "line": 11, "character": 8 } }]
                    }]),
                    "textDocument/prepareTypeHierarchy" => json!([{
                        "name": "MyTrait",
                        "kind": 11,
                        "uri": "file:///types.rs",
                        "range": { "start": { "line": 0, "character": 0 }, "end": { "line": 2, "character": 1 } },
                        "selectionRange": { "start": { "line": 0, "character": 6 }, "end": { "line": 0, "character": 13 } }
                    }]),
                    "typeHierarchy/subtypes" => json!([{
                        "name": "MyStruct",
                        "kind": 23,
                        "uri": "file:///types.rs",
                        "range": { "start": { "line": 4, "character": 0 }, "end": { "line": 6, "character": 1 } },
                        "selectionRange": { "start": { "line": 4, "character": 7 }, "end": { "line": 4, "character": 15 } }
                    }]),
                    _ => Value::Null,
                };
                let resp = json!({ "jsonrpc": "2.0", "id": id, "result": result });
                write_framed_message(&mut server_write, &serde_json::to_vec(&resp).unwrap())
                    .await
                    .unwrap();
            }
        });

        let pos = LspPosition::new(1, 5);
        let range = LspRange::new(LspPosition::new(0, 0), LspPosition::new(5, 0));
        let sig = client.signature_help("file:///main.rs", pos).await.unwrap().unwrap();
        assert_eq!(sig.active_parameter, Some(1));
        assert_eq!(client.references("file:///main.rs", pos, true).await.unwrap().len(), 1);
        assert_eq!(client.implementation("file:///main.rs", pos).await.unwrap().len(), 1);
        assert_eq!(client.type_definition("file:///main.rs", pos).await.unwrap().len(), 1);
        assert_eq!(client.prepare_rename("file:///main.rs", pos).await.unwrap().unwrap().placeholder.as_deref(), Some("sum"));
        let edit = client.rename("file:///main.rs", pos, "total").await.unwrap().unwrap();
        assert!(edit.changes.as_ref().unwrap().contains_key("file:///lib.rs"));
        assert_eq!(client.semantic_tokens_full("file:///main.rs").await.unwrap().unwrap().data.len(), 5);
        assert_eq!(client.inlay_hints("file:///main.rs", range).await.unwrap().len(), 1);
        assert_eq!(client.code_lens("file:///main.rs").await.unwrap()[0].command.as_ref().unwrap().title, "Run Test");
        assert_eq!(client.document_links("file:///main.rs").await.unwrap()[0].target.as_deref(), Some("https://rust-lang.org"));
        let calls = client.prepare_call_hierarchy("file:///main.rs", pos).await.unwrap();
        assert_eq!(client.call_hierarchy_incoming(&calls[0]).await.unwrap()[0].from.name, "entry");
        let types = client.prepare_type_hierarchy("file:///types.rs", pos).await.unwrap();
        assert_eq!(client.type_hierarchy_subtypes(&types[0]).await.unwrap()[0].name, "MyStruct");
    }
}
