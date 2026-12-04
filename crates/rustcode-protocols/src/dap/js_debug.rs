//! Open-source `js-debug` (`ms-vscode.js-debug` / `dapDebugServer.js`) resolver,
//! launcher, and built-in Node Inspector CDP <-> DAP bridge.
//!
//! Replaces bare `"node"` process spawning with real DAP debugging for:
//! `pwa-node`, `node`, `pwa-chrome`, `pwa-msedge`, `pwa-extensionHost`, and `node-terminal`.

use super::client::{DapClient, DapError};
use super::launch::LaunchConfiguration;
use super::types::*;
use crate::codec::{read_framed_message, write_framed_message};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot, Mutex};

// ============================================================================
// Supported JS/TS Debug Adapter Types & Resolver
// ============================================================================

/// Supported JavaScript / TypeScript / Browser debug adapter types.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum JsDebugAdapterKind {
    PwaNode,
    Node,
    PwaChrome,
    PwaMsEdge,
    PwaExtensionHost,
    NodeTerminal,
}

impl JsDebugAdapterKind {
    pub fn from_adapter_type(adapter_type: &str) -> Option<Self> {
        match adapter_type {
            "pwa-node" => Some(Self::PwaNode),
            "node" | "node2" => Some(Self::Node),
            "pwa-chrome" | "chrome" => Some(Self::PwaChrome),
            "pwa-msedge" | "msedge" => Some(Self::PwaMsEdge),
            "pwa-extensionHost" | "extensionHost" => Some(Self::PwaExtensionHost),
            "node-terminal" => Some(Self::NodeTerminal),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::PwaNode => "pwa-node",
            Self::Node => "node",
            Self::PwaChrome => "pwa-chrome",
            Self::PwaMsEdge => "pwa-msedge",
            Self::PwaExtensionHost => "pwa-extensionHost",
            Self::NodeTerminal => "node-terminal",
        }
    }

    pub fn is_browser(&self) -> bool {
        matches!(self, Self::PwaChrome | Self::PwaMsEdge)
    }

    pub fn is_js_debug_type(adapter_type: &str) -> bool {
        Self::from_adapter_type(adapter_type).is_some()
    }
}

/// Where an installed `ms-vscode.js-debug` server script was discovered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JsDebugServerSource {
    ExplicitPath,
    EnvOverride,
    Bundled,
    RustCodeExtensions,
    VsCodeExtensions,
    VsCodeInstall,
    WorkspaceNodeModules,
}

/// Resolved strategy for launching JS/TS debugging.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JsDebugResolution {
    /// Found real `ms-vscode.js-debug` (`dapDebugServer.js` / `vsDebugServer.js`).
    DapDebugServer {
        node_binary: PathBuf,
        server_script: PathBuf,
        source: JsDebugServerSource,
    },
    /// Built-in Rust DAP <-> Chrome DevTools Protocol bridge over `node --inspect-brk=0`.
    NodeInspectorBridge { node_binary: PathBuf },
}

/// Search options for locating `ms-vscode.js-debug` or Node runtime.
#[derive(Debug, Clone, Default)]
pub struct JsDebugSearchOptions {
    pub explicit_server_path: Option<PathBuf>,
    pub workspace_root: Option<PathBuf>,
    pub extension_dirs: Vec<PathBuf>,
    pub bundled_dirs: Vec<PathBuf>,
    pub node_binary: Option<PathBuf>,
    /// When `true`, forces the built-in Rust Node Inspector CDP <-> DAP bridge even if
    /// `dapDebugServer.js` is present on disk.
    pub prefer_builtin_bridge: bool,
}

const JS_DEBUG_RELATIVE_SCRIPTS: &[&str] = &[
    "src/dapDebugServer.js",
    "dist/src/dapDebugServer.js",
    "out/src/dapDebugServer.js",
    "src/vsDebugServer.js",
    "dist/src/vsDebugServer.js",
];

fn find_script_under_root(root: &Path) -> Option<PathBuf> {
    if root.is_file() {
        return Some(root.to_path_buf());
    }
    for rel in JS_DEBUG_RELATIVE_SCRIPTS {
        let candidate = root.join(rel);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn find_js_debug_in_extensions_dir(ext_dir: &Path) -> Option<PathBuf> {
    let entries = std::fs::read_dir(ext_dir).ok()?;
    let mut matching: Vec<PathBuf> = entries
        .filter_map(|e| e.ok().map(|de| de.path()))
        .filter(|p| {
            p.is_dir()
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| {
                        let lower = n.to_ascii_lowercase();
                        lower == "ms-vscode.js-debug"
                            || lower.starts_with("ms-vscode.js-debug-")
                            || lower == "js-debug"
                    })
        })
        .collect();
    // Pick highest version directory name first
    matching.sort();
    matching.reverse();
    for dir in matching {
        if let Some(script) = find_script_under_root(&dir) {
            return Some(script);
        }
    }
    None
}

fn user_home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
}

/// Locates the `node` executable on `PATH` or from explicit override.
pub fn find_node_binary(explicit: Option<&Path>) -> Option<PathBuf> {
    if let Some(p) = explicit {
        if p.is_file() {
            return Some(p.to_path_buf());
        }
    }
    let names: &[&str] = if cfg!(windows) {
        &["node.exe", "node.cmd", "node"]
    } else {
        &["node"]
    };
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            for name in names {
                let candidate = dir.join(name);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }
    None
}

