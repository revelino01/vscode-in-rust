//! Real Jupyter kernel discovery, wire-protocol/REST message translation, persistent
//! Python/Node subprocess execution, and deterministic test mock backend.
//!
//! Replaces the retired single-line toy evaluator with:
//! - Standard Jupyter `kernelspec` (`kernel.json`) discovery across `JUPYTER_PATH`, user data
//!   dirs, active Conda/venv prefixes, and system Jupyter paths.
//! - Standard Jupyter connection-file (`kernel-*.json`) parser + HMAC-SHA256 wire protocol
//!   v5.3 signing (`JupyterWireMessage`) in pure Rust (zero extra crates).
//! - Jupyter Server REST endpoint & IOPub message translator (`parse_iopub_message`).
//! - Persistent JSON-line subprocess runner (`JupyterKernelBackend`) for discovered Python 3
//!   (with `_repr_png_`/`_repr_svg_`/`_repr_html_`/`_repr_markdown_`/`_repr_json_` & `display()`)
//!   and Node.js (`vm.createContext`) kernels with execution timeouts and clean shutdown.
//! - Clean [`MockKernelBackend`] for deterministic unit/CI tests without spawning processes.

use super::{CellKind, CellOutput, NotebookCell, NotebookDocument};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::time::Duration;

const DEFAULT_EXECUTION_TIMEOUT: Duration = Duration::from_secs(30);

/// Scalar value snapshot retained for public API compatibility with `rustcode_workbench::KernelValue`.
#[derive(Debug, Clone, PartialEq)]
pub enum KernelValue {
    Int(i64),
    Float(f64),
    Bool(bool),
    Str(String),
}

impl fmt::Display for KernelValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Int(n) => write!(f, "{n}"),
            Self::Float(v) => {
                if v.fract() == 0.0 && v.is_finite() {
                    write!(f, "{v:.1}")
                } else {
                    write!(f, "{v}")
                }
            }
            Self::Bool(b) => write!(f, "{b}"),
            Self::Str(s) => write!(f, "{s}"),
        }
    }
}

/// Discovered Jupyter `kernelspec` (`kernel.json`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KernelSpec {
    pub name: String,
    pub display_name: String,
    pub language: String,
    #[serde(default)]
    pub argv: Vec<String>,
    #[serde(default)]
    pub env: HashMap<String, String>,
    #[serde(default)]
    pub interrupt_mode: Option<String>,
    #[serde(default)]
    pub metadata: Value,
    #[serde(default)]
    pub resource_dir: PathBuf,
    #[serde(default)]
    pub spec_path: PathBuf,
}

#[derive(Debug, Deserialize)]
struct RawKernelJson {
    #[serde(default)]
    argv: Vec<String>,
    #[serde(default)]
    display_name: String,
    #[serde(default)]
    language: String,
    #[serde(default)]
    env: Option<HashMap<String, String>>,
    #[serde(default)]
    interrupt_mode: Option<String>,
    #[serde(default)]
    metadata: Option<Value>,
}

/// Return standard Jupyter `kernels` search directories in Jupyter's priority order.
pub fn standard_jupyter_kernel_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();

    if let Some(jpath) = std::env::var_os("JUPYTER_PATH") {
        for entry in std::env::split_paths(&jpath) {
            if !entry.as_os_str().is_empty() {
                dirs.push(entry.join("kernels"));
            }
        }
    }

    if let Some(jdata) = std::env::var_os("JUPYTER_DATA_DIR") {
        let p = PathBuf::from(jdata);
        if !p.as_os_str().is_empty() {
            dirs.push(p.join("kernels"));
        }
    }

    #[cfg(windows)]
    {
        if let Some(appdata) = std::env::var_os("APPDATA") {
            dirs.push(PathBuf::from(appdata).join("jupyter").join("kernels"));
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(home) = std::env::var_os("HOME") {
            dirs.push(
                PathBuf::from(home)
                    .join("Library")
                    .join("Jupyter")
                    .join("kernels"),
            );
        }
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Some(xdg) = std::env::var_os("XDG_DATA_HOME") {
            dirs.push(PathBuf::from(xdg).join("jupyter").join("kernels"));
        } else if let Some(home) = std::env::var_os("HOME") {
            dirs.push(
                PathBuf::from(home)
                    .join(".local")
                    .join("share")
                    .join("jupyter")
                    .join("kernels"),
            );
        }
    }

    // Active virtual environment / Conda prefix
    for env_key in ["VIRTUAL_ENV", "CONDA_PREFIX"] {
        if let Some(prefix) = std::env::var_os(env_key) {
            dirs.push(
                PathBuf::from(prefix)
                    .join("share")
                    .join("jupyter")
                    .join("kernels"),
            );
        }
    }

    #[cfg(windows)]
    {
        if let Some(progdata) = std::env::var_os("PROGRAMDATA") {
            dirs.push(PathBuf::from(progdata).join("jupyter").join("kernels"));
        }
    }
    #[cfg(unix)]
    {
        dirs.push(PathBuf::from("/usr/local/share/jupyter/kernels"));
        dirs.push(PathBuf::from("/usr/share/jupyter/kernels"));
    }

    dirs
}

