//! DAP client process lifecycle, reverse-request handling, stderr capture, and full request/event routing.

use super::types::*;
use crate::codec::{read_framed_message, write_framed_message, CodecError};
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::Arc;
use thiserror::Error;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, BufReader};
use tokio::sync::{broadcast, mpsc, oneshot};

const MAX_DAP_STDERR_LINES: usize = 1000;

#[derive(Debug, Error)]
pub enum DapError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("Codec error: {0}")]
    Codec(#[from] CodecError),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("DAP adapter error: {message}")]
    AdapterError { message: String },
    #[error("DAP client not running")]
    NotRunning,
    #[error("Request cancelled or channel closed")]
    ChannelClosed,
    #[error("Timeout waiting for response")]
    Timeout,
}

type PendingMap = Arc<Mutex<HashMap<i64, oneshot::Sender<Result<Value, DapError>>>>>;
pub type DapEventListener = Arc<dyn Fn(&DapMessage) + Send + Sync>;
pub type DapTypedEventListener = Arc<dyn Fn(&DapEvent) + Send + Sync>;
pub type DapStderrListener = Arc<dyn Fn(&StderrEventBody) + Send + Sync>;
pub type DapReverseRequestHandler =
    Arc<dyn Fn(Option<Value>) -> Result<Option<Value>, String> + Send + Sync>;
pub type RunInTerminalHandler =
    Arc<dyn Fn(&RunInTerminalRequestArguments) -> Result<RunInTerminalResponseBody, String> + Send + Sync>;
pub type StartDebuggingHandler =
    Arc<dyn Fn(&StartDebuggingRequestArguments) -> Result<(), String> + Send + Sync>;

struct ReverseRequestState {
    handlers: Mutex<HashMap<String, DapReverseRequestHandler>>,
    run_in_terminal: Mutex<Option<RunInTerminalHandler>>,
    start_debugging: Mutex<Option<StartDebuggingHandler>>,
}

impl ReverseRequestState {
    fn new() -> Self {
        Self {
            handlers: Mutex::new(HashMap::new()),
            run_in_terminal: Mutex::new(None),
            start_debugging: Mutex::new(None),
        }
    }

    fn dispatch(&self, command: &str, arguments: Option<Value>) -> Result<Option<Value>, String> {
        let custom = self.handlers.lock().get(command).cloned();
        if let Some(h) = custom {
            return h(arguments);
        }

        match command {
            "runInTerminal" => {
                let args: RunInTerminalRequestArguments = serde_json::from_value(
                    arguments.unwrap_or_else(|| json!({})),
                )
                .map_err(|e| format!("Invalid runInTerminal arguments: {}", e))?;
                let handler = self.run_in_terminal.lock().clone();
                if let Some(h) = handler {
                    let body = h(&args)?;
                    let val = serde_json::to_value(body)
                        .map_err(|e| format!("Failed to serialize runInTerminal response: {}", e))?;
                    Ok(Some(val))
                } else {
                    Err("No runInTerminal handler registered".to_string())
                }
            }
            "startDebugging" => {
                let args: StartDebuggingRequestArguments = serde_json::from_value(
                    arguments.unwrap_or_else(|| json!({})),
                )
                .map_err(|e| format!("Invalid startDebugging arguments: {}", e))?;
                let handler = self.start_debugging.lock().clone();
                if let Some(h) = handler {
                    h(&args)?;
                    Ok(None)
                } else {
                    Err("No startDebugging handler registered".to_string())
                }
            }
            other => Err(format!("Unsupported DAP reverse request: {}", other)),
        }
    }
}

#[derive(Clone)]
pub struct DapClient {
    next_seq: Arc<AtomicI64>,
    pending: PendingMap,
    tx_outbound: mpsc::Sender<Vec<u8>>,
    capabilities: Arc<Mutex<Option<Capabilities>>>,
    is_running: Arc<AtomicBool>,
    event_listeners: Arc<Mutex<Vec<DapEventListener>>>,
    typed_event_listeners: Arc<Mutex<Vec<DapTypedEventListener>>>,
    stderr_listeners: Arc<Mutex<Vec<DapStderrListener>>>,
    stderr_lines: Arc<Mutex<VecDeque<StderrEventBody>>>,
    stderr_tx: broadcast::Sender<StderrEventBody>,
    reverse_requests: Arc<ReverseRequestState>,
    child: Arc<Mutex<Option<tokio::process::Child>>>,
}