/// Resolves the best available JS/TS debug adapter (`ms-vscode.js-debug` `dapDebugServer.js`
/// or the built-in Node Inspector CDP <-> DAP bridge).
pub fn resolve_js_debug_adapter(opts: &JsDebugSearchOptions) -> Result<JsDebugResolution, DapError> {
    let node_binary = find_node_binary(opts.node_binary.as_deref()).ok_or_else(|| {
        DapError::AdapterError {
            message: "Node.js runtime (`node`) not found in PATH for JS/TS debugging".to_string(),
        }
    })?;

    if opts.prefer_builtin_bridge {
        return Ok(JsDebugResolution::NodeInspectorBridge { node_binary });
    }

    // 1. Explicit path override
    if let Some(ref explicit) = opts.explicit_server_path {
        if let Some(script) = find_script_under_root(explicit) {
            return Ok(JsDebugResolution::DapDebugServer {
                node_binary,
                server_script: script,
                source: JsDebugServerSource::ExplicitPath,
            });
        }
    }

    // 2. Environment variable override
    if let Some(env_path) = std::env::var_os("RUSTCODE_JS_DEBUG_PATH") {
        let p = PathBuf::from(env_path);
        if let Some(script) = find_script_under_root(&p) {
            return Ok(JsDebugResolution::DapDebugServer {
                node_binary,
                server_script: script,
                source: JsDebugServerSource::EnvOverride,
            });
        }
    }

    // 3. Bundled adapter directories (explicit + relative to executable)
    let mut bundled = opts.bundled_dirs.clone();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(exe_dir) = exe.parent() {
            bundled.push(exe_dir.join("adapters").join("js-debug"));
            bundled.push(exe_dir.join("resources").join("js-debug"));
            bundled.push(exe_dir.join("extensions").join("ms-vscode.js-debug"));
        }
    }
    for dir in &bundled {
        if let Some(script) = find_script_under_root(dir) {
            return Ok(JsDebugResolution::DapDebugServer {
                node_binary,
                server_script: script,
                source: JsDebugServerSource::Bundled,
            });
        }
    }

    // 4. RustCode extension directories
    let mut rustcode_ext_dirs = opts.extension_dirs.clone();
    if let Some(home) = user_home_dir() {
        rustcode_ext_dirs.push(home.join(".rustcode").join("extensions"));
    }
    for dir in &rustcode_ext_dirs {
        if let Some(script) = find_js_debug_in_extensions_dir(dir) {
            return Ok(JsDebugResolution::DapDebugServer {
                node_binary,
                server_script: script,
                source: JsDebugServerSource::RustCodeExtensions,
            });
        }
    }

    // 5. VS Code user extension directories
    if let Some(home) = user_home_dir() {
        for sub in [
            ".vscode/extensions",
            ".vscode-insiders/extensions",
            ".vscode-oss/extensions",
        ] {
            let ext_dir = home.join(sub);
            if let Some(script) = find_js_debug_in_extensions_dir(&ext_dir) {
                return Ok(JsDebugResolution::DapDebugServer {
                    node_binary,
                    server_script: script,
                    source: JsDebugServerSource::VsCodeExtensions,
                });
            }
        }
    }

    // 6. Standard VS Code built-in extension installations
    let mut vscode_install_dirs: Vec<PathBuf> = Vec::new();
    #[cfg(windows)]
    {
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            vscode_install_dirs.push(
                PathBuf::from(&local)
                    .join("Programs")
                    .join("Microsoft VS Code")
                    .join("resources")
                    .join("app")
                    .join("extensions")
                    .join("ms-vscode.js-debug"),
            );
            vscode_install_dirs.push(
                PathBuf::from(local)
                    .join("Programs")
                    .join("Microsoft VS Code Insiders")
                    .join("resources")
                    .join("app")
                    .join("extensions")
                    .join("ms-vscode.js-debug"),
            );
        }
        if let Some(pf) = std::env::var_os("ProgramFiles") {
            vscode_install_dirs.push(
                PathBuf::from(pf)
                    .join("Microsoft VS Code")
                    .join("resources")
                    .join("app")
                    .join("extensions")
                    .join("ms-vscode.js-debug"),
            );
        }
    }
    #[cfg(target_os = "macos")]
    {
        vscode_install_dirs.push(PathBuf::from(
            "/Applications/Visual Studio Code.app/Contents/Resources/app/extensions/ms-vscode.js-debug",
        ));
    }
    #[cfg(target_os = "linux")]
    {
        vscode_install_dirs.push(PathBuf::from(
            "/usr/share/code/resources/app/extensions/ms-vscode.js-debug",
        ));
        vscode_install_dirs.push(PathBuf::from(
            "/opt/visual-studio-code/resources/app/extensions/ms-vscode.js-debug",
        ));
    }
    for dir in &vscode_install_dirs {
        if let Some(script) = find_script_under_root(dir) {
            return Ok(JsDebugResolution::DapDebugServer {
                node_binary,
                server_script: script,
                source: JsDebugServerSource::VsCodeInstall,
            });
        }
    }

    // 7. Workspace node_modules/@vscode/js-debug
    if let Some(ref ws) = opts.workspace_root {
        let nm = ws.join("node_modules").join("@vscode").join("js-debug");
        if let Some(script) = find_script_under_root(&nm) {
            return Ok(JsDebugResolution::DapDebugServer {
                node_binary,
                server_script: script,
                source: JsDebugServerSource::WorkspaceNodeModules,
            });
        }
    }

    // 8. Guaranteed working fallback: built-in Node Inspector CDP <-> DAP bridge
    Ok(JsDebugResolution::NodeInspectorBridge { node_binary })
}

/// Launches the appropriate DAP adapter for `cfg`, routing all JS/TS/Browser debug types
/// (`pwa-node`, `node`, `pwa-chrome`, `pwa-msedge`, `pwa-extensionHost`, `node-terminal`)
/// through `js-debug` or the built-in Node Inspector CDP bridge instead of bare `"node"`.
pub async fn launch_dap_for_config(
    cfg: &LaunchConfiguration,
    cwd: Option<PathBuf>,
    js_opts: &JsDebugSearchOptions,
) -> Result<DapClient, DapError> {
    if let Some(explicit_cmd) = cfg.extra.get("adapterCommand").and_then(|v| v.as_str()) {
        let adapter_args: Vec<String> = cfg
            .extra
            .get("adapterArgs")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|item| item.as_str().map(ToString::to_string))
                    .collect()
            })
            .unwrap_or_default();
        let arg_refs: Vec<&str> = adapter_args.iter().map(|s| s.as_str()).collect();
        return DapClient::spawn_process(explicit_cmd, &arg_refs, cwd);
    }

    if let Some(js_kind) = JsDebugAdapterKind::from_adapter_type(&cfg.adapter_type) {
        return launch_js_debug(js_kind, cwd, js_opts).await;
    }

    let (cmd, args): (&str, Vec<&str>) = match cfg.adapter_type.as_str() {
        "lldb" | "codelldb" => ("codelldb", Vec::new()),
        "cppdbg" | "gdb" => ("gdb", vec!["-i", "dap"]),
        "python" | "debugpy" => ("python", vec!["-m", "debugpy.adapter"]),
        other => (other, Vec::new()),
    };
    DapClient::spawn_process(cmd, &args, cwd)
}

/// Launches a JS/TS debug adapter (`dapDebugServer.js` if discovered, or the built-in
/// Node Inspector CDP <-> DAP bridge).
pub async fn launch_js_debug(
    kind: JsDebugAdapterKind,
    cwd: Option<PathBuf>,
    opts: &JsDebugSearchOptions,
) -> Result<DapClient, DapError> {
    match resolve_js_debug_adapter(opts)? {
        JsDebugResolution::DapDebugServer {
            node_binary,
            server_script,
            ..
        } => spawn_dap_debug_server(&node_binary, &server_script, cwd).await,
        JsDebugResolution::NodeInspectorBridge { node_binary } => {
            Ok(spawn_node_inspector_dap_bridge(node_binary, kind, cwd))
        }
    }
}

/// Spawns `node <dapDebugServer.js> 0`, reads its bound TCP address from stdout, and connects
/// a `DapClient` over TCP.
pub async fn spawn_dap_debug_server(
    node_binary: &Path,
    server_script: &Path,
    cwd: Option<PathBuf>,
) -> Result<DapClient, DapError> {
    let mut cmd = tokio::process::Command::new(node_binary);
    cmd.arg(server_script)
        .arg("0")
        .arg("127.0.0.1")
        .stdin(std::process::Stdio::null())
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
        .ok_or_else(|| std::io::Error::other("Failed to capture dapDebugServer stdout"))?;
    let stderr = child.stderr.take();

    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    let addr: SocketAddr = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            line.clear();
            let n = reader.read_line(&mut line).await?;
            if n == 0 {
                return Err(DapError::AdapterError {
                    message: "dapDebugServer.js exited before printing listening address"
                        .to_string(),
                });
            }
            if let Some(parsed) = parse_dap_server_listen_addr(&line) {
                return Ok(parsed);
            }
        }
    })
    .await
    .map_err(|_| DapError::Timeout)??;

    // Continue draining stdout in background so server never blocks on stdout pipe
    tokio::spawn(async move {
        let mut sink = String::new();
        while reader.read_line(&mut sink).await.unwrap_or(0) > 0 {
            sink.clear();
        }
    });

    let stream = TcpStream::connect(addr).await?;
    let (tcp_read, tcp_write) = stream.into_split();
    let client = DapClient::from_io_with_stderr(tcp_read, tcp_write, stderr);
    client.attach_child_process(child);
    Ok(client)
}

/// Parses listening address output from `ms-vscode.js-debug`'s `dapDebugServer.js`, e.g.:
/// `Debug server listening at 127.0.0.1:54321` or `54321`.
pub fn parse_dap_server_listen_addr(line: &str) -> Option<SocketAddr> {
    let trimmed = line.trim();
    if let Ok(port) = trimmed.parse::<u16>() {
        return Some(SocketAddr::from(([127, 0, 0, 1], port)));
    }
    for token in trimmed.split_whitespace() {
        let clean = token.trim_matches(|c| matches!(c, ',' | '.' | ';' | '(' | ')' | '"'));
        if let Ok(addr) = clean.parse::<SocketAddr>() {
            return Some(addr);
        }
        if let Some((host, port_s)) = clean.rsplit_once(':') {
            if let Ok(port) = port_s.parse::<u16>() {
                if host == "localhost" || host == "127.0.0.1" || host == "[::1]" || host == "::1" {
                    return Some(SocketAddr::from(([127, 0, 0, 1], port)));
                }
            }
        }
    }
    None
}

// ============================================================================
// Built-in Node Inspector CDP <-> DAP Bridge (Real Out-of-the-Box JS/TS Debugging)
// ============================================================================

