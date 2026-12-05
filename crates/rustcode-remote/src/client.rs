//! Client side of the remote tunnel: handshake, remote filesystem, exec,
//! processes, PTY terminals, and remote extension host / LSP / DAP wiring.

use crate::mux::{ChannelReader, ChannelWriter, Mux, MuxRole};
use crate::protocol::{
    ExecOutput, RemoteDirEntry, RemoteError, RemoteExtensionInfo, RemoteFileChange, RemoteFileStat,
    ServerInfo, PROTOCOL_VERSION,
};
use crate::transport::OpenedTransport;
use parking_lot::Mutex;
use rustcode_terminal::{PtyBackend, TerminalSignal};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::watch;

/// How long the client waits for `server.hello`.
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);

/// Upper bound when draining transport stderr after a failed handshake.
const STDERR_DRAIN_TIMEOUT: Duration = Duration::from_secs(2);

type WatchListener = Arc<dyn Fn(&[RemoteFileChange]) + Send + Sync>;

/// Exit state of a remote process / PTY: `None` while running, `Some(code)` once exited
/// (`code` is `None` when terminated by a signal).
pub type ExitState = Option<Option<i32>>;

#[derive(Default)]
struct ClientState {
    exits: Mutex<HashMap<u32, watch::Sender<ExitState>>>,
    watchers: Mutex<HashMap<u64, WatchListener>>,
}

impl ClientState {
    fn register_exit(&self, channel: u32) -> watch::Receiver<ExitState> {
        let (tx, rx) = watch::channel(None);
        self.exits.lock().insert(channel, tx);
        rx
    }

    fn handle_notification(&self, method: &str, params: &Value) {
        match method {
            "process.exit" | "pty.exit" => {
                let Some(ch) = params.get("channel").and_then(Value::as_u64) else {
                    return;
                };
                let code = params.get("code").and_then(Value::as_i64).map(|c| c as i32);
                if let Some(tx) = self.exits.lock().remove(&(ch as u32)) {
                    let _ = tx.send(Some(code));
                }
            }
            "fs.didChange" => {
                let Some(id) = params.get("id").and_then(Value::as_u64) else {
                    return;
                };
                let changes: Vec<RemoteFileChange> = params
                    .get("changes")
                    .and_then(|v| serde_json::from_value(v.clone()).ok())
                    .unwrap_or_default();
                let listener = self.watchers.lock().get(&id).cloned();
                if let Some(listener) = listener {
                    listener(&changes);
                }
            }
            _ => {}
        }
    }
}

/// A connected remote session.
pub struct RemoteClient {
    mux: Mux,
    info: ServerInfo,
    state: Arc<ClientState>,
    next_watch_id: AtomicU64,
    transport: Mutex<Option<OpenedTransport>>,
}

impl std::fmt::Debug for RemoteClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoteClient")
            .field("info", &self.info)
            .field("mux", &self.mux)
            .finish()
    }
}