impl DapClient {
    /// Spawns a debug adapter process (e.g. `gdb`, `lldb-vscode`, `codelldb`, `debugpy`)
    /// with stdio communication and continuous `stderr` capture.
    pub fn spawn_process(
        command: &str,
        args: &[&str],
        cwd: Option<PathBuf>,
    ) -> Result<Self, DapError> {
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
            .ok_or_else(|| std::io::Error::other("Failed to open debug adapter stdout"))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| std::io::Error::other("Failed to open debug adapter stdin"))?;
        let stderr = child.stderr.take();

        let client = Self::from_io_with_stderr(stdout, stdin, stderr);
        *client.child.lock() = Some(child);
        Ok(client)
    }

    /// Connects a `DapClient` to a TCP DAP server (e.g. `ms-vscode.js-debug`'s `dapDebugServer.js`).
    pub async fn connect_tcp(addr: SocketAddr) -> Result<Self, DapError> {
        let stream = tokio::net::TcpStream::connect(addr).await?;
        let (reader, writer) = stream.into_split();
        Ok(Self::from_io(reader, writer))
    }

    /// Attaches an owned child process to this client so it is cleaned up on drop/disconnect.
    pub fn attach_child_process(&self, child: tokio::process::Child) {
        *self.child.lock() = Some(child);
    }

    /// Creates a DAP client connected to custom async reader/writer streams.
    /// Ideal for unit tests using `tokio::io::duplex`.
    pub fn from_io<R, W>(reader: R, writer: W) -> Self
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        Self::from_io_with_stderr::<R, W, tokio::io::Empty>(reader, writer, None)
    }

    /// Creates a DAP client connected to custom async reader/writer streams plus an optional
    /// async `stderr` stream drained continuously into structured `Stderr` events.
    pub fn from_io_with_stderr<R, W, E>(reader: R, mut writer: W, stderr: Option<E>) -> Self
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
        E: AsyncRead + Unpin + Send + 'static,
    {
        let next_seq = Arc::new(AtomicI64::new(1));
        let pending: PendingMap = Arc::new(Mutex::new(HashMap::new()));
        let (tx_outbound, mut rx_outbound) = mpsc::channel::<Vec<u8>>(256);
        let capabilities = Arc::new(Mutex::new(None));
        let is_running = Arc::new(AtomicBool::new(true));
        let event_listeners: Arc<Mutex<Vec<DapEventListener>>> = Arc::new(Mutex::new(Vec::new()));
        let typed_event_listeners: Arc<Mutex<Vec<DapTypedEventListener>>> =
            Arc::new(Mutex::new(Vec::new()));
        let stderr_listeners: Arc<Mutex<Vec<DapStderrListener>>> = Arc::new(Mutex::new(Vec::new()));
        let stderr_lines = Arc::new(Mutex::new(VecDeque::new()));
        let (stderr_tx, _) = broadcast::channel::<StderrEventBody>(256);
        let reverse_requests = Arc::new(ReverseRequestState::new());

        // Continuous stderr drain task emitting structured Stderr events + output(stderr) DAP events
        if let Some(err_stream) = stderr {
            let err_lines = stderr_lines.clone();
            let err_listeners = stderr_listeners.clone();
            let err_tx = stderr_tx.clone();
            let ev_listeners = event_listeners.clone();
            let typed_listeners = typed_event_listeners.clone();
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
                            let output = format!("{}\n", line);
                            let timestamp_ms = std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .map(|d| d.as_millis() as u64)
                                .unwrap_or(0);
                            let ev = StderrEventBody {
                                line,
                                output: output.clone(),
                                timestamp_ms,
                            };
                            {
                                let mut buf = err_lines.lock();
                                if buf.len() >= MAX_DAP_STDERR_LINES {
                                    buf.pop_front();
                                }
                                buf.push_back(ev.clone());
                            }
                            let _ = err_tx.send(ev.clone());
                            for l in err_listeners.lock().clone() {
                                l(&ev);
                            }
                            // Emit structured typed Stderr event
                            let typed_ev = DapEvent::Stderr(ev.clone());
                            for l in typed_listeners.lock().clone() {
                                l(&typed_ev);
                            }
                            // Emit standard DAP output(category="stderr") for Debug Console consumers
                            let dap_output_msg = DapMessage::Event {
                                seq: 0,
                                event: "output".to_string(),
                                body: Some(json!({
                                    "category": "stderr",
                                    "output": output,
                                })),
                            };
                            for l in ev_listeners.lock().clone() {
                                l(&dap_output_msg);
                            }
                        }
                        Err(_) => break,
                    }
                }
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

        // Inbound reader loop (handles Responses, Events, and Adapter -> Client Reverse Requests)
        let pending_clone = pending.clone();
        let listeners_clone = event_listeners.clone();
        let typed_listeners_clone = typed_event_listeners.clone();
        let caps_clone = capabilities.clone();
        let is_running_inbound = is_running.clone();
        let reverse_clone = reverse_requests.clone();
        let tx_outbound_reader = tx_outbound.clone();
        let seq_clone = next_seq.clone();

        tokio::spawn(async move {
            let mut reader = reader;
            let mut buffer = Vec::new();

            loop {
                match read_framed_message(&mut reader, &mut buffer).await {
                    Ok(Some(bytes)) => {
                        if let Ok(msg) = serde_json::from_slice::<DapMessage>(&bytes) {
                            match &msg {
                                DapMessage::Response {
                                    request_seq,
                                    success,
                                    message,
                                    body,
                                    ..
                                } => {
                                    let sender = pending_clone.lock().remove(request_seq);
                                    if let Some(tx) = sender {
                                        if *success {
                                            let _ =
                                                tx.send(Ok(body.clone().unwrap_or(Value::Null)));
                                        } else {
                                            let err_msg = message
                                                .clone()
                                                .unwrap_or_else(|| "Unknown DAP error".to_string());
                                            let _ = tx.send(Err(DapError::AdapterError {
                                                message: err_msg,
                                            }));
                                        }
                                    }
                                }
                                DapMessage::Event { .. } => {
                                    if let Some(typed) = DapEvent::from_message(&msg) {
                                        if let DapEvent::Capabilities(ref cap_ev) = typed {
                                            *caps_clone.lock() = Some(cap_ev.capabilities.clone());
                                        }
                                        let t_listeners = typed_listeners_clone.lock().clone();
                                        for listener in t_listeners {
                                            listener(&typed);
                                        }
                                    }
                                    let listeners = listeners_clone.lock().clone();
                                    for listener in listeners {
                                        listener(&msg);
                                    }
                                }
                                DapMessage::Request {
                                    seq: req_seq,
                                    command,
                                    arguments,
                                } => {
                                    let rev = reverse_clone.clone();
                                    let tx = tx_outbound_reader.clone();
                                    let seq_gen = seq_clone.clone();
                                    let req_seq = *req_seq;
                                    let command = command.clone();
                                    let arguments = arguments.clone();
                                    tokio::spawn(async move {
                                        let resp_seq = seq_gen.fetch_add(1, Ordering::SeqCst);
                                        let response = match rev.dispatch(&command, arguments) {
                                            Ok(body) => DapMessage::Response {
                                                seq: resp_seq,
                                                request_seq: req_seq,
                                                success: true,
                                                command,
                                                message: None,
                                                body,
                                            },
                                            Err(err_msg) => DapMessage::Response {
                                                seq: resp_seq,
                                                request_seq: req_seq,
                                                success: false,
                                                command,
                                                message: Some(err_msg),
                                                body: None,
                                            },
                                        };
                                        if let Ok(resp_bytes) = serde_json::to_vec(&response) {
                                            let _ = tx.send(resp_bytes).await;
                                        }
                                    });
                                }
                            }
                        }
                    }
                    Ok(None) => break,
                    Err(_) => break,
                }
            }

            is_running_inbound.store(false, Ordering::SeqCst);
            let mut guard = pending_clone.lock();
            for (_, tx) in guard.drain() {
                let _ = tx.send(Err(DapError::ChannelClosed));
            }
        });

        Self {
            next_seq,
            pending,
            tx_outbound,
            capabilities,
            is_running,
            event_listeners,
            typed_event_listeners,
            stderr_listeners,
            stderr_lines,
            stderr_tx,
            reverse_requests,
            child: Arc::new(Mutex::new(None)),
        }
    }

    pub fn is_running(&self) -> bool {
        self.is_running.load(Ordering::SeqCst)
    }

    pub fn add_event_listener<F>(&self, listener: F)
    where
        F: Fn(&DapMessage) + Send + Sync + 'static,
    {
        self.event_listeners.lock().push(Arc::new(listener));
    }

    /// Subscribes to parsed, strongly-typed [`DapEvent`] notifications (including `Stderr`,
    /// `LoadedSource`, `Module`, `Memory`, `Invalidated`, `Progress*`, `Capabilities`, `Process`,
    /// `Breakpoint`).
    pub fn add_typed_event_listener<F>(&self, listener: F)
    where
        F: Fn(&DapEvent) + Send + Sync + 'static,
    {
        self.typed_event_listeners.lock().push(Arc::new(listener));
    }

    /// Subscribes to structured `StderrEventBody` events captured from the adapter's `stderr`.
    pub fn on_stderr<F>(&self, listener: F)
    where
        F: Fn(&StderrEventBody) + Send + Sync + 'static,
    {
        self.stderr_listeners.lock().push(Arc::new(listener));
    }

    /// Returns a broadcast receiver streaming adapter `stderr` events.
    pub fn subscribe_stderr(&self) -> broadcast::Receiver<StderrEventBody> {
        self.stderr_tx.subscribe()
    }

    /// Returns buffered adapter `stderr` events captured so far.
    pub fn recent_stderr(&self) -> Vec<StderrEventBody> {
        self.stderr_lines.lock().iter().cloned().collect()
    }

    /// Registers a generic reverse-request handler for any adapter -> client DAP command.
    pub fn register_reverse_request_handler<F>(&self, command: impl Into<String>, handler: F)
    where
        F: Fn(Option<Value>) -> Result<Option<Value>, String> + Send + Sync + 'static,
    {
        self.reverse_requests
            .handlers
            .lock()
            .insert(command.into(), Arc::new(handler));
    }

    /// Registers the handler invoked when a debug adapter sends a `runInTerminal` reverse request.
    pub fn on_run_in_terminal<F>(&self, handler: F)
    where
        F: Fn(&RunInTerminalRequestArguments) -> Result<RunInTerminalResponseBody, String>
            + Send
            + Sync
            + 'static,
    {
        *self.reverse_requests.run_in_terminal.lock() = Some(Arc::new(handler));
    }

    /// Registers the handler invoked when a debug adapter sends a `startDebugging` reverse request.
    pub fn on_start_debugging<F>(&self, handler: F)
    where
        F: Fn(&StartDebuggingRequestArguments) -> Result<(), String> + Send + Sync + 'static,
    {
        *self.reverse_requests.start_debugging.lock() = Some(Arc::new(handler));
    }

    pub fn capabilities(&self) -> Option<Capabilities> {
        self.capabilities.lock().clone()
    }

    /// Generic request dispatch.
    pub async fn send_request(
        &self,
        command: &str,
        arguments: Option<Value>,
    ) -> Result<Value, DapError> {
        if !self.is_running() {
            return Err(DapError::NotRunning);
        }

        let seq = self.next_seq.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().insert(seq, tx);

        let req = DapMessage::Request {
            seq,
            command: command.to_string(),
            arguments,
        };

        let json_bytes = serde_json::to_vec(&req)?;
        if self.tx_outbound.send(json_bytes).await.is_err() {
            self.pending.lock().remove(&seq);
            return Err(DapError::NotRunning);
        }

        rx.await.map_err(|_| DapError::ChannelClosed)?
    }

    // --- Core DAP Specification API Methods ---

    pub async fn initialize(
        &self,
        args: InitializeRequestArguments,
    ) -> Result<Capabilities, DapError> {
        let mut args_val = serde_json::to_value(args)?;
        if let Some(map) = args_val.as_object_mut() {
            map.entry("supportsRunInTerminalRequest")
                .or_insert(Value::Bool(true));
            map.entry("supportsStartDebuggingRequest")
                .or_insert(Value::Bool(true));
            map.entry("supportsMemoryReferences")
                .or_insert(Value::Bool(true));
            map.entry("supportsProgressReporting")
                .or_insert(Value::Bool(true));
            map.entry("supportsInvalidatedEvent")
                .or_insert(Value::Bool(true));
            map.entry("supportsVariablePaging")
                .or_insert(Value::Bool(true));
        }
        let resp = self.send_request("initialize", Some(args_val)).await?;
        let caps: Capabilities = serde_json::from_value(resp)?;
        *self.capabilities.lock() = Some(caps.clone());
        Ok(caps)
    }

    pub async fn launch(&self, config: Value) -> Result<(), DapError> {
        self.send_request("launch", Some(config)).await?;
        Ok(())
    }

    pub async fn attach(&self, config: Value) -> Result<(), DapError> {
        self.send_request("attach", Some(config)).await?;
        Ok(())
    }

    pub async fn configuration_done(&self) -> Result<(), DapError> {
        self.send_request("configurationDone", None).await?;
        Ok(())
    }

    pub async fn set_breakpoints(
        &self,
        source_path: &str,
        breakpoints: &[SourceBreakpoint],
    ) -> Result<Vec<Breakpoint>, DapError> {
        let args = SetBreakpointsArguments {
            source: Source {
                name: PathBuf::from(source_path)
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string()),
                path: Some(source_path.to_string()),
                source_reference: None,
            },
            breakpoints: breakpoints.to_vec(),
        };
        let resp = self
            .send_request("setBreakpoints", Some(serde_json::to_value(args)?))
            .await?;
        let body: SetBreakpointsResponseBody = serde_json::from_value(resp)?;
        Ok(body.breakpoints)
    }

    pub async fn set_function_breakpoints(
        &self,
        breakpoints: &[FunctionBreakpoint],
    ) -> Result<Vec<Breakpoint>, DapError> {
        let args = SetFunctionBreakpointsArguments {
            breakpoints: breakpoints.to_vec(),
        };
        let resp = self
            .send_request(
                "setFunctionBreakpoints",
                Some(serde_json::to_value(args)?),
            )
            .await?;
        let body: SetFunctionBreakpointsResponseBody = serde_json::from_value(resp)?;
        Ok(body.breakpoints)
    }

    pub async fn set_exception_breakpoints(
        &self,
        filters: &[String],
        filter_options: Option<Vec<ExceptionFilterOptions>>,
        exception_options: Option<Vec<ExceptionOptions>>,
    ) -> Result<Vec<Breakpoint>, DapError> {
        let args = SetExceptionBreakpointsArguments {
            filters: filters.to_vec(),
            filter_options,
            exception_options,
        };
        let resp = self
            .send_request(
                "setExceptionBreakpoints",
                Some(serde_json::to_value(args)?),
            )
            .await?;
        if resp.is_null() {
            return Ok(Vec::new());
        }
        let body: SetExceptionBreakpointsResponseBody = serde_json::from_value(resp)?;
        Ok(body.breakpoints.unwrap_or_default())
    }

    pub async fn data_breakpoint_info(
        &self,
        args: DataBreakpointInfoArguments,
    ) -> Result<DataBreakpointInfoResponseBody, DapError> {
        let resp = self
            .send_request("dataBreakpointInfo", Some(serde_json::to_value(args)?))
            .await?;
        Ok(serde_json::from_value(resp)?)
    }

    pub async fn set_data_breakpoints(
        &self,
        breakpoints: &[DataBreakpoint],
    ) -> Result<Vec<Breakpoint>, DapError> {
        let args = SetDataBreakpointsArguments {
            breakpoints: breakpoints.to_vec(),
        };
        let resp = self
            .send_request("setDataBreakpoints", Some(serde_json::to_value(args)?))
            .await?;
        let body: SetDataBreakpointsResponseBody = serde_json::from_value(resp)?;
        Ok(body.breakpoints)
    }

    pub async fn threads(&self) -> Result<Vec<Thread>, DapError> {
        let resp = self.send_request("threads", None).await?;
        let body: ThreadsResponseBody = serde_json::from_value(resp)?;
        Ok(body.threads)
    }

    pub async fn stack_trace(&self, thread_id: i64) -> Result<Vec<StackFrame>, DapError> {
        let resp = self
            .send_request("stackTrace", Some(json!({ "threadId": thread_id })))
            .await?;
        let body: StackTraceResponseBody = serde_json::from_value(resp)?;
        Ok(body.stack_frames)
    }

    pub async fn scopes(&self, frame_id: u32) -> Result<Vec<Scope>, DapError> {
        let resp = self
            .send_request("scopes", Some(json!({ "frameId": frame_id })))
            .await?;
        let body: ScopesResponseBody = serde_json::from_value(resp)?;
        Ok(body.scopes)
    }

    pub async fn variables(&self, variables_reference: u32) -> Result<Vec<Variable>, DapError> {
        let resp = self
            .send_request(
                "variables",
                Some(json!({ "variablesReference": variables_reference })),
            )
            .await?;
        let body: VariablesResponseBody = serde_json::from_value(resp)?;
        Ok(body.variables)
    }

    pub async fn set_variable(
        &self,
        variables_reference: u32,
        name: &str,
        value: &str,
    ) -> Result<SetVariableResponseBody, DapError> {
        let args = SetVariableArguments {
            variables_reference,
            name: name.to_string(),
            value: value.to_string(),
        };
        let resp = self
            .send_request("setVariable", Some(serde_json::to_value(args)?))
            .await?;
        Ok(serde_json::from_value(resp)?)
    }

    pub async fn set_expression(
        &self,
        expression: &str,
        value: &str,
        frame_id: Option<u32>,
    ) -> Result<SetExpressionResponseBody, DapError> {
        let args = SetExpressionArguments {
            expression: expression.to_string(),
            value: value.to_string(),
            frame_id,
        };
        let resp = self
            .send_request("setExpression", Some(serde_json::to_value(args)?))
            .await?;
        Ok(serde_json::from_value(resp)?)
    }

    pub async fn loaded_sources(&self) -> Result<Vec<Source>, DapError> {
        let resp = self.send_request("loadedSources", None).await?;
        if resp.is_null() {
            return Ok(Vec::new());
        }
        let body: LoadedSourcesResponseBody = serde_json::from_value(resp)?;
        Ok(body.sources)
    }

    pub async fn exception_info(
        &self,
        thread_id: i64,
    ) -> Result<ExceptionInfoResponseBody, DapError> {
        let resp = self
            .send_request("exceptionInfo", Some(json!({ "threadId": thread_id })))
            .await?;
        Ok(serde_json::from_value(resp)?)
    }

    pub async fn completions(
        &self,
        text: &str,
        column: u32,
        frame_id: Option<u32>,
        line: Option<u32>,
    ) -> Result<Vec<DapCompletionItem>, DapError> {
        let args = CompletionsArguments {
            frame_id,
            text: text.to_string(),
            column,
            line,
        };
        let resp = self
            .send_request("completions", Some(serde_json::to_value(args)?))
            .await?;
        if resp.is_null() {
            return Ok(Vec::new());
        }
        let body: CompletionsResponseBody = serde_json::from_value(resp)?;
        Ok(body.targets)
    }

    pub async fn restart_frame(&self, frame_id: u32) -> Result<(), DapError> {
        let args = RestartFrameArguments { frame_id };
        self.send_request("restartFrame", Some(serde_json::to_value(args)?))
            .await?;
        Ok(())
    }

    pub async fn disassemble(
        &self,
        args: DisassembleArguments,
    ) -> Result<Vec<DisassembledInstruction>, DapError> {
        let resp = self
            .send_request("disassemble", Some(serde_json::to_value(args)?))
            .await?;
        if resp.is_null() {
            return Ok(Vec::new());
        }
        let body: DisassembleResponseBody = serde_json::from_value(resp)?;
        Ok(body.instructions)
    }

    pub async fn read_memory(
        &self,
        memory_reference: &str,
        offset: Option<i64>,
        count: u32,
    ) -> Result<ReadMemoryResponseBody, DapError> {
        let args = ReadMemoryArguments {
            memory_reference: memory_reference.to_string(),
            offset,
            count,
        };
        let resp = self
            .send_request("readMemory", Some(serde_json::to_value(args)?))
            .await?;
        Ok(serde_json::from_value(resp)?)
    }

    pub async fn write_memory(
        &self,
        memory_reference: &str,
        offset: Option<i64>,
        data: &str,
        allow_partial: Option<bool>,
    ) -> Result<WriteMemoryResponseBody, DapError> {
        let args = WriteMemoryArguments {
            memory_reference: memory_reference.to_string(),
            offset,
            allow_partial,
            data: data.to_string(),
        };
        let resp = self
            .send_request("writeMemory", Some(serde_json::to_value(args)?))
            .await?;
        if resp.is_null() {
            return Ok(WriteMemoryResponseBody::default());
        }
        Ok(serde_json::from_value(resp)?)
    }

    pub async fn goto_targets(
        &self,
        source: Source,
        line: u32,
        column: Option<u32>,
    ) -> Result<Vec<GotoTarget>, DapError> {
        let args = GotoTargetsArguments {
            source,
            line,
            column,
        };
        let resp = self
            .send_request("gotoTargets", Some(serde_json::to_value(args)?))
            .await?;
        if resp.is_null() {
            return Ok(Vec::new());
        }
        let body: GotoTargetsResponseBody = serde_json::from_value(resp)?;
        Ok(body.targets)
    }

    pub async fn goto(&self, thread_id: i64, target_id: i64) -> Result<(), DapError> {
        let args = GotoArguments {
            thread_id,
            target_id,
        };
        self.send_request("goto", Some(serde_json::to_value(args)?))
            .await?;
        Ok(())
    }

    pub async fn step_in_targets(&self, frame_id: u32) -> Result<Vec<StepInTarget>, DapError> {
        let args = StepInTargetsArguments { frame_id };
        let resp = self
            .send_request("stepInTargets", Some(serde_json::to_value(args)?))
            .await?;
        if resp.is_null() {
            return Ok(Vec::new());
        }
        let body: StepInTargetsResponseBody = serde_json::from_value(resp)?;
        Ok(body.targets)
    }

    pub async fn modules(
        &self,
        start_module: Option<u32>,
        module_count: Option<u32>,
    ) -> Result<ModulesResponseBody, DapError> {
        let args = ModulesArguments {
            start_module,
            module_count,
        };
        let resp = self
            .send_request("modules", Some(serde_json::to_value(args)?))
            .await?;
        if resp.is_null() {
            return Ok(ModulesResponseBody::default());
        }
        Ok(serde_json::from_value(resp)?)
    }

    pub async fn source(&self, source: Source) -> Result<SourceResponseBody, DapError> {
        let mut args = json!({ "source": source });
        if let Some(sr) = source.source_reference {
            args["sourceReference"] = json!(sr);
        }
        let resp = self.send_request("source", Some(args)).await?;
        Ok(serde_json::from_value(resp)?)
    }

    pub async fn pause(&self, thread_id: i64) -> Result<(), DapError> {
        self.send_request("pause", Some(json!({ "threadId": thread_id })))
            .await?;
        Ok(())
    }

    pub async fn continue_execution(&self, thread_id: i64) -> Result<(), DapError> {
        self.send_request("continue", Some(json!({ "threadId": thread_id })))
            .await?;
        Ok(())
    }

    pub async fn reverse_continue(&self, thread_id: i64) -> Result<(), DapError> {
        self.send_request("reverseContinue", Some(json!({ "threadId": thread_id })))
            .await?;
        Ok(())
    }

    pub async fn next(&self, thread_id: i64) -> Result<(), DapError> {
        self.send_request("next", Some(json!({ "threadId": thread_id })))
            .await?;
        Ok(())
    }

    pub async fn step_back(&self, thread_id: i64) -> Result<(), DapError> {
        self.send_request("stepBack", Some(json!({ "threadId": thread_id })))
            .await?;
        Ok(())
    }

    pub async fn step_in(&self, thread_id: i64) -> Result<(), DapError> {
        self.send_request("stepIn", Some(json!({ "threadId": thread_id })))
            .await?;
        Ok(())
    }

    pub async fn step_out(&self, thread_id: i64) -> Result<(), DapError> {
        self.send_request("stepOut", Some(json!({ "threadId": thread_id })))
            .await?;
        Ok(())
    }

    pub async fn restart(&self) -> Result<(), DapError> {
        self.send_request("restart", None).await?;
        Ok(())
    }

    pub async fn terminate(&self, restart: Option<bool>) -> Result<(), DapError> {
        let args = TerminateArguments { restart };
        self.send_request("terminate", Some(serde_json::to_value(args)?))
            .await?;
        Ok(())
    }

    pub async fn disconnect(&self, restart: bool) -> Result<(), DapError> {
        let _ = self
            .send_request("disconnect", Some(json!({ "restart": restart })))
            .await;
        self.is_running.store(false, Ordering::SeqCst);
        Ok(())
    }

    pub async fn evaluate(
        &self,
        expression: &str,
        frame_id: Option<u32>,
    ) -> Result<EvaluateResponseBody, DapError> {
        self.evaluate_with_context(expression, frame_id, None).await
    }

    pub async fn evaluate_with_context(
        &self,
        expression: &str,
        frame_id: Option<u32>,
        context: Option<&str>,
    ) -> Result<EvaluateResponseBody, DapError> {
        let mut args = json!({
            "expression": expression,
        });
        if let Some(fid) = frame_id {
            args["frameId"] = json!(fid);
        }
        if let Some(ctx) = context {
            args["context"] = json!(ctx);
        }
        let resp = self.send_request("evaluate", Some(args)).await?;
        let body: EvaluateResponseBody = serde_json::from_value(resp)?;
        Ok(body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::duplex;

    #[tokio::test]
    async fn test_dap_client_lifecycle_and_mock_adapter() {
        let (client_io, server_io) = duplex(4096);
        let (c_reader, c_writer) = tokio::io::split(client_io);
        let client = DapClient::from_io(c_reader, c_writer);

        // Mock DAP adapter server task
        tokio::spawn(async move {
            let (mut s_reader, mut s_writer) = tokio::io::split(server_io);
            let mut buf = Vec::new();

            while let Ok(Some(bytes)) = read_framed_message(&mut s_reader, &mut buf).await {
                let msg: DapMessage = serde_json::from_slice(&bytes).unwrap();
                if let DapMessage::Request { seq, command, .. } = msg {
                    match command.as_str() {
                        "initialize" => {
                            let resp = DapMessage::Response {
                                seq: 100,
                                request_seq: seq,
                                success: true,
                                command,
                                message: None,
                                body: Some(json!({
                                    "supportsConfigurationDoneRequest": true
                                })),
                            };
                            let _ = write_framed_message(&mut s_writer, &serde_json::to_vec(&resp).unwrap()).await;
                        }
                        "threads" => {
                            let resp = DapMessage::Response {
                                seq: 101,
                                request_seq: seq,
                                success: true,
                                command,
                                message: None,
                                body: Some(json!({
                                    "threads": [
                                        { "id": 1, "name": "main thread" }
                                    ]
                                })),
                            };
                            let _ = write_framed_message(&mut s_writer, &serde_json::to_vec(&resp).unwrap()).await;
                        }
                        "stackTrace" => {
                            let resp = DapMessage::Response {
                                seq: 102,
                                request_seq: seq,
                                success: true,
                                command,
                                message: None,
                                body: Some(json!({
                                    "stackFrames": [
                                        { "id": 10, "name": "main()", "line": 42, "column": 5 }
                                    ]
                                })),
                            };
                            let _ = write_framed_message(&mut s_writer, &serde_json::to_vec(&resp).unwrap()).await;
                        }
                        "next" => {
                            let resp = DapMessage::Response {
                                seq: 103,
                                request_seq: seq,
                                success: true,
                                command,
                                message: None,
                                body: None,
                            };
                            let _ = write_framed_message(&mut s_writer, &serde_json::to_vec(&resp).unwrap()).await;
                        }
                        "disconnect" => {
                            let resp = DapMessage::Response {
                                seq: 104,
                                request_seq: seq,
                                success: true,
                                command,
                                message: None,
                                body: None,
                            };
                            let _ = write_framed_message(&mut s_writer, &serde_json::to_vec(&resp).unwrap()).await;
                            break;
                        }
                        _ => {}
                    }
                }
            }
        });

        // 1. Initialize
        let caps = client
            .initialize(InitializeRequestArguments {
                adapter_id: "mock_dap".to_string(),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(caps.supports_configuration_done_request, Some(true));

        // 2. Query threads
        let threads = client.threads().await.unwrap();
        assert_eq!(threads.len(), 1);
        assert_eq!(threads[0].name, "main thread");

        // 3. Query stack trace
        let frames = client.stack_trace(1).await.unwrap();
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].name, "main()");
        assert_eq!(frames[0].line, 42);

        // 4. Step over (next)
        assert!(client.next(1).await.is_ok());

        // 5. Disconnect
        assert!(client.disconnect(false).await.is_ok());
    }
}