/// Spawns an in-process DAP adapter speaking real DAP on one end (connected to the returned
/// [`DapClient`]) and real Chrome DevTools Protocol (CDP) over RFC 6455 WebSocket to
/// `node --inspect-brk=0` (or an attached inspector port) on the other end.
pub fn spawn_node_inspector_dap_bridge(
    node_binary: PathBuf,
    adapter_kind: JsDebugAdapterKind,
    default_cwd: Option<PathBuf>,
) -> DapClient {
    let (client_io, bridge_io) = tokio::io::duplex(256 * 1024);
    let (c_read, c_write) = tokio::io::split(client_io);
    let client = DapClient::from_io(c_read, c_write);

    tokio::spawn(async move {
        let bridge = NodeInspectorBridge::new(node_binary, adapter_kind, default_cwd);
        let _ = bridge.run(bridge_io).await;
    });

    client
}

#[derive(Debug, Clone)]
struct CdpScriptInfo {
    url: String,
    path: String,
}

#[derive(Debug, Clone)]
struct ScopeVarRef {
    object_id: String,
    call_frame_id: Option<String>,
    scope_index: Option<usize>,
}

struct BridgeState {
    cdp_tx: Option<mpsc::Sender<String>>,
    cdp_next_id: i64,
    cdp_pending: HashMap<i64, oneshot::Sender<Result<Value, String>>>,
    dap_next_seq: i64,
    child: Option<tokio::process::Child>,
    scripts: HashMap<String, CdpScriptInfo>,
    source_breakpoints: HashMap<String, Vec<String>>, // normalized source path -> CDP breakpointIds
    paused_frames: Vec<Value>,
    frame_id_map: HashMap<u32, String>,
    var_refs: HashMap<u32, ScopeVarRef>,
    next_var_ref: u32,
    stop_on_entry: bool,
    initial_break_seen: bool,
    configuration_done: bool,
    is_paused: bool,
    initial_pause_notify: Option<oneshot::Sender<()>>,
}

impl BridgeState {
    fn new() -> Self {
        Self {
            cdp_tx: None,
            cdp_next_id: 1,
            cdp_pending: HashMap::new(),
            dap_next_seq: 1,
            child: None,
            scripts: HashMap::new(),
            source_breakpoints: HashMap::new(),
            paused_frames: Vec::new(),
            frame_id_map: HashMap::new(),
            var_refs: HashMap::new(),
            next_var_ref: 100,
            stop_on_entry: false,
            initial_break_seen: false,
            configuration_done: false,
            is_paused: false,
            initial_pause_notify: None,
        }
    }

    fn alloc_dap_seq(&mut self) -> i64 {
        let s = self.dap_next_seq;
        self.dap_next_seq += 1;
        s
    }

    fn alloc_var_ref(&mut self, info: ScopeVarRef) -> u32 {
        let id = self.next_var_ref;
        self.next_var_ref += 1;
        self.var_refs.insert(id, info);
        id
    }
}

struct NodeInspectorBridge {
    node_binary: PathBuf,
    adapter_kind: JsDebugAdapterKind,
    default_cwd: Option<PathBuf>,
}

impl NodeInspectorBridge {
    fn new(
        node_binary: PathBuf,
        adapter_kind: JsDebugAdapterKind,
        default_cwd: Option<PathBuf>,
    ) -> Self {
        Self {
            node_binary,
            adapter_kind,
            default_cwd,
        }
    }

    async fn run(self, io: tokio::io::DuplexStream) -> Result<(), DapError> {
        let (mut dap_read, mut dap_write) = tokio::io::split(io);
        let (dap_out_tx, mut dap_out_rx) = mpsc::channel::<Vec<u8>>(256);

        // DAP outbound writer task
        tokio::spawn(async move {
            while let Some(bytes) = dap_out_rx.recv().await {
                if write_framed_message(&mut dap_write, &bytes).await.is_err() {
                    break;
                }
            }
        });

        let state = Arc::new(Mutex::new(BridgeState::new()));
        let mut buf = Vec::new();

        while let Ok(Some(bytes)) = read_framed_message(&mut dap_read, &mut buf).await {
            let Ok(msg) = serde_json::from_slice::<DapMessage>(&bytes) else {
                continue;
            };
            let DapMessage::Request {
                seq,
                command,
                arguments,
            } = msg
            else {
                continue;
            };

            let should_exit = self
                .handle_dap_request(&state, &dap_out_tx, seq, &command, arguments)
                .await;
            if should_exit {
                break;
            }
        }

        // Cleanup spawned child on close
        if let Some(mut child) = state.lock().await.child.take() {
            let _ = child.kill().await;
        }
        Ok(())
    }

    async fn send_dap_msg(tx: &mpsc::Sender<Vec<u8>>, msg: &DapMessage) {
        if let Ok(bytes) = serde_json::to_vec(msg) {
            let _ = tx.send(bytes).await;
        }
    }

    async fn send_dap_event(
        state: &Arc<Mutex<BridgeState>>,
        tx: &mpsc::Sender<Vec<u8>>,
        event: &str,
        body: Option<Value>,
    ) {
        let seq = state.lock().await.alloc_dap_seq();
        let ev = DapMessage::Event {
            seq,
            event: event.to_string(),
            body,
        };
        Self::send_dap_msg(tx, &ev).await;
    }

    async fn send_dap_response(
        state: &Arc<Mutex<BridgeState>>,
        tx: &mpsc::Sender<Vec<u8>>,
        request_seq: i64,
        command: &str,
        result: Result<Option<Value>, String>,
    ) {
        let seq = state.lock().await.alloc_dap_seq();
        let resp = match result {
            Ok(body) => DapMessage::Response {
                seq,
                request_seq,
                success: true,
                command: command.to_string(),
                message: None,
                body,
            },
            Err(err_msg) => DapMessage::Response {
                seq,
                request_seq,
                success: false,
                command: command.to_string(),
                message: Some(err_msg),
                body: None,
            },
        };
        Self::send_dap_msg(tx, &resp).await;
    }

    async fn cdp_call(
        state: &Arc<Mutex<BridgeState>>,
        method: &str,
        params: Value,
    ) -> Result<Value, String> {
        let (tx, rx, payload) = {
            let mut st = state.lock().await;
            let Some(cdp_tx) = st.cdp_tx.clone() else {
                return Err("Node inspector CDP session is not connected".to_string());
            };
            let id = st.cdp_next_id;
            st.cdp_next_id += 1;
            let (ptx, prx) = oneshot::channel();
            st.cdp_pending.insert(id, ptx);
            let msg = json!({
                "id": id,
                "method": method,
                "params": params,
            });
            (cdp_tx, prx, msg.to_string())
        };

        tx.send(payload)
            .await
            .map_err(|_| "CDP WebSocket write channel closed".to_string())?;

        tokio::time::timeout(std::time::Duration::from_secs(10), rx)
            .await
            .map_err(|_| format!("Timed out waiting for CDP {}", method))?
            .map_err(|_| format!("CDP channel closed during {}", method))?
    }

    async fn connect_cdp_websocket(
        state: Arc<Mutex<BridgeState>>,
        dap_out_tx: mpsc::Sender<Vec<u8>>,
        ws_url: &str,
    ) -> Result<(), String> {
        let ws = MinimalWsClient::connect(ws_url).await?;
        let (cdp_tx, mut cdp_rx) = mpsc::channel::<String>(256);
        state.lock().await.cdp_tx = Some(cdp_tx);

        // Single task multiplexing reads & writes on MinimalWsClient via split TcpStream
        let (mut ws_reader, mut ws_writer) = ws.into_split();

        tokio::spawn(async move {
            while let Some(text) = cdp_rx.recv().await {
                if ws_writer.send_text(&text).await.is_err() {
                    break;
                }
            }
            let _ = ws_writer.close().await;
        });

        let st_reader = state.clone();
        let dap_tx_reader = dap_out_tx.clone();
        tokio::spawn(async move {
            while let Ok(Some(text)) = ws_reader.recv_text().await {
                let Ok(val) = serde_json::from_str::<Value>(&text) else {
                    continue;
                };
                if let Some(id) = val.get("id").and_then(|i| i.as_i64()) {
                    let pending_tx = st_reader.lock().await.cdp_pending.remove(&id);
                    if let Some(tx) = pending_tx {
                        if let Some(err) = val.get("error") {
                            let msg = err
                                .get("message")
                                .and_then(|m| m.as_str())
                                .unwrap_or("CDP error")
                                .to_string();
                            let _ = tx.send(Err(msg));
                        } else {
                            let _ = tx.send(Ok(val.get("result").cloned().unwrap_or(Value::Null)));
                        }
                    }
                } else if let Some(method) = val.get("method").and_then(|m| m.as_str()) {
                    let params = val.get("params").cloned().unwrap_or(Value::Null);
                    handle_cdp_event(&st_reader, &dap_tx_reader, method, params).await;
                }
            }

            // Fail remaining pending CDP calls on disconnect
            let mut st = st_reader.lock().await;
            st.cdp_tx = None;
            for (_, tx) in st.cdp_pending.drain() {
                let _ = tx.send(Err("CDP connection closed".to_string()));
            }
        });

        Ok(())
    }