impl RemoteClient {
    /// Handshake over arbitrary streams (e.g. `tokio::io::duplex` or a TCP stream).
    pub async fn connect_io<R, W>(
        reader: R,
        writer: W,
        connection_token: Option<&str>,
    ) -> Result<Self, RemoteError>
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let mux = Mux::start(reader, writer, MuxRole::Client, None);
        let state = Arc::new(ClientState::default());
        let listener_state = Arc::clone(&state);
        mux.on_notification(move |method, params| listener_state.handle_notification(method, params));
        let reply = mux
            .request_with_timeout(
                "server.hello",
                json!({
                    "protocolVersion": PROTOCOL_VERSION,
                    "connectionToken": connection_token,
                    "client": "rustcode",
                }),
                None,
                HANDSHAKE_TIMEOUT,
            )
            .await;
        let reply = match reply {
            Ok(r) => r,
            Err(err) => {
                mux.shutdown();
                return Err(err);
            }
        };
        let info: ServerInfo = serde_json::from_value(reply.result)
            .map_err(|e| RemoteError::new(RemoteError::PROTOCOL, format!("bad hello reply: {e}")))?;
        Ok(Self {
            mux,
            info,
            state,
            next_watch_id: AtomicU64::new(1),
            transport: Mutex::new(None),
        })
    }

    /// Handshake over an opened transport (SSH / docker exec / local process / TCP),
    /// keeping the transport's child process alive for the lifetime of the client.
    pub async fn connect_transport(mut transport: OpenedTransport) -> Result<Self, RemoteError> {
        let (reader, writer) = transport
            .take_streams()
            .ok_or_else(|| RemoteError::internal("transport streams already taken"))?;
        let token = transport.connection_token.clone();
        match Self::connect_io(reader, writer, token.as_deref()).await {
            Ok(client) => {
                *client.transport.lock() = Some(transport);
                Ok(client)
            }
            Err(mut err) => {
                let diagnostics = transport.drain_stderr_tail(STDERR_DRAIN_TIMEOUT).await;
                if !diagnostics.is_empty() {
                    err.message = format!("{} (transport stderr: {})", err.message, diagnostics.join(" | "));
                }
                Err(err)
            }
        }
    }

    pub fn info(&self) -> &ServerInfo {
        &self.info
    }

    pub fn mux(&self) -> &Mux {
        &self.mux
    }

    pub fn is_connected(&self) -> bool {
        !self.mux.is_closed()
    }

    /// Diagnostic stderr captured from the transport process (ssh / docker), if any.
    pub fn transport_stderr(&self) -> Vec<String> {
        self.transport
            .lock()
            .as_ref()
            .map(|t| t.stderr_tail())
            .unwrap_or_default()
    }

    pub async fn ping(&self) -> Result<Duration, RemoteError> {
        let started = std::time::Instant::now();
        self.mux.request("server.ping", Value::Null).await?;
        Ok(started.elapsed())
    }

    /// Ports listening on the remote host (Linux, macOS, Windows).
    pub async fn listening_ports(&self) -> Result<Vec<u16>, RemoteError> {
        let result = self.mux.request("tcp.listening", Value::Null).await?;
        serde_json::from_value(result.get("ports").cloned().unwrap_or(Value::Null))
            .map_err(|e| RemoteError::internal(e.to_string()))
    }

    /// Install a `.vsix` package on the remote `rustcode-server`.
    pub async fn install_extension(
        &self,
        vsix_bytes: Vec<u8>,
        force: bool,
        expected_sha256: Option<&str>,
    ) -> Result<RemoteExtensionInfo, RemoteError> {
        let reply = self
            .mux
            .request_full(
                crate::extensions::METHOD_INSTALL_EXTENSION,
                json!({
                    "force": force,
                    "expectedSha256": expected_sha256,
                }),
                Some(vsix_bytes),
            )
            .await?;
        serde_json::from_value(reply.result)
            .map_err(|e| RemoteError::new(RemoteError::PROTOCOL, e.to_string()))
    }

    /// Read a local `.vsix` file and install it on the remote `rustcode-server`.
    pub async fn install_extension_file(
        &self,
        vsix_path: &std::path::Path,
        force: bool,
        expected_sha256: Option<&str>,
    ) -> Result<RemoteExtensionInfo, RemoteError> {
        let bytes = tokio::fs::read(vsix_path)
            .await
            .map_err(|e| RemoteError::from_io(&e, "read local VSIX file"))?;
        self.install_extension(bytes, force, expected_sha256).await
    }

    /// Uninstall an extension (`<publisher>.<name>`) from the remote `rustcode-server`.
    pub async fn uninstall_extension(&self, extension_id: &str) -> Result<Vec<String>, RemoteError> {
        let result = self
            .mux
            .request(
                crate::extensions::METHOD_UNINSTALL_EXTENSION,
                json!({ "id": extension_id }),
            )
            .await?;
        serde_json::from_value(result.get("removed").cloned().unwrap_or(Value::Null))
            .map_err(|e| RemoteError::new(RemoteError::PROTOCOL, e.to_string()))
    }

    /// List extensions currently installed on the remote `rustcode-server`.
    pub async fn list_extensions(&self) -> Result<Vec<RemoteExtensionInfo>, RemoteError> {
        let result = self
            .mux
            .request(crate::extensions::METHOD_LIST_EXTENSIONS, Value::Null)
            .await?;
        serde_json::from_value(result.get("extensions").cloned().unwrap_or(Value::Null))
            .map_err(|e| RemoteError::new(RemoteError::PROTOCOL, e.to_string()))
    }

    /// Ask the server to exit, then close the tunnel.
    pub async fn shutdown(&self) {
        let _ = self
            .mux
            .request_with_timeout("server.shutdown", Value::Null, None, Duration::from_secs(2))
            .await;
        self.mux.shutdown();
        if let Some(mut transport) = self.transport.lock().take() {
            transport.kill();
        }
    }

    pub fn fs(&self) -> RemoteFileSystem {
        RemoteFileSystem {
            mux: self.mux.clone(),
            state: Arc::clone(&self.state),
            next_watch_id: Arc::new(AtomicU64::new(
                self.next_watch_id.fetch_add(1 << 32, Ordering::Relaxed),
            )),
        }
    }

    /// Run a command to completion on the remote host.
    pub async fn exec(
        &self,
        command: &str,
        args: &[&str],
        cwd: Option<&str>,
        stdin: Option<Vec<u8>>,
    ) -> Result<ExecOutput, RemoteError> {
        let result = self
            .mux
            .request_full(
                "process.exec",
                json!({"command": command, "args": args, "cwd": cwd}),
                stdin,
            )
            .await?;
        serde_json::from_value(result.result)
            .map_err(|e| RemoteError::new(RemoteError::PROTOCOL, e.to_string()))
    }

    /// Spawn a remote process whose stdio is piped through tunnel channels.
    pub async fn spawn_process(&self, command: RemoteCommand) -> Result<RemoteChild, RemoteError> {
        self.spawn_inner("process.spawn", command.to_params(), command.capture_stderr)
            .await
    }

    /// Spawn the Node.js extension host on the remote host (server resolves node + entry).
    pub async fn spawn_ext_host(&self, options: RemoteExtHostOptions) -> Result<RemoteChild, RemoteError> {
        let params = json!({
            "nodeBinary": options.node_binary,
            "entry": options.entry_script,
            "args": options.args,
            "cwd": options.cwd,
            "env": options.env,
            "wireFormat": match options.wire_format {
                rustcode_ext_host::rpc::RpcWireFormat::NewlineJson => "newline-json",
                _ => "content-length",
            },
        });
        self.spawn_inner("extHost.spawn", params, true).await
    }

    async fn spawn_inner(
        &self,
        method: &str,
        mut params: Value,
        capture_stderr: bool,
    ) -> Result<RemoteChild, RemoteError> {
        let (channel, stdout) = self.mux.open_channel();
        let stderr = if capture_stderr {
            Some(self.mux.open_channel())
        } else {
            None
        };
        let exit_rx = self.state.register_exit(channel);
        if let Value::Object(map) = &mut params {
            map.insert("channel".into(), json!(channel));
            if let Some((err_ch, _)) = &stderr {
                map.insert("stderrChannel".into(), json!(err_ch));
            }
        }
        match self.mux.request(method, params).await {
            Ok(result) => Ok(RemoteChild {
                channel,
                pid: result.get("pid").and_then(Value::as_u64).map(|p| p as u32),
                stdin: Some(self.mux.channel_writer(channel)),
                stdout: Some(stdout),
                stderr: stderr.map(|(_, r)| r),
                exit_rx,
                mux: self.mux.clone(),
                info: result,
            }),
            Err(err) => {
                self.state.exits.lock().remove(&channel);
                self.mux.close_channel(channel);
                if let Some((err_ch, _)) = stderr {
                    self.mux.close_channel(err_ch);
                }
                Err(err)
            }
        }
    }

    /// Spawn an interactive PTY (shell) on the remote host.
    pub async fn spawn_pty(&self, options: RemotePtyOptions) -> Result<RemotePty, RemoteError> {
        let (channel, mut reader) = self.mux.open_channel();
        let exit_rx = self.state.register_exit(channel);
        let result = self
            .mux
            .request(
                "pty.spawn",
                json!({
                    "channel": channel,
                    "program": options.program,
                    "args": options.args,
                    "cwd": options.cwd,
                    "env": options.env,
                    "rows": options.rows,
                    "cols": options.cols,
                }),
            )
            .await;
        if let Err(err) = result {
            self.state.exits.lock().remove(&channel);
            self.mux.close_channel(channel);
            return Err(err);
        }
        let output = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&output);
        tokio::spawn(async move {
            while let Some(chunk) = reader.read_chunk().await {
                sink.lock().extend_from_slice(&chunk);
            }
        });
        Ok(RemotePty {
            channel,
            mux: self.mux.clone(),
            output,
            exit_rx,
            rows: options.rows,
            cols: options.cols,
        })
    }

    /// Start a language server on the remote host and connect an [`LspClient`] to it.
    pub async fn spawn_lsp_client(
        &self,
        command: RemoteCommand,
    ) -> Result<(rustcode_protocols::lsp::client::LspClient, RemoteChild), RemoteError> {
        let mut child = self.spawn_process(command).await?;
        let (reader, writer) = child.take_stdio()?;
        let client = rustcode_protocols::lsp::client::LspClient::from_io(reader, writer);
        Ok((client, child))
    }

    /// Start a debug adapter on the remote host and connect a [`DapClient`] to it.
    pub async fn spawn_dap_client(
        &self,
        command: RemoteCommand,
    ) -> Result<(rustcode_protocols::dap::client::DapClient, RemoteChild), RemoteError> {
        let mut child = self.spawn_process(command).await?;
        let (reader, writer) = child.take_stdio()?;
        let client = rustcode_protocols::dap::client::DapClient::from_io(reader, writer);
        Ok((client, child))
    }

    /// Start the extension host on the remote host and wire it to a local
    /// [`LanguageFeatureBridge`](rustcode_ext_host::provider::LanguageFeatureBridge).
    pub async fn spawn_node_ext_host(
        &self,
        bridge: Arc<rustcode_ext_host::provider::LanguageFeatureBridge>,
        options: RemoteExtHostOptions,
    ) -> Result<(rustcode_ext_host::rpc::NodeExtHostProcess, RemoteChild), RemoteError> {
        let format = options.wire_format;
        let mut child = self.spawn_ext_host(options).await?;
        let (reader, writer) = child.take_stdio()?;
        let process = rustcode_ext_host::rpc::NodeExtHostProcess::from_io(bridge, reader, writer, format);
        Ok((process, child))
    }
}