/// Discover installed Jupyter kernelspecs from `extra_dirs` followed by standard Jupyter dirs.
/// Each directory may be either a `kernels/` directory containing `<name>/kernel.json` entries
/// or a single `<name>/` directory containing `kernel.json`. Deduplicates by kernel name
/// (first match wins).
pub fn discover_kernelspecs(extra_dirs: &[PathBuf]) -> Vec<KernelSpec> {
    let mut specs = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    let search_dirs = extra_dirs
        .iter()
        .cloned()
        .chain(standard_jupyter_kernel_dirs());

    for dir in search_dirs {
        let direct = dir.join("kernel.json");
        if direct.is_file() {
            if let Some(spec) = parse_kernelspec_file(&direct) {
                if seen.insert(spec.name.clone()) {
                    specs.push(spec);
                }
            }
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut child_paths: Vec<PathBuf> = entries
            .filter_map(|e| e.ok().map(|ent| ent.path()))
            .collect();
        child_paths.sort();
        for child in child_paths {
            let spec_file = child.join("kernel.json");
            if spec_file.is_file() {
                if let Some(spec) = parse_kernelspec_file(&spec_file) {
                    if seen.insert(spec.name.clone()) {
                        specs.push(spec);
                    }
                }
            }
        }
    }

    specs
}

/// Parse a single Jupyter `kernel.json` file.
pub fn parse_kernelspec_file(spec_path: &Path) -> Option<KernelSpec> {
    let raw_str = std::fs::read_to_string(spec_path).ok()?;
    let raw: RawKernelJson = serde_json::from_str(&raw_str).ok()?;
    let resource_dir = spec_path.parent()?.to_path_buf();
    let name = resource_dir
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())?
        .to_string();
    let display_name = if raw.display_name.trim().is_empty() {
        name.clone()
    } else {
        raw.display_name.trim().to_string()
    };
    let language = if raw.language.trim().is_empty() {
        "python".to_string()
    } else {
        raw.language.trim().to_ascii_lowercase()
    };
    Some(KernelSpec {
        name,
        display_name,
        language,
        argv: raw.argv,
        env: raw.env.unwrap_or_default(),
        interrupt_mode: raw.interrupt_mode,
        metadata: raw.metadata.unwrap_or_else(|| json!({})),
        resource_dir,
        spec_path: spec_path.to_path_buf(),
    })
}

/// Standard Jupyter kernel connection file (`kernel-*.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JupyterConnectionFile {
    pub ip: String,
    pub transport: String,
    pub shell_port: u16,
    pub iopub_port: u16,
    pub stdin_port: u16,
    pub control_port: u16,
    pub hb_port: u16,
    #[serde(default)]
    pub key: String,
    #[serde(default = "default_sig_scheme")]
    pub signature_scheme: String,
    #[serde(default)]
    pub kernel_name: Option<String>,
}

fn default_sig_scheme() -> String {
    "hmac-sha256".to_string()
}

impl JupyterConnectionFile {
    pub fn from_json_str(raw: &str) -> Result<Self, String> {
        let cf: Self = serde_json::from_str(raw)
            .map_err(|e| format!("Invalid Jupyter connection file: {e}"))?;
        if cf.ip.trim().is_empty() {
            return Err("Jupyter connection file missing ip".to_string());
        }
        if cf.shell_port == 0 || cf.iopub_port == 0 {
            return Err("Jupyter connection file has invalid zero port".to_string());
        }
        Ok(cf)
    }

    pub fn from_file(path: &Path) -> Result<Self, String> {
        let raw = std::fs::read_to_string(path)
            .map_err(|e| format!("Failed to read connection file '{}': {e}", path.display()))?;
        Self::from_json_str(&raw)
    }

    pub fn shell_endpoint(&self) -> String {
        format!("{}://{}:{}", self.transport, self.ip, self.shell_port)
    }

    pub fn iopub_endpoint(&self) -> String {
        format!("{}://{}:{}", self.transport, self.ip, self.iopub_port)
    }

    pub fn control_endpoint(&self) -> String {
        format!("{}://{}:{}", self.transport, self.ip, self.control_port)
    }

    /// Sign serialized `[header, parent_header, metadata, content]` frames with HMAC-SHA256
    /// per the Jupyter messaging wire protocol v5.3.
    pub fn sign_frames(&self, frames: &[&[u8]; 4]) -> String {
        if self.key.is_empty() || !self.signature_scheme.eq_ignore_ascii_case("hmac-sha256") {
            return String::new();
        }
        let digest = hmac_sha256_multi(self.key.as_bytes(), frames);
        let mut hex = String::with_capacity(64);
        for b in digest {
            use std::fmt::Write as _;
            let _ = write!(hex, "{b:02x}");
        }
        hex
    }
}

/// Jupyter messaging protocol v5.3 envelope.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JupyterWireMessage {
    pub header: Value,
    pub parent_header: Value,
    pub metadata: Value,
    pub content: Value,
}

impl JupyterWireMessage {
    pub fn execute_request(session_id: &str, msg_id: &str, code: &str, silent: bool) -> Self {
        Self {
            header: json!({
                "msg_id": msg_id,
                "username": "rustcode",
                "session": session_id,
                "msg_type": "execute_request",
                "version": "5.3",
            }),
            parent_header: json!({}),
            metadata: json!({}),
            content: json!({
                "code": code,
                "silent": silent,
                "store_history": !silent,
                "user_expressions": {},
                "allow_stdin": false,
                "stop_on_error": true,
            }),
        }
    }

    pub fn interrupt_request(session_id: &str, msg_id: &str) -> Self {
        Self {
            header: json!({
                "msg_id": msg_id,
                "username": "rustcode",
                "session": session_id,
                "msg_type": "interrupt_request",
                "version": "5.3",
            }),
            parent_header: json!({}),
            metadata: json!({}),
            content: json!({}),
        }
    }
}

/// Configuration for connecting to an external Jupyter Server REST/WebSocket endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JupyterServerConfig {
    pub base_url: String,
    #[serde(default)]
    pub token: Option<String>,
    #[serde(default)]
    pub kernel_id: Option<String>,
    #[serde(default)]
    pub kernel_name: String,
}

impl JupyterServerConfig {
    pub fn kernels_api_url(&self) -> String {
        let base = self.base_url.trim_end_matches('/');
        format!("{base}/api/kernels")
    }

    pub fn kernel_channels_ws_url(&self, kernel_id: &str) -> String {
        let base = self.base_url.trim_end_matches('/');
        let ws_base = if let Some(rest) = base.strip_prefix("https://") {
            format!("wss://{rest}")
        } else if let Some(rest) = base.strip_prefix("http://") {
            format!("ws://{rest}")
        } else {
            base.to_string()
        };
        format!("{ws_base}/api/kernels/{kernel_id}/channels")
    }

    pub fn auth_header(&self) -> Option<String> {
        self.token
            .as_deref()
            .filter(|t| !t.trim().is_empty())
            .map(|t| format!("token {}", t.trim()))
    }
}