    async fn handle_dap_request(
        &self,
        state: &Arc<Mutex<BridgeState>>,
        dap_out_tx: &mpsc::Sender<Vec<u8>>,
        seq: i64,
        command: &str,
        arguments: Option<Value>,
    ) -> bool {
        let args = arguments.unwrap_or_else(|| json!({}));
        match command {
            "initialize" => {
                let caps = json!({
                    "supportsConfigurationDoneRequest": true,
                    "supportsConditionalBreakpoints": true,
                    "supportsEvaluateForHovers": true,
                    "supportsSetVariable": true,
                    "supportsLoadedSourcesRequest": true,
                    "supportsTerminateRequest": true,
                    "supportsExceptionInfoRequest": true,
                    "supportsFunctionBreakpoints": false,
                    "exceptionBreakpointFilters": [
                        { "filter": "all", "label": "All Exceptions", "default": false },
                        { "filter": "uncaught", "label": "Uncaught Exceptions", "default": false }
                    ]
                });
                Self::send_dap_response(state, dap_out_tx, seq, command, Ok(Some(caps))).await;
                Self::send_dap_event(state, dap_out_tx, "initialized", None).await;
                false
            }
            "launch" => {
                let res = self.handle_launch(state, dap_out_tx, &args).await;
                Self::send_dap_response(state, dap_out_tx, seq, command, res.map(|_| None)).await;
                false
            }
            "attach" => {
                let res = self.handle_attach(state, dap_out_tx, &args).await;
                Self::send_dap_response(state, dap_out_tx, seq, command, res.map(|_| None)).await;
                false
            }
            "setBreakpoints" => {
                let res = self.handle_set_breakpoints(state, &args).await;
                Self::send_dap_response(state, dap_out_tx, seq, command, res.map(Some)).await;
                false
            }
            "setExceptionBreakpoints" => {
                let filters: Vec<String> = args
                    .get("filters")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|x| x.as_str().map(ToString::to_string))
                            .collect()
                    })
                    .unwrap_or_default();
                let mode = if filters.iter().any(|f| f == "all") {
                    "all"
                } else if filters.iter().any(|f| f == "uncaught") {
                    "uncaught"
                } else {
                    "none"
                };
                let res =
                    Self::cdp_call(state, "Debugger.setPauseOnExceptions", json!({ "state": mode }))
                        .await
                        .map(|_| Some(json!({ "breakpoints": [] })));
                Self::send_dap_response(state, dap_out_tx, seq, command, res).await;
                false
            }
            "configurationDone" => {
                let (should_resume, should_emit_entry) = {
                    let mut st = state.lock().await;
                    st.configuration_done = true;
                    if st.is_paused {
                        if st.stop_on_entry {
                            (false, true)
                        } else {
                            st.is_paused = false;
                            (true, false)
                        }
                    } else {
                        (false, false)
                    }
                };
                if should_resume {
                    let _ = Self::cdp_call(state, "Debugger.resume", json!({})).await;
                }
                Self::send_dap_response(state, dap_out_tx, seq, command, Ok(None)).await;
                if should_emit_entry {
                    Self::send_dap_event(
                        state,
                        dap_out_tx,
                        "stopped",
                        Some(json!({
                            "reason": "entry",
                            "threadId": 1,
                            "allThreadsStopped": true
                        })),
                    )
                    .await;
                }
                false
            }
            "threads" => {
                let body = json!({
                    "threads": [
                        { "id": 1, "name": format!("Main Thread ({})", self.adapter_kind.as_str()) }
                    ]
                });
                Self::send_dap_response(state, dap_out_tx, seq, command, Ok(Some(body))).await;
                false
            }
            "stackTrace" => {
                let body = self.handle_stack_trace(state).await;
                Self::send_dap_response(state, dap_out_tx, seq, command, Ok(Some(body))).await;
                false
            }
            "scopes" => {
                let frame_id = args.get("frameId").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
                let body = self.handle_scopes(state, frame_id).await;
                Self::send_dap_response(state, dap_out_tx, seq, command, Ok(Some(body))).await;
                false
            }
            "variables" => {
                let var_ref = args
                    .get("variablesReference")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0) as u32;
                let res = self.handle_variables(state, var_ref).await;
                Self::send_dap_response(state, dap_out_tx, seq, command, res.map(Some)).await;
                false
            }
            "setVariable" => {
                let var_ref = args
                    .get("variablesReference")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0) as u32;
                let name = args.get("name").and_then(|v| v.as_str()).unwrap_or("");
                let value = args.get("value").and_then(|v| v.as_str()).unwrap_or("");
                let res = self.handle_set_variable(state, var_ref, name, value).await;
                Self::send_dap_response(state, dap_out_tx, seq, command, res.map(Some)).await;
                false
            }
            "evaluate" => {
                let expr = args
                    .get("expression")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let frame_id = args
                    .get("frameId")
                    .and_then(|v| v.as_u64())
                    .map(|v| v as u32);
                let res = self.handle_evaluate(state, expr, frame_id).await;
                Self::send_dap_response(state, dap_out_tx, seq, command, res.map(Some)).await;
                false
            }
            "continue" => {
                state.lock().await.is_paused = false;
                let res = Self::cdp_call(state, "Debugger.resume", json!({}))
                    .await
                    .map(|_| Some(json!({ "allThreadsContinued": true })));
                Self::send_dap_response(state, dap_out_tx, seq, command, res).await;
                Self::send_dap_event(
                    state,
                    dap_out_tx,
                    "continued",
                    Some(json!({ "threadId": 1, "allThreadsContinued": true })),
                )
                .await;
                false
            }
            "next" => {
                state.lock().await.is_paused = false;
                let res = Self::cdp_call(state, "Debugger.stepOver", json!({}))
                    .await
                    .map(|_| None);
                Self::send_dap_response(state, dap_out_tx, seq, command, res).await;
                false
            }
            "stepIn" => {
                state.lock().await.is_paused = false;
                let res = Self::cdp_call(state, "Debugger.stepInto", json!({}))
                    .await
                    .map(|_| None);
                Self::send_dap_response(state, dap_out_tx, seq, command, res).await;
                false
            }
            "stepOut" => {
                state.lock().await.is_paused = false;
                let res = Self::cdp_call(state, "Debugger.stepOut", json!({}))
                    .await
                    .map(|_| None);
                Self::send_dap_response(state, dap_out_tx, seq, command, res).await;
                false
            }
            "pause" => {
                let res = Self::cdp_call(state, "Debugger.pause", json!({}))
                    .await
                    .map(|_| None);
                Self::send_dap_response(state, dap_out_tx, seq, command, res).await;
                false
            }
            "loadedSources" => {
                let sources: Vec<Value> = state
                    .lock()
                    .await
                    .scripts
                    .values()
                    .filter(|s| !s.path.is_empty())
                    .map(|s| {
                        let name = Path::new(&s.path)
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_else(|| s.url.clone());
                        json!({
                            "name": name,
                            "path": s.path,
                            "sourceReference": 0
                        })
                    })
                    .collect();
                Self::send_dap_response(
                    state,
                    dap_out_tx,
                    seq,
                    command,
                    Ok(Some(json!({ "sources": sources }))),
                )
                .await;
                false
            }
            "terminate" | "disconnect" => {
                if let Some(mut child) = state.lock().await.child.take() {
                    let _ = child.kill().await;
                }
                Self::send_dap_response(state, dap_out_tx, seq, command, Ok(None)).await;
                Self::send_dap_event(state, dap_out_tx, "terminated", Some(json!({}))).await;
                command == "disconnect"
            }
            _ => {
                Self::send_dap_response(
                    state,
                    dap_out_tx,
                    seq,
                    command,
                    Err(format!(
                        "Command '{}' not supported by built-in Node Inspector DAP bridge",
                        command
                    )),
                )
                .await;
                false
            }
        }
    }

    async fn handle_launch(
        &self,
        state: &Arc<Mutex<BridgeState>>,
        dap_out_tx: &mpsc::Sender<Vec<u8>>,
        args: &Value,
    ) -> Result<(), String> {
        let stop_on_entry = args
            .get("stopOnEntry")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        state.lock().await.stop_on_entry = stop_on_entry;

        if self.adapter_kind.is_browser() {
            if let Some(port) = args.get("port").and_then(|v| v.as_u64()) {
                let ws_url = fetch_inspector_ws_url("127.0.0.1", port as u16).await?;
                return self.finish_cdp_attach(state, dap_out_tx, &ws_url).await;
            }
            return Err(format!(
                "Browser adapter '{}' requires installed ms-vscode.js-debug or a running remote debugging port",
                self.adapter_kind.as_str()
            ));
        }

        let program = args
            .get("program")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "launch configuration is missing `program`".to_string())?;

        let runtime_exe = args
            .get("runtimeExecutable")
            .and_then(|v| v.as_str())
            .map(PathBuf::from)
            .unwrap_or_else(|| self.node_binary.clone());

        let mut cmd = tokio::process::Command::new(&runtime_exe);
        cmd.arg("--inspect-brk=0");

        let runtime_args: Vec<String> = args
            .get("runtimeArgs")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(ToString::to_string))
                    .collect()
            })
            .unwrap_or_default();
        for ra in &runtime_args {
            cmd.arg(ra);
        }

        // Support TypeScript files natively on Node 22+ when no explicit TS loader is supplied
        if (program.ends_with(".ts") || program.ends_with(".mts") || program.ends_with(".cts"))
            && !runtime_args.iter().any(|a| a.contains("strip-types") || a.contains("ts-node") || a.contains("tsx"))
        {
            cmd.arg("--experimental-strip-types");
        }

        cmd.arg(program);

        if let Some(prog_args) = args.get("args").and_then(|v| v.as_array()) {
            for a in prog_args.iter().filter_map(|v| v.as_str()) {
                cmd.arg(a);
            }
        }

        if let Some(cwd_str) = args.get("cwd").and_then(|v| v.as_str()) {
            if !cwd_str.is_empty() {
                cmd.current_dir(cwd_str);
            }
        } else if let Some(ref cwd) = self.default_cwd {
            cmd.current_dir(cwd);
        }

        if let Some(env_map) = args.get("env").and_then(|v| v.as_object()) {
            for (k, v) in env_map {
                if let Some(s) = v.as_str() {
                    cmd.env(k, s);
                }
            }
        }

        cmd.stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);

        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("Failed to spawn Node inspector process: {}", e))?;
        let pid = child.id();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();

        // Forward program stdout as DAP output events
        if let Some(out_pipe) = stdout {
            let st_out = state.clone();
            let dap_tx_out = dap_out_tx.clone();
            tokio::spawn(async move {
                let mut rdr = BufReader::new(out_pipe);
                let mut line = String::new();
                while rdr.read_line(&mut line).await.unwrap_or(0) > 0 {
                    Self::send_dap_event(
                        &st_out,
                        &dap_tx_out,
                        "output",
                        Some(json!({ "category": "stdout", "output": line })),
                    )
                    .await;
                    line.clear();
                }
            });
        }

        // Read stderr continuously: capture `Debugger listening on ws://...` AND emit stderr output
        let (ws_tx, ws_rx) = oneshot::channel::<String>();
        let mut ws_tx_opt = Some(ws_tx);
        if let Some(err_pipe) = stderr {
            let st_err = state.clone();
            let dap_tx_err = dap_out_tx.clone();
            tokio::spawn(async move {
                let mut rdr = BufReader::new(err_pipe);
                let mut line = String::new();
                while rdr.read_line(&mut line).await.unwrap_or(0) > 0 {
                    if let Some(url) = extract_ws_url(&line) {
                        if let Some(tx) = ws_tx_opt.take() {
                            let _ = tx.send(url);
                        }
                    } else if line.contains("Waiting for the debugger to disconnect") {
                        // Target script finished; drop CDP channel so Node exits cleanly
                        st_err.lock().await.cdp_tx = None;
                    } else if !line.contains("For help, see: https://nodejs.org/en/docs/inspector")
                        && !line.contains("Debugger attached.")
                    {
                        Self::send_dap_event(
                            &st_err,
                            &dap_tx_err,
                            "output",
                            Some(json!({ "category": "stderr", "output": line })),
                        )
                        .await;
                    }
                    line.clear();
                }
            });
        }

        // Watch child exit to emit DAP `exited` and `terminated`
        let st_exit = state.clone();
        let dap_tx_exit = dap_out_tx.clone();
        state.lock().await.child = Some(child);

        let ws_url = tokio::time::timeout(std::time::Duration::from_secs(10), ws_rx)
            .await
            .map_err(|_| "Timed out waiting for Node --inspect-brk WebSocket URL".to_string())?
            .map_err(|_| "Node process exited before inspector WebSocket URL was emitted".to_string())?;

        // Spawn process exit monitor
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                let exited_code = {
                    let mut st = st_exit.lock().await;
                    match st.child.as_mut() {
                        Some(c) => match c.try_wait() {
                            Ok(Some(status)) => {
                                st.child = None;
                                Some(status.code().unwrap_or(0) as i64)
                            }
                            Ok(None) => None,
                            Err(_) => Some(-1),
                        },
                        None => return,
                    }
                };
                if let Some(code) = exited_code {
                    Self::send_dap_event(
                        &st_exit,
                        &dap_tx_exit,
                        "exited",
                        Some(json!({ "exitCode": code })),
                    )
                    .await;
                    Self::send_dap_event(&st_exit, &dap_tx_exit, "terminated", Some(json!({})))
                        .await;
                    return;
                }
            }
        });

        Self::send_dap_event(
            state,
            dap_out_tx,
            "process",
            Some(json!({
                "name": program,
                "systemProcessId": pid,
                "isLocalProcess": true,
                "startMethod": "launch"
            })),
        )
        .await;

        self.finish_cdp_attach(state, dap_out_tx, &ws_url).await
    }

    async fn handle_attach(
        &self,
        state: &Arc<Mutex<BridgeState>>,
        dap_out_tx: &mpsc::Sender<Vec<u8>>,
        args: &Value,
    ) -> Result<(), String> {
        let host = args
            .get("address")
            .and_then(|v| v.as_str())
            .unwrap_or("127.0.0.1");
        let port = args.get("port").and_then(|v| v.as_u64()).unwrap_or(9229) as u16;
        let ws_url = fetch_inspector_ws_url(host, port).await?;
        self.finish_cdp_attach(state, dap_out_tx, &ws_url).await
    }

    async fn finish_cdp_attach(
        &self,
        state: &Arc<Mutex<BridgeState>>,
        dap_out_tx: &mpsc::Sender<Vec<u8>>,
        ws_url: &str,
    ) -> Result<(), String> {
        let (pause_tx, pause_rx) = oneshot::channel();
        state.lock().await.initial_pause_notify = Some(pause_tx);

        Self::connect_cdp_websocket(state.clone(), dap_out_tx.clone(), ws_url).await?;
        let _ = Self::cdp_call(state, "Runtime.enable", json!({})).await?;
        let _ = Self::cdp_call(state, "Debugger.enable", json!({})).await?;
        let _ = Self::cdp_call(state, "Runtime.runIfWaitingForDebugger", json!({})).await;

        // Wait briefly for initial --inspect-brk pause so breakpoints can be set cleanly before resume
        let _ = tokio::time::timeout(std::time::Duration::from_secs(3), pause_rx).await;
        Ok(())
    }

    async fn handle_set_breakpoints(
        &self,
        state: &Arc<Mutex<BridgeState>>,
        args: &Value,
    ) -> Result<Value, String> {
        let source_path = args
            .get("source")
            .and_then(|s| s.get("path"))
            .and_then(|p| p.as_str())
            .unwrap_or("");
        let normalized_key = source_path.replace('\\', "/").to_ascii_lowercase();

        // Remove previous breakpoints for this source
        let old_ids = state
            .lock()
            .await
            .source_breakpoints
            .remove(&normalized_key)
            .unwrap_or_default();
        for bp_id in old_ids {
            let _ =
                Self::cdp_call(state, "Debugger.removeBreakpoint", json!({ "breakpointId": bp_id }))
                    .await;
        }

        let requested: Vec<SourceBreakpoint> = args
            .get("breakpoints")
            .and_then(|b| serde_json::from_value(b.clone()).ok())
            .unwrap_or_default();

        let url_regex = build_cdp_url_regex(source_path);
        let mut new_ids = Vec::new();
        let mut dap_bps = Vec::new();

        for sbp in requested {
            let mut params = json!({
                "lineNumber": sbp.line.saturating_sub(1),
                "urlRegex": url_regex,
            });
            if let Some(col) = sbp.column {
                params["columnNumber"] = json!(col.saturating_sub(1));
            }
            if let Some(ref cond) = sbp.condition {
                params["condition"] = json!(cond);
            }

            match Self::cdp_call(state, "Debugger.setBreakpointByUrl", params).await {
                Ok(res) => {
                    if let Some(bp_id) = res.get("breakpointId").and_then(|v| v.as_str()) {
                        new_ids.push(bp_id.to_string());
                    }
                    let actual_line = res
                        .get("locations")
                        .and_then(|l| l.as_array())
                        .and_then(|arr| arr.first())
                        .and_then(|loc| loc.get("lineNumber"))
                        .and_then(|ln| ln.as_u64())
                        .map(|ln| (ln + 1) as u32)
                        .unwrap_or(sbp.line);
                    dap_bps.push(json!({
                        "verified": true,
                        "line": actual_line,
                        "source": { "path": source_path }
                    }));
                }
                Err(e) => {
                    dap_bps.push(json!({
                        "verified": false,
                        "line": sbp.line,
                        "message": e,
                        "source": { "path": source_path }
                    }));
                }
            }
        }

        state
            .lock()
            .await
            .source_breakpoints
            .insert(normalized_key, new_ids);

        Ok(json!({ "breakpoints": dap_bps }))
    }

    async fn handle_stack_trace(&self, state: &Arc<Mutex<BridgeState>>) -> Value {
        let mut st = state.lock().await;
        st.frame_id_map.clear();
        let mut frames = Vec::new();
        let raw_frames = st.paused_frames.clone();
        for (idx, cf) in raw_frames.iter().enumerate() {
            let dap_fid = (idx + 1) as u32;
            let call_frame_id = cf
                .get("callFrameId")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            st.frame_id_map.insert(dap_fid, call_frame_id);

            let fn_name = cf
                .get("functionName")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("(anonymous)");
            let loc = cf.get("location");
            let line = loc
                .and_then(|l| l.get("lineNumber"))
                .and_then(|v| v.as_u64())
                .map(|l| (l + 1) as u32)
                .unwrap_or(1);
            let column = loc
                .and_then(|l| l.get("columnNumber"))
                .and_then(|v| v.as_u64())
                .map(|c| (c + 1) as u32)
                .unwrap_or(1);
            let script_id = loc
                .and_then(|l| l.get("scriptId"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let source = st.scripts.get(script_id).map(|info| {
                let name = Path::new(&info.path)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| info.url.clone());
                json!({
                    "name": name,
                    "path": info.path,
                    "sourceReference": 0
                })
            });

            frames.push(json!({
                "id": dap_fid,
                "name": fn_name,
                "source": source,
                "line": line,
                "column": column
            }));
        }

        let total = frames.len();
        json!({
            "stackFrames": frames,
            "totalFrames": total
        })
    }

    async fn handle_scopes(&self, state: &Arc<Mutex<BridgeState>>, frame_id: u32) -> Value {
        let mut st = state.lock().await;
        let idx = frame_id.saturating_sub(1) as usize;
        let Some(cf) = st.paused_frames.get(idx).cloned() else {
            return json!({ "scopes": [] });
        };
        let call_frame_id = cf
            .get("callFrameId")
            .and_then(|v| v.as_str())
            .map(ToString::to_string);
        let scope_chain = cf
            .get("scopeChain")
            .and_then(|s| s.as_array())
            .cloned()
            .unwrap_or_default();

        let mut scopes = Vec::new();
        for (scope_idx, sc) in scope_chain.iter().enumerate() {
            let scope_type = sc.get("type").and_then(|v| v.as_str()).unwrap_or("local");
            let scope_name = sc
                .get("name")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .unwrap_or_else(|| capitalize_scope(scope_type));
            let object_id = sc
                .get("object")
                .and_then(|o| o.get("objectId"))
                .and_then(|v| v.as_str())
                .map(ToString::to_string);
            let var_ref = if let Some(oid) = object_id {
                st.alloc_var_ref(ScopeVarRef {
                    object_id: oid,
                    call_frame_id: call_frame_id.clone(),
                    scope_index: Some(scope_idx),
                })
            } else {
                0
            };
            scopes.push(json!({
                "name": scope_name,
                "variablesReference": var_ref,
                "expensive": scope_type == "global"
            }));
        }

        json!({ "scopes": scopes })
    }

    async fn handle_variables(
        &self,
        state: &Arc<Mutex<BridgeState>>,
        var_ref: u32,
    ) -> Result<Value, String> {
        let info = state
            .lock()
            .await
            .var_refs
            .get(&var_ref)
            .cloned()
            .ok_or_else(|| format!("Unknown variablesReference {}", var_ref))?;

        let res = Self::cdp_call(
            state,
            "Runtime.getProperties",
            json!({
                "objectId": info.object_id,
                "ownProperties": true,
                "generatePreview": true
            }),
        )
        .await?;

        let props = res
            .get("result")
            .and_then(|r| r.as_array())
            .cloned()
            .unwrap_or_default();

        let mut vars = Vec::new();
        let mut st = state.lock().await;
        for prop in props {
            let name = prop
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let Some(val) = prop.get("value") else {
                continue;
            };
            let formatted = format_cdp_remote_object(val);
            let type_name = val
                .get("subtype")
                .or_else(|| val.get("type"))
                .and_then(|v| v.as_str())
                .map(ToString::to_string);
            let child_ref = val
                .get("objectId")
                .and_then(|v| v.as_str())
                .map(|oid| {
                    st.alloc_var_ref(ScopeVarRef {
                        object_id: oid.to_string(),
                        call_frame_id: None,
                        scope_index: None,
                    })
                })
                .unwrap_or(0);
            vars.push(json!({
                "name": name,
                "value": formatted,
                "type": type_name,
                "variablesReference": child_ref,
                "evaluateName": name
            }));
        }

        Ok(json!({ "variables": vars }))
    }

    async fn handle_set_variable(
        &self,
        state: &Arc<Mutex<BridgeState>>,
        var_ref: u32,
        name: &str,
        value: &str,
    ) -> Result<Value, String> {
        let info = state
            .lock()
            .await
            .var_refs
            .get(&var_ref)
            .cloned()
            .ok_or_else(|| format!("Unknown variablesReference {}", var_ref))?;

        let (Some(call_frame_id), Some(scope_index)) = (info.call_frame_id, info.scope_index)
        else {
            return Err("setVariable is only supported on frame scope variables".to_string());
        };

        // Evaluate the new expression to get a properly typed CDP CallArgument
        let call_arg = match serde_json::from_str::<Value>(value) {
            Ok(v) => json!({ "value": v }),
            Err(_) => {
                let eval_res = Self::cdp_call(
                    state,
                    "Debugger.evaluateOnCallFrame",
                    json!({
                        "callFrameId": call_frame_id,
                        "expression": value,
                        "returnByValue": true
                    }),
                )
                .await?;
                if let Some(v) = eval_res.get("result").and_then(|r| r.get("value")) {
                    json!({ "value": v })
                } else {
                    json!({ "value": value })
                }
            }
        };

        Self::cdp_call(
            state,
            "Debugger.setVariableValue",
            json!({
                "scopeNumber": scope_index,
                "variableName": name,
                "newValue": call_arg,
                "callFrameId": call_frame_id
            }),
        )
        .await?;

        Ok(json!({
            "value": value,
            "variablesReference": 0
        }))
    }

    async fn handle_evaluate(
        &self,
        state: &Arc<Mutex<BridgeState>>,
        expression: &str,
        frame_id: Option<u32>,
    ) -> Result<Value, String> {
        let call_frame_id = {
            let st = state.lock().await;
            frame_id
                .and_then(|fid| st.frame_id_map.get(&fid).cloned())
                .or_else(|| {
                    st.paused_frames
                        .first()
                        .and_then(|cf| cf.get("callFrameId"))
                        .and_then(|v| v.as_str())
                        .map(ToString::to_string)
                })
        };

        let res = if let Some(cfid) = call_frame_id {
            Self::cdp_call(
                state,
                "Debugger.evaluateOnCallFrame",
                json!({
                    "callFrameId": cfid,
                    "expression": expression,
                    "generatePreview": true
                }),
            )
            .await?
        } else {
            Self::cdp_call(
                state,
                "Runtime.evaluate",
                json!({
                    "expression": expression,
                    "generatePreview": true
                }),
            )
            .await?
        };

        if let Some(exc) = res.get("exceptionDetails") {
            let msg = exc
                .get("exception")
                .and_then(|e| e.get("description"))
                .or_else(|| exc.get("text"))
                .and_then(|v| v.as_str())
                .unwrap_or("Evaluation error");
            return Err(msg.to_string());
        }

        let result_obj = res.get("result").cloned().unwrap_or(Value::Null);
        let formatted = format_cdp_remote_object(&result_obj);
        let type_name = result_obj
            .get("subtype")
            .or_else(|| result_obj.get("type"))
            .and_then(|v| v.as_str())
            .map(ToString::to_string);
        let child_ref = if let Some(oid) = result_obj.get("objectId").and_then(|v| v.as_str()) {
            state.lock().await.alloc_var_ref(ScopeVarRef {
                object_id: oid.to_string(),
                call_frame_id: None,
                scope_index: None,
            })
        } else {
            0
        };

        Ok(json!({
            "result": formatted,
            "type": type_name,
            "variablesReference": child_ref
        }))
    }
}