/// Command spec for [`RemoteClient::spawn_process`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RemoteCommand {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: Option<String>,
    pub env: BTreeMap<String, String>,
    pub capture_stderr: bool,
}

impl RemoteCommand {
    pub fn new(program: impl Into<String>) -> Self {
        Self {
            program: program.into(),
            ..Default::default()
        }
    }

    pub fn arg(mut self, arg: impl Into<String>) -> Self {
        self.args.push(arg.into());
        self
    }

    pub fn args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.args.extend(args.into_iter().map(Into::into));
        self
    }

    pub fn cwd(mut self, cwd: impl Into<String>) -> Self {
        self.cwd = Some(cwd.into());
        self
    }

    pub fn env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.insert(key.into(), value.into());
        self
    }

    pub fn capture_stderr(mut self, capture: bool) -> Self {
        self.capture_stderr = capture;
        self
    }

    fn to_params(&self) -> Value {
        json!({
            "command": self.program,
            "args": self.args,
            "cwd": self.cwd,
            "env": self.env,
        })
    }
}

/// Options for the remote extension host.
#[derive(Debug, Clone, Default)]
pub struct RemoteExtHostOptions {
    pub node_binary: Option<String>,
    pub entry_script: Option<String>,
    pub args: Vec<String>,
    pub cwd: Option<String>,
    pub env: BTreeMap<String, String>,
    pub wire_format: rustcode_ext_host::rpc::RpcWireFormat,
}