/// Translate a single Jupyter IOPub message JSON object (`stream`, `execute_result`,
/// `display_data`, `error`) into a [`CellOutput`].
pub fn parse_iopub_message(msg: &Value) -> Option<CellOutput> {
    let msg_type = msg
        .get("msg_type")
        .or_else(|| msg.get("header").and_then(|h| h.get("msg_type")))
        .and_then(Value::as_str)?;
    let content = msg.get("content")?;
    match msg_type {
        "stream" => {
            let name = content
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("stdout")
                .to_string();
            let text = content
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            Some(CellOutput::Stream { name, text })
        }
        "execute_result" => {
            let execution_count = content
                .get("execution_count")
                .and_then(Value::as_u64)
                .map(|n| n as u32);
            let data: HashMap<String, Value> = content
                .get("data")
                .and_then(Value::as_object)
                .map(|m| m.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
                .unwrap_or_default();
            let metadata = content
                .get("metadata")
                .cloned()
                .unwrap_or_else(|| json!({}));
            Some(CellOutput::ExecuteResult {
                execution_count,
                data,
                metadata,
            })
        }
        "display_data" | "update_display_data" => {
            let data: HashMap<String, Value> = content
                .get("data")
                .and_then(Value::as_object)
                .map(|m| m.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
                .unwrap_or_default();
            let metadata = content
                .get("metadata")
                .cloned()
                .unwrap_or_else(|| json!({}));
            Some(CellOutput::DisplayData { data, metadata })
        }
        "error" => {
            let ename = content
                .get("ename")
                .and_then(Value::as_str)
                .unwrap_or("Error")
                .to_string();
            let evalue = content
                .get("evalue")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let traceback = content
                .get("traceback")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            Some(CellOutput::Error {
                ename,
                evalue,
                traceback,
            })
        }
        _ => None,
    }
}

/// Execution status returned by [`KernelBackend::execute`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecutionStatus {
    Ok,
    Error,
    Interrupted,
    TimedOut,
}

/// Result of executing one code cell on a [`KernelBackend`].
#[derive(Debug, Clone)]
pub struct KernelExecutionResult {
    pub execution_count: u32,
    pub outputs: Vec<CellOutput>,
    pub status: ExecutionStatus,
}

/// Clean trait boundary separating real Jupyter/subprocess execution from deterministic mocks.
pub trait KernelBackend: Send + Sync + fmt::Debug {
    fn id(&self) -> &str;
    fn label(&self) -> &str;
    fn language(&self) -> &str;
    fn set_language(&mut self, language: &str);
    fn execution_counter(&self) -> u32;
    fn is_alive(&self) -> bool;
    fn execute(&mut self, code: &str) -> KernelExecutionResult;
    fn interrupt(&mut self) -> Result<(), String>;
    fn restart(&mut self) -> Result<(), String>;
    fn shutdown(&mut self);
}

// Persistent inline Python 3 JSON-line worker script (zero third-party dependencies required).
const PYTHON_WORKER_SCRIPT: &str = r#"
import ast, base64, io, json, sys, traceback

_ns = {"__name__": "__main__"}
_display_queue = []

def _encode_mime_bundle(obj):
    data = {}
    for attr, mime in (
        ("_repr_png_", "image/png"),
        ("_repr_svg_", "image/svg+xml"),
        ("_repr_html_", "text/html"),
        ("_repr_markdown_", "text/markdown"),
        ("_repr_json_", "application/json"),
    ):
        fn = getattr(obj, attr, None)
        if callable(fn):
            try:
                val = fn()
                if isinstance(val, tuple) and val:
                    val = val[0]
                if val is not None:
                    if isinstance(val, (bytes, bytearray)):
                        data[mime] = base64.b64encode(bytes(val)).decode("ascii")
                    else:
                        data[mime] = val
            except Exception:
                pass
    try:
        data["text/plain"] = repr(obj)
    except Exception:
        data["text/plain"] = str(type(obj))
    return data

def _display(*objs):
    for o in objs:
        if isinstance(o, dict) and any("/" in str(k) for k in o.keys()):
            _display_queue.append(o)
        else:
            _display_queue.append(_encode_mime_bundle(o))

_ns["display"] = _display
_exec_count = 0
_real_stdout = sys.stdout
_real_stderr = sys.stderr

for _raw in sys.stdin:
    _raw = _raw.strip()
    if not _raw:
        continue
    try:
        _req = json.loads(_raw)
    except Exception as _e:
        _real_stdout.write(json.dumps({"status": "error", "execution_count": _exec_count, "outputs": [{"output_type": "error", "ename": "ProtocolError", "evalue": str(_e), "traceback": []}]}) + "\n")
        _real_stdout.flush()
        continue
    _op = _req.get("op", "execute")
    if _op == "shutdown":
        _real_stdout.write(json.dumps({"status": "ok", "op": "shutdown"}) + "\n")
        _real_stdout.flush()
        break
    if _op == "restart":
        _ns.clear()
        _ns["__name__"] = "__main__"
        _ns["display"] = _display
        _exec_count = 0
        _real_stdout.write(json.dumps({"status": "ok", "op": "restart"}) + "\n")
        _real_stdout.flush()
        continue

    _exec_count += 1
    _code = _req.get("code", "")
    _out_buf = io.StringIO()
    _err_buf = io.StringIO()
    _display_queue.clear()
    _outputs = []
    _status = "ok"
    _last_val = None
    _has_last = False

    sys.stdout = _out_buf
    sys.stderr = _err_buf
    try:
        _tree = ast.parse(_code, filename=f"<cell-{_exec_count}>", mode="exec")
        if _tree.body and isinstance(_tree.body[-1], ast.Expr):
            _last_expr = ast.Expression(_tree.body.pop().value)
            if _tree.body:
                exec(compile(_tree, f"<cell-{_exec_count}>", "exec"), _ns, _ns)
            _last_val = eval(compile(_last_expr, f"<cell-{_exec_count}>", "eval"), _ns, _ns)
            _has_last = _last_val is not None
        else:
            exec(compile(_tree, f"<cell-{_exec_count}>", "exec"), _ns, _ns)
    except BaseException as _exc:
        if isinstance(_exc, SystemExit):
            _status = "error"
            _outputs.append({"output_type": "error", "ename": "SystemExit", "evalue": str(_exc), "traceback": traceback.format_exc().splitlines()})
        else:
            _status = "error"
            _outputs.append({"output_type": "error", "ename": type(_exc).__name__, "evalue": str(_exc), "traceback": traceback.format_exc().splitlines()})
    finally:
        sys.stdout = _real_stdout
        sys.stderr = _real_stderr

    _stdout_str = _out_buf.getvalue()
    _stderr_str = _err_buf.getvalue()
    _ordered = []
    if _stdout_str:
        _ordered.append({"output_type": "stream", "name": "stdout", "text": _stdout_str})
    if _stderr_str:
        _ordered.append({"output_type": "stream", "name": "stderr", "text": _stderr_str})
    for _bundle in _display_queue:
        _ordered.append({"output_type": "display_data", "data": _bundle, "metadata": {}})
    if _status == "ok" and _has_last:
        _ordered.append({"output_type": "execute_result", "execution_count": _exec_count, "data": _encode_mime_bundle(_last_val), "metadata": {}})
    _ordered.extend(_outputs)

    _real_stdout.write(json.dumps({"status": _status, "execution_count": _exec_count, "outputs": _ordered}, default=repr) + "\n")
    _real_stdout.flush()
"#;

// Persistent inline Node.js JSON-line worker script using `vm.createContext`.
const NODE_WORKER_SCRIPT: &str = r#"
const readline = require('readline');
const util = require('util');
const vm = require('vm');

let execCount = 0;
let stdoutBuf = '';
let stderrBuf = '';
let displayQueue = [];

function makeContext() {
  const ctx = {
    console: {
      log: (...args) => { stdoutBuf += util.format(...args) + '\n'; },
      info: (...args) => { stdoutBuf += util.format(...args) + '\n'; },
      warn: (...args) => { stderrBuf += util.format(...args) + '\n'; },
      error: (...args) => { stderrBuf += util.format(...args) + '\n'; },
    },
    display: (obj) => {
      if (obj && typeof obj === 'object' && Object.keys(obj).some(k => k.includes('/'))) {
        displayQueue.push(obj);
      } else {
        displayQueue.push({ 'text/plain': util.inspect(obj) });
      }
    },
    Buffer, URL, URLSearchParams, setTimeout, clearTimeout,
  };
  return vm.createContext(ctx);
}

let context = makeContext();
const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
rl.on('line', (line) => {
  const trimmed = line.trim();
  if (!trimmed) return;
  let req;
  try { req = JSON.parse(trimmed); } catch (e) {
    process.stdout.write(JSON.stringify({ status: 'error', execution_count: execCount, outputs: [{ output_type: 'error', ename: 'ProtocolError', evalue: String(e), traceback: [] }] }) + '\n');
    return;
  }
  if (req.op === 'shutdown') {
    process.stdout.write(JSON.stringify({ status: 'ok', op: 'shutdown' }) + '\n');
    process.exit(0);
  }
  if (req.op === 'restart') {
    context = makeContext();
    execCount = 0;
    process.stdout.write(JSON.stringify({ status: 'ok', op: 'restart' }) + '\n');
    return;
  }
  execCount += 1;
  stdoutBuf = '';
  stderrBuf = '';
  displayQueue = [];
  const outputs = [];
  let status = 'ok';
  let result;
  try {
    result = vm.runInContext(String(req.code || ''), context, { filename: `<cell-${execCount}>` });
  } catch (err) {
    status = 'error';
    const ename = (err && err.name) ? String(err.name) : 'Error';
    const evalue = (err && err.message) ? String(err.message) : String(err);
    const tb = (err && err.stack) ? String(err.stack).split(/\r?\n/) : [];
    outputs.push({ output_type: 'error', ename, evalue, traceback: tb });
  }
  const ordered = [];
  if (stdoutBuf) ordered.push({ output_type: 'stream', name: 'stdout', text: stdoutBuf });
  if (stderrBuf) ordered.push({ output_type: 'stream', name: 'stderr', text: stderrBuf });
  for (const bundle of displayQueue) {
    ordered.push({ output_type: 'display_data', data: bundle, metadata: {} });
  }
  if (status === 'ok' && result !== undefined) {
    const plain = typeof result === 'string' ? result : util.inspect(result);
    ordered.push({ output_type: 'execute_result', execution_count: execCount, data: { 'text/plain': plain }, metadata: {} });
  }
  ordered.push(...outputs);
  process.stdout.write(JSON.stringify({ status, execution_count: execCount, outputs: ordered }) + '\n');
});
"#;

struct SubprocessSession {
    child: Child,
    stdin: ChildStdin,
    line_rx: Receiver<Option<String>>,
}

impl SubprocessSession {
    fn spawn(
        program: &str,
        args: &[&str],
        env: &HashMap<String, String>,
    ) -> Result<Self, String> {
        let mut cmd = Command::new(program);
        cmd.args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        for (k, v) in env {
            cmd.env(k, v);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("Failed to spawn kernel process '{program}': {e}"))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "Failed to open kernel stdin pipe".to_string())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "Failed to open kernel stdout pipe".to_string())?;
        let (tx, rx) = mpsc::channel::<Option<String>>();
        std::thread::Builder::new()
            .name("rustcode-nb-kernel-io".to_string())
            .spawn(move || {
                let mut reader = BufReader::new(stdout);
                let mut buf = String::new();
                loop {
                    buf.clear();
                    match reader.read_line(&mut buf) {
                        Ok(0) | Err(_) => {
                            let _ = tx.send(None);
                            break;
                        }
                        Ok(_) => {
                            if tx.send(Some(buf.clone())).is_err() {
                                break;
                            }
                        }
                    }
                }
            })
            .map_err(|e| format!("Failed to spawn kernel reader thread: {e}"))?;

        Ok(Self {
            child,
            stdin,
            line_rx: rx,
        })
    }

    fn send_and_recv(&mut self, request: &Value, timeout: Duration) -> Result<Value, String> {
        let mut line = serde_json::to_string(request)
            .map_err(|e| format!("Failed to serialize kernel request: {e}"))?;
        line.push('\n');
        self.stdin
            .write_all(line.as_bytes())
            .and_then(|()| self.stdin.flush())
            .map_err(|e| format!("Failed to write to kernel stdin: {e}"))?;
        match self.line_rx.recv_timeout(timeout) {
            Ok(Some(raw)) => serde_json::from_str::<Value>(&raw)
                .map_err(|e| format!("Invalid JSON response from kernel: {e}")),
            Ok(None) => Err("Kernel process exited unexpectedly".to_string()),
            Err(mpsc::RecvTimeoutError::Timeout) => Err("TIMEOUT".to_string()),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                Err("Kernel output channel disconnected".to_string())
            }
        }
    }

    fn terminate(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for SubprocessSession {
    fn drop(&mut self) {
        self.terminate();
    }
}

fn is_windows_store_python_stub(path_str: &str) -> bool {
    let lower = path_str.to_ascii_lowercase();
    lower.contains("\\windowsapps\\python")
}

fn probe_python_executable(candidate: &str, prefix_args: &[&str]) -> bool {
    if is_windows_store_python_stub(candidate) {
        return false;
    }
    let mut cmd = Command::new(candidate);
    cmd.args(prefix_args)
        .args(["-c", "import sys; assert sys.version_info.major >= 3; print(sys.executable)"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    match cmd.output() {
        Ok(out) if out.status.success() => {
            let stdout = String::from_utf8_lossy(&out.stdout);
            let trimmed = stdout.trim();
            !trimmed.is_empty() && !is_windows_store_python_stub(trimmed)
        }
        _ => false,
    }
}

fn probe_node_executable(candidate: &str) -> bool {
    let mut cmd = Command::new(candidate);
    cmd.arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.output().is_ok_and(|o| o.status.success())
}

/// Detect a working local Python 3 command (`(program, prefix_args)`), skipping Windows Store stubs.
pub fn detect_python_runtime(spec: Option<&KernelSpec>) -> Option<(String, Vec<String>)> {
    if let Some(ks) = spec {
        if let Some(first) = ks.argv.first() {
            let lower = first.to_ascii_lowercase();
            if lower.contains("python") && probe_python_executable(first, &[]) {
                return Some((first.clone(), Vec::new()));
            }
        }
    }
    let candidates: &[(&str, &[&str])] = if cfg!(windows) {
        &[("python", &[]), ("py", &["-3"]), ("python3", &[])]
    } else {
        &[("python3", &[]), ("python", &[])]
    };
    for (prog, args) in candidates {
        if probe_python_executable(prog, args) {
            return Some((
                (*prog).to_string(),
                args.iter().map(|s| (*s).to_string()).collect(),
            ));
        }
    }
    None
}

/// Detect a working local Node.js executable for JavaScript notebook execution.
pub fn detect_node_runtime(spec: Option<&KernelSpec>) -> Option<String> {
    if let Some(ks) = spec {
        if let Some(first) = ks.argv.first() {
            if first.to_ascii_lowercase().contains("node") && probe_node_executable(first) {
                return Some(first.clone());
            }
        }
    }
    if probe_node_executable("node") {
        Some("node".to_string())
    } else {
        None
    }
}

/// Real Jupyter kernel backend supporting:
/// - Discovered Jupyter `kernelspec` (`kernel.json`)
/// - Connection file (`kernel-*.json`) & Jupyter Server REST metadata
/// - Real persistent Python 3 & Node.js JSON-line subprocess execution (lazy startup)
pub struct JupyterKernelBackend {
    id: String,
    label: String,
    language: String,
    execution_counter: u32,
    timeout: Duration,
    kernelspec: Option<KernelSpec>,
    connection_file: Option<JupyterConnectionFile>,
    server_config: Option<JupyterServerConfig>,
    extra_env: HashMap<String, String>,
    session: Mutex<Option<SubprocessSession>>,
}

impl fmt::Debug for JupyterKernelBackend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JupyterKernelBackend")
            .field("id", &self.id)
            .field("label", &self.label)
            .field("language", &self.language)
            .field("execution_counter", &self.execution_counter)
            .field("is_alive", &self.session.lock().is_some())
            .finish()
    }
}

impl JupyterKernelBackend {
    pub fn for_language(language: &str) -> Self {
        let lang = if language.trim().is_empty() {
            "python".to_string()
        } else {
            language.trim().to_ascii_lowercase()
        };
        let label = match lang.as_str() {
            "python" => "Python 3 (Jupyter)".to_string(),
            "javascript" | "js" => "Node.js (Jupyter)".to_string(),
            "typescript" | "ts" => "TypeScript (Jupyter)".to_string(),
            other => format!("Jupyter ({other})"),
        };
        Self {
            id: format!("jupyter-{lang}"),
            label,
            language: lang,
            execution_counter: 0,
            timeout: DEFAULT_EXECUTION_TIMEOUT,
            kernelspec: None,
            connection_file: None,
            server_config: None,
            extra_env: HashMap::new(),
            session: Mutex::new(None),
        }
    }

    pub fn from_kernelspec(spec: KernelSpec) -> Self {
        Self {
            id: format!("kernelspec:{}", spec.name),
            label: spec.display_name.clone(),
            language: spec.language.clone(),
            execution_counter: 0,
            timeout: DEFAULT_EXECUTION_TIMEOUT,
            extra_env: spec.env.clone(),
            kernelspec: Some(spec),
            connection_file: None,
            server_config: None,
            session: Mutex::new(None),
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout.max(Duration::from_millis(50));
        self
    }

    pub fn with_connection_file(mut self, cf: JupyterConnectionFile) -> Self {
        self.connection_file = Some(cf);
        self
    }

    pub fn with_server_config(mut self, cfg: JupyterServerConfig) -> Self {
        self.server_config = Some(cfg);
        self
    }

    pub fn kernelspec(&self) -> Option<&KernelSpec> {
        self.kernelspec.as_ref()
    }

    pub fn connection_file(&self) -> Option<&JupyterConnectionFile> {
        self.connection_file.as_ref()
    }

    pub fn server_config(&self) -> Option<&JupyterServerConfig> {
        self.server_config.as_ref()
    }

    fn ensure_session(&self) -> Result<(), String> {
        let mut guard = self.session.lock();
        if guard.is_some() {
            return Ok(());
        }
        let lang = self.language.to_ascii_lowercase();
        let spawned = match lang.as_str() {
            "python" | "py" | "python3" => {
                let (prog, mut prefix) = detect_python_runtime(self.kernelspec.as_ref())
                    .ok_or_else(|| {
                        "No Python 3 runtime found in PATH or kernelspec. Install Python 3 or select an extension Jupyter controller.".to_string()
                    })?;
                prefix.push("-u".to_string());
                prefix.push("-c".to_string());
                prefix.push(PYTHON_WORKER_SCRIPT.to_string());
                let arg_refs: Vec<&str> = prefix.iter().map(String::as_str).collect();
                SubprocessSession::spawn(&prog, &arg_refs, &self.extra_env)?
            }
            "javascript" | "js" | "node" => {
                let prog = detect_node_runtime(self.kernelspec.as_ref()).ok_or_else(|| {
                    "No Node.js runtime found in PATH or kernelspec. Install Node.js or select an extension Jupyter controller.".to_string()
                })?;
                SubprocessSession::spawn(&prog, &["-e", NODE_WORKER_SCRIPT], &self.extra_env)?
            }
            other => {
                return Err(format!(
                    "No local subprocess kernel runtime for language '{other}'. Attach a Jupyter Server or select an extension controller."
                ));
            }
        };
        *guard = Some(spawned);
        Ok(())
    }

    fn parse_worker_outputs(val: &Value) -> Vec<CellOutput> {
        let Some(arr) = val.get("outputs").and_then(Value::as_array) else {
            return Vec::new();
        };
        arr.iter()
            .filter_map(|item| serde_json::from_value::<CellOutput>(item.clone()).ok())
            .collect()
    }
}

impl KernelBackend for JupyterKernelBackend {
    fn id(&self) -> &str {
        &self.id
    }

    fn label(&self) -> &str {
        &self.label
    }

    fn language(&self) -> &str {
        &self.language
    }

    fn set_language(&mut self, language: &str) {
        let next = language.trim().to_ascii_lowercase();
        if !next.is_empty() && next != self.language {
            self.shutdown();
            self.language = next;
        }
    }

    fn execution_counter(&self) -> u32 {
        self.execution_counter
    }

    fn is_alive(&self) -> bool {
        self.session.lock().is_some()
    }

    fn execute(&mut self, code: &str) -> KernelExecutionResult {
        self.execution_counter = self.execution_counter.saturating_add(1);
        let exec_count = self.execution_counter;

        if let Err(err) = self.ensure_session() {
            return KernelExecutionResult {
                execution_count: exec_count,
                outputs: vec![CellOutput::error("KernelNotFoundError", err, Vec::new())],
                status: ExecutionStatus::Error,
            };
        }

        let req = json!({ "op": "execute", "code": code });
        let response = {
            let mut guard = self.session.lock();
            match guard.as_mut() {
                Some(sess) => sess.send_and_recv(&req, self.timeout),
                None => Err("Kernel session unavailable".to_string()),
            }
        };

        match response {
            Ok(val) => {
                let status_str = val.get("status").and_then(Value::as_str).unwrap_or("ok");
                let outputs = Self::parse_worker_outputs(&val);
                let status = if status_str == "ok" {
                    ExecutionStatus::Ok
                } else {
                    ExecutionStatus::Error
                };
                KernelExecutionResult {
                    execution_count: exec_count,
                    outputs,
                    status,
                }
            }
            Err(err) if err == "TIMEOUT" => {
                // Terminate the stuck process so the next cell starts cleanly.
                self.shutdown();
                KernelExecutionResult {
                    execution_count: exec_count,
                    outputs: vec![CellOutput::error(
                        "TimeoutError",
                        format!(
                            "Cell execution timed out after {:.1}s and the kernel was stopped",
                            self.timeout.as_secs_f64()
                        ),
                        Vec::new(),
                    )],
                    status: ExecutionStatus::TimedOut,
                }
            }
            Err(err) => {
                self.shutdown();
                KernelExecutionResult {
                    execution_count: exec_count,
                    outputs: vec![CellOutput::error("KernelError", err, Vec::new())],
                    status: ExecutionStatus::Error,
                }
            }
        }
    }

    fn interrupt(&mut self) -> Result<(), String> {
        self.shutdown();
        Ok(())
    }

    fn restart(&mut self) -> Result<(), String> {
        self.execution_counter = 0;
        let mut guard = self.session.lock();
        if let Some(sess) = guard.as_mut() {
            let req = json!({ "op": "restart" });
            if sess.send_and_recv(&req, Duration::from_secs(5)).is_err() {
                sess.terminate();
                *guard = None;
            }
        }
        Ok(())
    }

    fn shutdown(&mut self) {
        if let Some(mut sess) = self.session.lock().take() {
            let _ = sess.send_and_recv(&json!({ "op": "shutdown" }), Duration::from_millis(250));
            sess.terminate();
        }
    }
}

type MockHandlerFn = Arc<dyn Fn(&str, u32) -> (Vec<CellOutput>, ExecutionStatus) + Send + Sync>;

/// Deterministic in-memory mock kernel backend for CI and unit tests (no subprocess required).
pub struct MockKernelBackend {
    id: String,
    label: String,
    language: String,
    execution_counter: u32,
    queued_outputs: VecDeque<(Vec<CellOutput>, ExecutionStatus)>,
    executed: Vec<String>,
    restart_count: usize,
    interrupt_count: usize,
    handler: Option<MockHandlerFn>,
}

impl fmt::Debug for MockKernelBackend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MockKernelBackend")
            .field("id", &self.id)
            .field("language", &self.language)
            .field("execution_counter", &self.execution_counter)
            .field("executed_len", &self.executed.len())
            .finish()
    }
}