async fn handle_cdp_event(
    state: &Arc<Mutex<BridgeState>>,
    dap_out_tx: &mpsc::Sender<Vec<u8>>,
    method: &str,
    params: Value,
) {
    match method {
        "Debugger.scriptParsed" => {
            let script_id = params
                .get("scriptId")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let url = params
                .get("url")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            if !script_id.is_empty() && !url.is_empty() {
                let path = cdp_url_to_path(&url);
                let info = CdpScriptInfo {
                    url: url.clone(),
                    path: path.clone(),
                };
                state.lock().await.scripts.insert(script_id, info);
                let name = Path::new(&path)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or(url);
                NodeInspectorBridge::send_dap_event(
                    state,
                    dap_out_tx,
                    "loadedSource",
                    Some(json!({
                        "reason": "new",
                        "source": { "name": name, "path": path, "sourceReference": 0 }
                    })),
                )
                .await;
            }
        }
        "Debugger.paused" => {
            let call_frames = params
                .get("callFrames")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();
            let reason_raw = params
                .get("reason")
                .and_then(|v| v.as_str())
                .unwrap_or("pause");
            let dap_reason = match reason_raw {
                "Break on start" => "entry",
                "exception" | "promiseRejection" => "exception",
                "ambiguous" | "other" => {
                    if params
                        .get("hitBreakpoints")
                        .and_then(|v| v.as_array())
                        .is_some_and(|a| !a.is_empty())
                    {
                        "breakpoint"
                    } else {
                        "step"
                    }
                }
                other => other,
            };

            let should_emit_stopped = {
                let mut st = state.lock().await;
                st.paused_frames = call_frames;
                st.var_refs.clear();
                st.is_paused = true;
                if !st.initial_break_seen {
                    st.initial_break_seen = true;
                    if let Some(notify) = st.initial_pause_notify.take() {
                        let _ = notify.send(());
                    }
                    // Suppress initial --inspect-brk stop until configurationDone decides
                    st.configuration_done
                } else {
                    true
                }
            };

            if should_emit_stopped {
                NodeInspectorBridge::send_dap_event(
                    state,
                    dap_out_tx,
                    "stopped",
                    Some(json!({
                        "reason": dap_reason,
                        "threadId": 1,
                        "allThreadsStopped": true
                    })),
                )
                .await;
            }
        }
        "Debugger.resumed" => {
            state.lock().await.is_paused = false;
        }
        "Runtime.consoleAPICalled" => {
            let api_type = params
                .get("type")
                .and_then(|v| v.as_str())
                .unwrap_or("log");
            let category = match api_type {
                "error" | "assert" => "stderr",
                _ => "console",
            };
            let msg: String = params
                .get("args")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .map(format_cdp_remote_object)
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .unwrap_or_default();
            NodeInspectorBridge::send_dap_event(
                state,
                dap_out_tx,
                "output",
                Some(json!({
                    "category": category,
                    "output": format!("{}\n", msg)
                })),
            )
            .await;
        }
        _ => {}
    }
}