/// Options for a remote PTY.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemotePtyOptions {
    /// Empty = the remote user's default shell.
    pub program: String,
    pub args: Vec<String>,
    pub cwd: Option<String>,
    pub env: BTreeMap<String, String>,
    pub rows: u16,
    pub cols: u16,
}

impl Default for RemotePtyOptions {
    fn default() -> Self {
        Self {
            program: String::new(),
            args: Vec::new(),
            cwd: None,
            env: BTreeMap::new(),
            rows: 24,
            cols: 80,
        }
    }
}

/// A process running on the remote host.
#[derive(Debug)]
pub struct RemoteChild {
    channel: u32,
    pid: Option<u32>,
    pub stdin: Option<ChannelWriter>,
    pub stdout: Option<ChannelReader>,
    pub stderr: Option<ChannelReader>,
    exit_rx: watch::Receiver<ExitState>,
    mux: Mux,
    info: Value,
}

impl RemoteChild {
    pub fn channel(&self) -> u32 {
        self.channel
    }

    pub fn pid(&self) -> Option<u32> {
        self.pid
    }

    /// Extra spawn info returned by the server (e.g. resolved node/entry for the ext host).
    pub fn spawn_info(&self) -> &Value {
        &self.info
    }

    /// Take stdout + stdin as an `AsyncRead`/`AsyncWrite` pair.
    pub fn take_stdio(&mut self) -> Result<(ChannelReader, ChannelWriter), RemoteError> {
        match (self.stdout.take(), self.stdin.take()) {
            (Some(r), Some(w)) => Ok((r, w)),
            _ => Err(RemoteError::internal("remote process stdio already taken")),
        }
    }