impl Default for MockKernelBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl MockKernelBackend {
    pub fn new() -> Self {
        Self {
            id: "mock-kernel".to_string(),
            label: "Mock Kernel".to_string(),
            language: "python".to_string(),
            execution_counter: 0,
            queued_outputs: VecDeque::new(),
            executed: Vec::new(),
            restart_count: 0,
            interrupt_count: 0,
            handler: None,
        }
    }

    pub fn with_handler<F>(mut self, handler: F) -> Self
    where
        F: Fn(&str, u32) -> (Vec<CellOutput>, ExecutionStatus) + Send + Sync + 'static,
    {
        self.handler = Some(Arc::new(handler));
        self
    }

    pub fn push_outputs(&mut self, outputs: Vec<CellOutput>, status: ExecutionStatus) {
        self.queued_outputs.push_back((outputs, status));
    }

    pub fn executed_codes(&self) -> &[String] {
        &self.executed
    }

    pub fn restart_count(&self) -> usize {
        self.restart_count
    }

    pub fn interrupt_count(&self) -> usize {
        self.interrupt_count
    }
}

impl KernelBackend for MockKernelBackend {
    fn id(&self) -> &str {
        &self.id
    }

    fn label(&self) -> &str {
        &self.label
    }

    fn language(&self) -> &str {
        &self.language
    }