fn capitalize_scope(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) => format!("{}{}", c.to_uppercase(), chars.as_str()),
        None => "Local".to_string(),
    }
}

fn format_cdp_remote_object(obj: &Value) -> String {
    if let Some(desc) = obj.get("description").and_then(|v| v.as_str()) {
        return desc.to_string();
    }
    if let Some(val) = obj.get("value") {
        return match val {
            Value::String(s) => format!("\"{}\"", s),
            other => other.to_string(),
        };
    }
    if let Some(unser) = obj.get("unserializableValue").and_then(|v| v.as_str()) {
        return unser.to_string();
    }
    obj.get("type")
        .and_then(|v| v.as_str())
        .unwrap_or("undefined")
        .to_string()
}

fn extract_ws_url(line: &str) -> Option<String> {
    let idx = line.find("ws://")?;
    let rest = &line[idx..];
    let url: String = rest
        .chars()
        .take_while(|c| !c.is_whitespace())
        .collect();
    if url.len() > 5 {
        Some(url)
    } else {
        None
    }
}

fn cdp_url_to_path(url: &str) -> String {
    let stripped = if let Some(rest) = url.strip_prefix("file:///") {
        // Windows: file:///C:/path -> C:/path; Unix: file:///tmp/path -> /tmp/path
        if rest.as_bytes().get(1) == Some(&b':') {
            rest.to_string()
        } else {
            format!("/{}", rest)
        }
    } else {
        url.to_string()
    };
    stripped.replace("%20", " ")
}