    /// Exit state without waiting.
    pub fn try_wait(&self) -> ExitState {
        *self.exit_rx.borrow()
    }

    /// Wait for exit. Returns `Some(code)`; `None` if the process was killed by a signal
    /// or the tunnel closed before exit was reported.
    pub async fn wait(&mut self) -> Option<i32> {
        loop {
            if let Some(code) = *self.exit_rx.borrow() {
                return code;
            }
            if self.exit_rx.changed().await.is_err() {
                return None;
            }
        }
    }

    pub fn kill(&self) -> Result<(), RemoteError> {
        self.mux.notify("process.kill", json!({"channel": self.channel}))
    }
}

/// Remote PTY implementing the same [`PtyBackend`] trait as local terminals,
/// so `TerminalSession`s can run unchanged against a remote shell.
#[derive(Debug)]
pub struct RemotePty {
    channel: u32,
    mux: Mux,
    output: Arc<Mutex<Vec<u8>>>,
    exit_rx: watch::Receiver<ExitState>,
    rows: u16,
    cols: u16,
}

impl RemotePty {
    pub fn channel(&self) -> u32 {
        self.channel
    }

    pub fn size(&self) -> (u16, u16) {
        (self.rows, self.cols)
    }

    /// Wait until the PTY has produced output containing `needle` (test/automation helper).
    pub async fn wait_for_output(&self, needle: &str, timeout: Duration) -> Result<String, String> {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            let text = String::from_utf8_lossy(&self.output.lock()).to_string();
            if text.contains(needle) {
                return Ok(text);
            }
            if std::time::Instant::now() > deadline {
                return Err(text);
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}

impl PtyBackend for RemotePty {
    fn write_input(&mut self, data: &[u8]) -> Result<(), String> {
        if !self.is_alive() {
            return Err("remote PTY has exited".to_string());
        }
        self.mux
            .send_data(self.channel, data)
            .map_err(|e| e.to_string())
    }

    fn read_output(&mut self) -> Vec<u8> {
        std::mem::take(&mut *self.output.lock())
    }

    fn resize(&mut self, rows: u16, cols: u16) -> Result<(), String> {
        self.rows = rows.max(1);
        self.cols = cols.max(1);
        self.mux
            .notify(
                "pty.resize",
                json!({"channel": self.channel, "rows": self.rows, "cols": self.cols}),
            )
            .map_err(|e| e.to_string())
    }

    fn send_signal(&mut self, sig: TerminalSignal) -> Result<(), String> {
        let signal = match sig {
            TerminalSignal::Interrupt => "interrupt",
            TerminalSignal::Kill => "kill",
        };
        self.mux
            .notify("pty.signal", json!({"channel": self.channel, "signal": signal}))
            .map_err(|e| e.to_string())
    }

    fn try_wait(&mut self) -> Option<i32> {
        match *self.exit_rx.borrow() {
            Some(code) => Some(code.unwrap_or(-1)),
            None if self.mux.is_closed() => Some(-1),
            None => None,
        }
    }

    fn is_alive(&self) -> bool {
        self.exit_rx.borrow().is_none() && !self.mux.is_closed()
    }
}

/// Remote `FileSystemProvider` operations (mirrors `vscode.FileSystemProvider`).
#[derive(Clone)]
pub struct RemoteFileSystem {
    mux: Mux,
    state: Arc<ClientState>,
    next_watch_id: Arc<AtomicU64>,
}

impl std::fmt::Debug for RemoteFileSystem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoteFileSystem").finish()
    }
}