    fn set_language(&mut self, language: &str) {
        self.language = language.to_string();
    }

    fn execution_counter(&self) -> u32 {
        self.execution_counter
    }

    fn is_alive(&self) -> bool {
        true
    }

    fn execute(&mut self, code: &str) -> KernelExecutionResult {
        self.execution_counter = self.execution_counter.saturating_add(1);
        let count = self.execution_counter;
        self.executed.push(code.to_string());
        let (outputs, status) = if let Some(queued) = self.queued_outputs.pop_front() {
            queued
        } else if let Some(ref handler) = self.handler {
            handler(code, count)
        } else {
            (
                vec![CellOutput::execute_result_text(count, code.trim())],
                ExecutionStatus::Ok,
            )
        };
        KernelExecutionResult {
            execution_count: count,
            outputs,
            status,
        }
    }

    fn interrupt(&mut self) -> Result<(), String> {
        self.interrupt_count = self.interrupt_count.saturating_add(1);
        Ok(())
    }

    fn restart(&mut self) -> Result<(), String> {
        self.execution_counter = 0;
        self.restart_count = self.restart_count.saturating_add(1);
        Ok(())
    }

    fn shutdown(&mut self) {}
}

/// Active notebook kernel facade delegating execution to a [`KernelBackend`]
/// (defaults to real [`JupyterKernelBackend`]).
#[derive(Debug)]
pub struct NotebookKernel {
    pub id: String,
    pub label: String,
    pub language: String,
    pub execution_counter: u32,
    pub variables: HashMap<String, KernelValue>,
    backend: Box<dyn KernelBackend>,
}