/// Builds a case-tolerant regex matching both native paths and `file:///` URLs in Node CDP.
fn build_cdp_url_regex(source_path: &str) -> String {
    let forward = source_path.replace('\\', "/");
    let trimmed = forward
        .strip_prefix("file:///")
        .or_else(|| forward.strip_prefix("file://"))
        .unwrap_or(&forward);
    let mut regex = String::new();
    for (idx, ch) in trimmed.chars().enumerate() {
        if idx == 0 && trimmed.as_bytes().get(1) == Some(&b':') && ch.is_ascii_alphabetic() {
            // Case-insensitive Windows drive letter
            regex.push('[');
            regex.push(ch.to_ascii_lowercase());
            regex.push(ch.to_ascii_uppercase());
            regex.push(']');
            continue;
        }
        match ch {
            '/' => regex.push_str(r"[/\\]"),
            '.' | '+' | '*' | '?' | '^' | '$' | '(' | ')' | '[' | ']' | '{' | '}' | '|' => {
                regex.push('\\');
                regex.push(ch);
            }
            ' ' => regex.push_str("(?: |%20)"),
            c => regex.push(c),
        }
    }
    format!("{}$", regex)
}

async fn fetch_inspector_ws_url(host: &str, port: u16) -> Result<String, String> {
    let mut stream = TcpStream::connect((host, port))
        .await
        .map_err(|e| format!("Failed to connect to inspector at {}:{}: {}", host, port, e))?;
    let req = format!(
        "GET /json/list HTTP/1.1\r\nHost: {}:{}\r\nConnection: close\r\n\r\n",
        host, port
    );
    stream
        .write_all(req.as_bytes())
        .await
        .map_err(|e| e.to_string())?;
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).await.map_err(|e| e.to_string())?;
    let resp = String::from_utf8_lossy(&buf);
    let body = resp
        .split_once("\r\n\r\n")
        .map(|(_, b)| b)
        .unwrap_or(&resp);
    let list: Vec<Value> = serde_json::from_str(body)
        .map_err(|e| format!("Invalid /json/list response from inspector: {}", e))?;
    list.into_iter()
        .find_map(|item| {
            item.get("webSocketDebuggerUrl")
                .and_then(|v| v.as_str())
                .map(ToString::to_string)
        })
        .ok_or_else(|| "No webSocketDebuggerUrl found in inspector /json/list".to_string())
}