/// Handle for an active remote watch; dropping it does not unwatch (call [`RemoteFileSystem::unwatch`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RemoteWatchId(pub u64);

impl RemoteFileSystem {
    pub async fn stat(&self, path: &str) -> Result<RemoteFileStat, RemoteError> {
        let v = self.mux.request("fs.stat", json!({"path": path})).await?;
        serde_json::from_value(v).map_err(|e| RemoteError::new(RemoteError::PROTOCOL, e.to_string()))
    }

    pub async fn exists(&self, path: &str) -> Result<bool, RemoteError> {
        match self.stat(path).await {
            Ok(_) => Ok(true),
            Err(e) if e.is_not_found() => Ok(false),
            Err(e) => Err(e),
        }
    }

    pub async fn read_file(&self, path: &str) -> Result<Vec<u8>, RemoteError> {
        let reply = self
            .mux
            .request_full("fs.readFile", json!({"path": path}), None)
            .await?;
        Ok(reply.bytes.unwrap_or_default())
    }

    pub async fn read_to_string(&self, path: &str) -> Result<String, RemoteError> {
        let bytes = self.read_file(path).await?;
        String::from_utf8(bytes).map_err(|e| {
            RemoteError::new(RemoteError::INTERNAL, format!("{path} is not valid UTF-8: {e}"))
        })
    }

    pub async fn write_file(
        &self,
        path: &str,
        contents: &[u8],
        create: bool,
        overwrite: bool,
    ) -> Result<(), RemoteError> {
        self.mux
            .request_full(
                "fs.writeFile",
                json!({"path": path, "create": create, "overwrite": overwrite}),
                Some(contents.to_vec()),
            )
            .await
            .map(|_| ())
    }

    pub async fn read_dir(&self, path: &str) -> Result<Vec<RemoteDirEntry>, RemoteError> {
        let v = self.mux.request("fs.readDir", json!({"path": path})).await?;
        serde_json::from_value(v).map_err(|e| RemoteError::new(RemoteError::PROTOCOL, e.to_string()))
    }

    pub async fn create_dir(&self, path: &str) -> Result<(), RemoteError> {
        self.mux
            .request("fs.mkdir", json!({"path": path, "recursive": true}))
            .await
            .map(|_| ())
    }

    pub async fn delete(&self, path: &str, recursive: bool) -> Result<(), RemoteError> {
        self.mux
            .request("fs.delete", json!({"path": path, "recursive": recursive}))
            .await
            .map(|_| ())
    }

    pub async fn rename(&self, from: &str, to: &str, overwrite: bool) -> Result<(), RemoteError> {
        self.mux
            .request("fs.rename", json!({"from": from, "to": to, "overwrite": overwrite}))
            .await
            .map(|_| ())
    }

    pub async fn copy(&self, from: &str, to: &str, overwrite: bool) -> Result<(), RemoteError> {
        self.mux
            .request("fs.copy", json!({"from": from, "to": to, "overwrite": overwrite}))
            .await
            .map(|_| ())
    }

    pub async fn realpath(&self, path: &str) -> Result<String, RemoteError> {
        let v = self.mux.request("fs.realpath", json!({"path": path})).await?;
        Ok(v.get("path").and_then(Value::as_str).unwrap_or(path).to_string())
    }

    /// Watch a remote path; `listener` receives batches of changes.
    pub async fn watch<F>(&self, path: &str, recursive: bool, listener: F) -> Result<RemoteWatchId, RemoteError>
    where
        F: Fn(&[RemoteFileChange]) + Send + Sync + 'static,
    {
        let id = self.next_watch_id.fetch_add(1, Ordering::Relaxed);
        self.state.watchers.lock().insert(id, Arc::new(listener));
        if let Err(err) = self
            .mux
            .request("fs.watch", json!({"id": id, "path": path, "recursive": recursive}))
            .await
        {
            self.state.watchers.lock().remove(&id);
            return Err(err);
        }
        Ok(RemoteWatchId(id))
    }

    pub async fn unwatch(&self, id: RemoteWatchId) -> Result<(), RemoteError> {
        self.state.watchers.lock().remove(&id.0);
        self.mux
            .request("fs.unwatch", json!({"id": id.0}))
            .await
            .map(|_| ())
    }
}