impl Default for NotebookKernel {
    fn default() -> Self {
        Self::new()
    }
}

impl NotebookKernel {
    pub fn new() -> Self {
        Self::for_language("python")
    }

    pub fn for_language(language: &str) -> Self {
        let backend = JupyterKernelBackend::for_language(language);
        Self::with_backend(Box::new(backend))
    }

    pub fn from_kernelspec(spec: KernelSpec) -> Self {
        Self::with_backend(Box::new(JupyterKernelBackend::from_kernelspec(spec)))
    }

    pub fn with_backend(backend: Box<dyn KernelBackend>) -> Self {
        Self {
            id: backend.id().to_string(),
            label: backend.label().to_string(),
            language: backend.language().to_string(),
            execution_counter: backend.execution_counter(),
            variables: HashMap::new(),
            backend,
        }
    }

    pub fn mock() -> Self {
        Self::with_backend(Box::new(MockKernelBackend::new()))
    }

    pub fn set_backend(&mut self, backend: Box<dyn KernelBackend>) {
        self.backend.shutdown();
        self.id = backend.id().to_string();
        self.label = backend.label().to_string();
        self.language = backend.language().to_string();
        self.execution_counter = backend.execution_counter();
        self.variables.clear();
        self.backend = backend;
    }

    pub fn backend(&self) -> &dyn KernelBackend {
        self.backend.as_ref()
    }