// ============================================================================
// Minimal Pure-Rust RFC 6455 WebSocket Client (Zero External Dependencies)
// ============================================================================

struct MinimalWsClient {
    stream: TcpStream,
    leftover: Vec<u8>,
}

struct MinimalWsReader {
    read: tokio::net::tcp::OwnedReadHalf,
    buf: Vec<u8>,
}

struct MinimalWsWriter {
    write: tokio::net::tcp::OwnedWriteHalf,
    mask_counter: u32,
}

impl MinimalWsClient {
    async fn connect(ws_url: &str) -> Result<Self, String> {
        let rest = ws_url
            .strip_prefix("ws://")
            .ok_or_else(|| format!("Unsupported WebSocket URL scheme: {}", ws_url))?;
        let (host_port, path) = match rest.find('/') {
            Some(idx) => (&rest[..idx], &rest[idx..]),
            None => (rest, "/"),
        };
        let mut stream = TcpStream::connect(host_port)
            .await
            .map_err(|e| format!("WebSocket TCP connect to {} failed: {}", host_port, e))?;

        let key_b64 = "dGhlIHNhbXBsZSBub25jZQ==";
        let req = format!(
            "GET {} HTTP/1.1\r\n\
             Host: {}\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Key: {}\r\n\
             Sec-WebSocket-Version: 13\r\n\r\n",
            path, host_port, key_b64
        );
        stream
            .write_all(req.as_bytes())
            .await
            .map_err(|e| e.to_string())?;
        stream.flush().await.map_err(|e| e.to_string())?;

        let mut resp_buf = Vec::new();
        let mut temp = [0u8; 1024];
        let header_end = loop {
            let n = stream.read(&mut temp).await.map_err(|e| e.to_string())?;
            if n == 0 {
                return Err("EOF during WebSocket handshake".to_string());
            }
            resp_buf.extend_from_slice(&temp[..n]);
            if let Some(pos) = resp_buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos + 4;
            }
            if resp_buf.len() > 16384 {
                return Err("WebSocket handshake header too large".to_string());
            }
        };

        let header_str = String::from_utf8_lossy(&resp_buf[..header_end]);
        if !header_str.starts_with("HTTP/1.1 101") && !header_str.starts_with("HTTP/1.0 101") {
            return Err(format!("WebSocket upgrade failed: {}", header_str));
        }

        let leftover = resp_buf[header_end..].to_vec();
        Ok(Self { stream, leftover })
    }

    fn into_split(self) -> (MinimalWsReader, MinimalWsWriter) {
        let (read, write) = self.stream.into_split();
        (
            MinimalWsReader {
                read,
                buf: self.leftover,
            },
            MinimalWsWriter {
                write,
                mask_counter: 0x5A17_C3D1,
            },
        )
    }
}

impl MinimalWsWriter {
    async fn send_text(&mut self, text: &str) -> Result<(), std::io::Error> {
        self.send_frame(0x1, text.as_bytes()).await
    }

    async fn close(&mut self) -> Result<(), std::io::Error> {
        let _ = self.send_frame(0x8, &[]).await;
        self.write.shutdown().await
    }

    async fn send_frame(&mut self, opcode: u8, payload: &[u8]) -> Result<(), std::io::Error> {
        let mut frame = Vec::with_capacity(14 + payload.len());
        frame.push(0x80 | (opcode & 0x0F)); // FIN + opcode

        let len = payload.len();
        if len < 126 {
            frame.push(0x80 | (len as u8)); // MASK=1
        } else if len <= u16::MAX as usize {
            frame.push(0x80 | 126);
            frame.extend_from_slice(&(len as u16).to_be_bytes());
        } else {
            frame.push(0x80 | 127);
            frame.extend_from_slice(&(len as u64).to_be_bytes());
        }

        self.mask_counter = self
            .mask_counter
            .wrapping_mul(1_664_525)
            .wrapping_add(1_013_904_223);
        let mask = self.mask_counter.to_be_bytes();
        frame.extend_from_slice(&mask);

        for (i, &b) in payload.iter().enumerate() {
            frame.push(b ^ mask[i % 4]);
        }

        self.write.write_all(&frame).await?;
        self.write.flush().await
    }
}

impl MinimalWsReader {
    async fn ensure_bytes(&mut self, needed: usize) -> Result<bool, std::io::Error> {
        let mut tmp = [0u8; 4096];
        while self.buf.len() < needed {
            let n = self.read.read(&mut tmp).await?;
            if n == 0 {
                return Ok(false);
            }
            self.buf.extend_from_slice(&tmp[..n]);
        }
        Ok(true)
    }

    async fn recv_text(&mut self) -> Result<Option<String>, std::io::Error> {
        let mut assembled = Vec::new();
        loop {
            if !self.ensure_bytes(2).await? {
                return Ok(None);
            }
            let b0 = self.buf[0];
            let b1 = self.buf[1];
            let fin = (b0 & 0x80) != 0;
            let opcode = b0 & 0x0F;
            let masked = (b1 & 0x80) != 0;
            let mut offset = 2usize;

            let payload_len: usize = match b1 & 0x7F {
                126 => {
                    if !self.ensure_bytes(4).await? {
                        return Ok(None);
                    }
                    offset = 4;
                    u16::from_be_bytes([self.buf[2], self.buf[3]]) as usize
                }
                127 => {
                    if !self.ensure_bytes(10).await? {
                        return Ok(None);
                    }
                    offset = 10;
                    u64::from_be_bytes([
                        self.buf[2],
                        self.buf[3],
                        self.buf[4],
                        self.buf[5],
                        self.buf[6],
                        self.buf[7],
                        self.buf[8],
                        self.buf[9],
                    ]) as usize
                }
                n => n as usize,
            };

            let mask_bytes = if masked {
                if !self.ensure_bytes(offset + 4).await? {
                    return Ok(None);
                }
                let m = [
                    self.buf[offset],
                    self.buf[offset + 1],
                    self.buf[offset + 2],
                    self.buf[offset + 3],
                ];
                offset += 4;
                Some(m)
            } else {
                None
            };

            if !self.ensure_bytes(offset + payload_len).await? {
                return Ok(None);
            }

            let mut payload = self.buf[offset..offset + payload_len].to_vec();
            self.buf.drain(0..offset + payload_len);
            if let Some(m) = mask_bytes {
                for (i, b) in payload.iter_mut().enumerate() {
                    *b ^= m[i % 4];
                }
            }

            match opcode {
                0x8 => return Ok(None), // Close
                0x9 | 0xA => continue,  // Ping/Pong
                0x0..=0x2 => {
                    assembled.extend_from_slice(&payload);
                    if fin {
                        return Ok(Some(String::from_utf8_lossy(&assembled).into_owned()));
                    }
                }
                _ => continue,
            }
        }
    }
}