    pub fn is_alive(&self) -> bool {
        self.backend.is_alive()
    }

    pub fn interrupt(&mut self) -> Result<(), String> {
        self.backend.interrupt()
    }

    pub fn restart(&mut self) {
        let _ = self.backend.restart();
        self.execution_counter = 0;
        self.variables.clear();
    }

    pub fn shutdown(&mut self) {
        self.backend.shutdown();
    }

    pub fn execute_cell(&mut self, cell: &mut NotebookCell) -> Vec<CellOutput> {
        if cell.kind != CellKind::Code {
            return Vec::new();
        }
        if self.backend.language() != self.language {
            self.backend.set_language(&self.language);
        }
        cell.is_executing = true;
        let result = self.backend.execute(&cell.source);
        self.execution_counter = result.execution_count;
        cell.execution_count = Some(result.execution_count);
        cell.is_executing = false;
        cell.outputs = result.outputs.clone();
        result.outputs
    }

    pub fn execute_all(&mut self, doc: &mut NotebookDocument) {
        let mut executed_any = false;
        for cell in &mut doc.cells {
            if cell.kind == CellKind::Code {
                self.execute_cell(cell);
                executed_any = true;
            }
        }
        if executed_any {
            doc.mark_dirty();
        }
    }
}

// ---------------------------------------------------------------------------
// Minimal pure-Rust SHA-256 & HMAC-SHA256 for Jupyter wire protocol v5.3 signing
// ---------------------------------------------------------------------------

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

fn sha256(data: &[u8]) -> [u8; 32] {
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = Vec::with_capacity(data.len() + 72);
    msg.extend_from_slice(data);
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in msg.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for (slot, word_bytes) in w[..16].iter_mut().zip(chunk.as_chunks::<4>().0) {
            *slot = u32::from_be_bytes(*word_bytes);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA256_K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

fn hmac_sha256_multi(key: &[u8], parts: &[&[u8]]) -> [u8; 32] {
    let mut k_block = [0u8; 64];
    if key.len() > 64 {
        let hashed = sha256(key);
        k_block[..32].copy_from_slice(&hashed);
    } else {
        k_block[..key.len()].copy_from_slice(key);
    }
    let mut inner = Vec::with_capacity(64 + parts.iter().map(|p| p.len()).sum::<usize>());
    for b in k_block {
        inner.push(b ^ 0x36);
    }
    for p in parts {
        inner.extend_from_slice(p);
    }
    let inner_hash = sha256(&inner);
    let mut outer = [0u8; 96];
    for (o, k) in outer[..64].iter_mut().zip(k_block) {
        *o = k ^ 0x5c;
    }
    outer[64..].copy_from_slice(&inner_hash);
    sha256(&outer)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_discover_kernelspecs_priority_and_dedup() {
        let base = std::env::temp_dir().join(format!("rustcode_kspec_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let dir_high = base.join("high");
        let dir_low = base.join("low");
        std::fs::create_dir_all(dir_high.join("python3")).unwrap();
        std::fs::create_dir_all(dir_low.join("python3")).unwrap();
        std::fs::create_dir_all(dir_low.join("deno")).unwrap();

        std::fs::write(
            dir_high.join("python3").join("kernel.json"),
            r#"{"argv":["/venv/bin/python","-m","ipykernel_launcher","-f","{connection_file}"],"display_name":"Python 3 (venv)","language":"python"}"#,
        )
        .unwrap();
        std::fs::write(
            dir_low.join("python3").join("kernel.json"),
            r#"{"argv":["/usr/bin/python3"],"display_name":"System Python","language":"python"}"#,
        )
        .unwrap();
        std::fs::write(
            dir_low.join("deno").join("kernel.json"),
            r#"{"argv":["deno","jupyter"],"display_name":"Deno","language":"typescript"}"#,
        )
        .unwrap();

        let specs = discover_kernelspecs(&[dir_high, dir_low]);
        let py = specs.iter().find(|s| s.name == "python3").unwrap();
        assert_eq!(py.display_name, "Python 3 (venv)");
        assert!(specs.iter().any(|s| s.name == "deno" && s.language == "typescript"));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn test_connection_file_hmac_sha256_and_iopub_parsing() {
        let raw = r#"{
            "ip": "127.0.0.1",
            "transport": "tcp",
            "shell_port": 50001,
            "iopub_port": 50002,
            "stdin_port": 50003,
            "control_port": 50004,
            "hb_port": 50005,
            "key": "secret-key",
            "signature_scheme": "hmac-sha256"
        }"#;
        let cf = JupyterConnectionFile::from_json_str(raw).unwrap();
        assert_eq!(cf.shell_endpoint(), "tcp://127.0.0.1:50001");
        let sig = cf.sign_frames(&[b"{}", b"{}", b"{}", b"{}"]);
        assert_eq!(sig.len(), 64);
        assert_eq!(sig, cf.sign_frames(&[b"{}", b"{}", b"{}", b"{}"]));

        // RFC 4231 Test Case 2 vector check via hmac_sha256_multi: key="Jefe", data="what do ya want for nothing?"
        let vec_digest = hmac_sha256_multi(b"Jefe", &[b"what do ya want for nothing?"]);
        let vec_hex: String = vec_digest.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(
            vec_hex,
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );

        let stream = parse_iopub_message(&json!({
            "msg_type": "stream",
            "content": { "name": "stdout", "text": "hello\n" }
        }))
        .unwrap();
        assert_eq!(stream, CellOutput::stdout("hello\n"));

        let err = parse_iopub_message(&json!({
            "header": { "msg_type": "error" },
            "content": { "ename": "ValueError", "evalue": "bad", "traceback": ["line 1"] }
        }))
        .unwrap();
        assert_eq!(err, CellOutput::error("ValueError", "bad", vec!["line 1".to_string()]));
    }

    #[test]
    fn test_real_python_subprocess_kernel_state_rich_repr_and_restart() {
        if detect_python_runtime(None).is_none() {
            return;
        }
        let mut kernel = NotebookKernel::for_language("python");
        let mut c1 = NotebookCell::code("x = 20\nprint('hi', x)\nx + 22");
        let out1 = kernel.execute_cell(&mut c1);
        assert_eq!(c1.execution_count, Some(1));
        assert_eq!(out1[0].plain_text(), "hi 20\n");
        assert_eq!(out1[1].plain_text(), "42");

        // Persistent state across cells + rich HTML/SVG display()
        let mut c2 = NotebookCell::code(
            "display({'text/html': '<b>plot</b>', 'text/plain': 'plot'})\ndef double(v):\n    return v * 2\ndouble(x)",
        );
        let out2 = kernel.execute_cell(&mut c2);
        assert_eq!(c2.execution_count, Some(2));
        assert!(matches!(&out2[0], CellOutput::DisplayData { data, .. } if data.contains_key("text/html")));
        assert_eq!(out2[1].plain_text(), "40");

        // Exception produces Error with traceback
        let mut c3 = NotebookCell::code("1 / 0");
        let out3 = kernel.execute_cell(&mut c3);
        assert!(matches!(&out3[0], CellOutput::Error { ename, traceback, .. } if ename == "ZeroDivisionError" && !traceback.is_empty()));

        // Restart clears namespace and resets execution count
        kernel.restart();
        assert_eq!(kernel.execution_counter, 0);
        let mut c4 = NotebookCell::code("x");
        let out4 = kernel.execute_cell(&mut c4);
        assert!(matches!(&out4[0], CellOutput::Error { ename, .. } if ename == "NameError"));
        kernel.shutdown();
    }

    #[test]
    fn test_mock_kernel_backend_records_executions_and_errors_on_unknown_lang() {
        let mut mock = MockKernelBackend::new();
        mock.push_outputs(vec![CellOutput::stdout("ok\n")], ExecutionStatus::Ok);
        let mut k = NotebookKernel::with_backend(Box::new(mock));
        let mut c = NotebookCell::code("print('ok')");
        let outs = k.execute_cell(&mut c);
        assert_eq!(outs[0].plain_text(), "ok\n");
        assert_eq!(c.execution_count, Some(1));

        // Unknown language returns real KernelNotFoundError (no silent toy evaluator)
        let mut unknown = NotebookKernel::for_language("fortran99_nonexistent");
        let mut c2 = NotebookCell::code("1 + 1");
        let outs2 = unknown.execute_cell(&mut c2);
        assert!(matches!(&outs2[0], CellOutput::Error { ename, .. } if ename == "KernelNotFoundError"));
    }

    #[test]
    fn test_real_node_subprocess_kernel_state_and_restart() {
        if detect_node_runtime(None).is_none() {
            return;
        }
        let mut kernel = NotebookKernel::for_language("javascript");
        let mut c1 = NotebookCell::code("var total = 19; console.log('js-ok'); total + 23");
        let out1 = kernel.execute_cell(&mut c1);
        assert_eq!(out1[0].plain_text(), "js-ok\n");
        assert_eq!(out1[1].plain_text(), "42");

        let mut c2 = NotebookCell::code("total * 2");
        let out2 = kernel.execute_cell(&mut c2);
        assert_eq!(out2[0].plain_text(), "38");

        kernel.restart();
        let mut c3 = NotebookCell::code("typeof total");
        let out3 = kernel.execute_cell(&mut c3);
        assert_eq!(out3[0].plain_text(), "undefined");
        kernel.shutdown();
    }
}
