//! Transports that carry the tunnel byte stream: a child process's stdio
//! (`ssh`, `wsl.exe`, `docker exec`, local `rustcode-server --stdio`), a TCP socket,
//! or a TLS-encrypted TCP socket (`tokio-rustls`).

#![forbid(unsafe_code)]

use crate::protocol::RemoteError;
use crate::tls::{build_tls_connector, resolve_server_name, TlsClientConfig};
use crate::wsl::WslTransport;
use parking_lot::Mutex;
use std::any::Any;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, BufReader};
use tokio::process::{Child, Command};
use tokio::task::JoinHandle;

pub type BoxedReader = Box<dyn AsyncRead + Unpin + Send>;
pub type BoxedWriter = Box<dyn AsyncWrite + Unpin + Send>;

const STDERR_TAIL_LINES: usize = 40;

/// A program + arguments to spawn as the tunnel carrier.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CommandSpec {
    pub program: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
}

impl CommandSpec {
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

    pub fn env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.push((key.into(), value.into()));
        self
    }

    /// Human-readable command line (for logs / error messages).
    pub fn display(&self) -> String {
        std::iter::once(self.program.as_str())
            .chain(self.args.iter().map(String::as_str))
            .map(|a| {
                if a.contains(' ') {
                    format!("\"{a}\"")
                } else {
                    a.to_string()
                }
            })
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// How to reach a `rustcode-server`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransportSpec {
    /// Spawn a command whose stdin/stdout carry the tunnel.
    Command {
        spec: CommandSpec,
        description: String,
    },
    /// Launch `rustcode-server --stdio` inside a WSL distribution.
    Wsl(WslTransport),
    /// Connect to `rustcode-server --listen` over TCP (loopback / plaintext).
    Tcp {
        host: String,
        port: u16,
        connection_token: Option<String>,
    },
    /// Connect to `rustcode-server --listen` over TLS (`tokio-rustls`).
    Tls {
        host: String,
        port: u16,
        connection_token: Option<String>,
        tls: TlsClientConfig,
    },
}

impl TransportSpec {
    pub fn description(&self) -> String {
        match self {
            Self::Command { description, .. } => description.clone(),
            Self::Wsl(wsl) => format!("wsl {}", wsl.distro),
            Self::Tcp { host, port, .. } => format!("tcp {host}:{port}"),
            Self::Tls { host, port, .. } => format!("tls {host}:{port}"),
        }
    }
}

/// An open transport: the tunnel streams plus the carrier process (if any).
pub struct OpenedTransport {
    streams: Option<(BoxedReader, BoxedWriter)>,
    child: Option<Child>,
    stderr_tail: Arc<Mutex<VecDeque<String>>>,
    stderr_task: Option<JoinHandle<()>>,
    guards: Vec<Box<dyn Any + Send + Sync>>,
    pub connection_token: Option<String>,
    pub description: String,
}

impl std::fmt::Debug for OpenedTransport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenedTransport")
            .field("description", &self.description)
            .field("has_child", &self.child.is_some())
            .finish()
    }
}

impl OpenedTransport {
    /// Wrap already-connected streams (tests, in-process loopback).
    pub fn from_streams<R, W>(reader: R, writer: W, description: impl Into<String>) -> Self
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        Self {
            streams: Some((Box::new(reader), Box::new(writer))),
            child: None,
            stderr_tail: Arc::new(Mutex::new(VecDeque::new())),
            stderr_task: None,
            guards: Vec::new(),
            connection_token: None,
            description: description.into(),
        }
    }

    /// Attach an arbitrary RAII resource (e.g. an [`crate::ssh::SshAskpassBroker`] or temp
    /// wrapper cleanup guard) whose lifetime matches this transport.
    pub fn attach_guard<T: Any + Send + Sync + 'static>(&mut self, guard: T) {
        self.guards.push(Box::new(guard));
    }

    pub fn take_streams(&mut self) -> Option<(BoxedReader, BoxedWriter)> {
        self.streams.take()
    }

    pub fn stderr_tail(&self) -> Vec<String> {
        self.stderr_tail.lock().iter().cloned().collect()
    }

    /// Wait up to `timeout` for the background stderr reader to reach EOF, then return the
    /// captured tail lines. Returns immediately when there is no active stderr reader (e.g. TCP).
    pub async fn drain_stderr_tail(&mut self, timeout: Duration) -> Vec<String> {
        if let Some(mut task) = self.stderr_task.take() {
            let timed_out = tokio::time::timeout(timeout, &mut task).await.is_err();
            if timed_out {
                self.stderr_task = Some(task);
            }
        }
        self.stderr_tail()
    }

    pub fn child_id(&self) -> Option<u32> {
        self.child.as_ref().and_then(Child::id)
    }

    pub fn kill(&mut self) {
        if let Some(child) = self.child.as_mut() {
            let _ = child.start_kill();
        }
    }
}

impl Drop for OpenedTransport {
    fn drop(&mut self) {
        self.kill();
    }
}

/// Open a transport.
pub async fn open_transport(spec: &TransportSpec) -> Result<OpenedTransport, RemoteError> {
    match spec {
        TransportSpec::Command { spec, description } => spawn_command_transport(spec, description),
        TransportSpec::Wsl(wsl) => {
            let cmd = wsl.server_command_spec()?;
            spawn_command_transport(&cmd, &format!("wsl {}", wsl.distro))
        }
        TransportSpec::Tcp {
            host,
            port,
            connection_token,
        } => {
            let stream = tokio::net::TcpStream::connect((host.as_str(), *port))
                .await
                .map_err(|e| {
                    RemoteError::new(
                        RemoteError::UNAVAILABLE,
                        format!("cannot connect to {host}:{port}: {e}"),
                    )
                })?;
            let _ = stream.set_nodelay(true);
            let (r, w) = stream.into_split();
            let mut opened = OpenedTransport::from_streams(r, w, format!("tcp {host}:{port}"));
            opened.connection_token = connection_token.clone();
            Ok(opened)
        }
        TransportSpec::Tls {
            host,
            port,
            connection_token,
            tls,
        } => {
            let connector = build_tls_connector(tls)?;
            let server_name = resolve_server_name(host, tls.server_name_override.as_deref())?;
            let tcp = tokio::net::TcpStream::connect((host.as_str(), *port))
                .await
                .map_err(|e| {
                    RemoteError::new(
                        RemoteError::UNAVAILABLE,
                        format!("cannot connect to {host}:{port}: {e}"),
                    )
                })?;
            let _ = tcp.set_nodelay(true);
            let tls_stream = connector.connect(server_name, tcp).await.map_err(|e| {
                RemoteError::new(
                    RemoteError::UNAUTHORIZED,
                    format!("TLS handshake with {host}:{port} failed: {e}"),
                )
            })?;
            let (r, w) = tokio::io::split(tls_stream);
            let mut opened = OpenedTransport::from_streams(r, w, format!("tls {host}:{port}"));
            opened.connection_token = connection_token.clone();
            Ok(opened)
        }
    }
}

fn spawn_command_transport(
    spec: &CommandSpec,
    description: &str,
) -> Result<OpenedTransport, RemoteError> {
    let mut cmd = Command::new(&spec.program);
    cmd.args(&spec.args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    for (k, v) in &spec.env {
        cmd.env(k, v);
    }
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd.spawn().map_err(|e| {
        RemoteError::new(
            RemoteError::UNAVAILABLE,
            format!("failed to start '{}': {e}", spec.display()),
        )
    })?;
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| RemoteError::internal("transport stdin unavailable"))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| RemoteError::internal("transport stdout unavailable"))?;
    let stderr_tail = Arc::new(Mutex::new(VecDeque::new()));
    let stderr_task = child
        .stderr
        .take()
        .map(|stderr| spawn_stderr_reader(stderr, Arc::clone(&stderr_tail)));
    Ok(OpenedTransport {
        streams: Some((Box::new(stdout), Box::new(stdin))),
        child: Some(child),
        stderr_tail,
        stderr_task,
        guards: Vec::new(),
        connection_token: None,
        description: description.to_string(),
    })
}

fn spawn_stderr_reader<R>(stderr: R, tail: Arc<Mutex<VecDeque<String>>>) -> JoinHandle<()>
where
    R: AsyncRead + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        let mut lines = BufReader::new(stderr).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let mut guard = tail.lock();
            if guard.len() >= STDERR_TAIL_LINES {
                guard.pop_front();
            }
            guard.push_back(line);
        }
    })
}

/// Executable name of the server for the current platform.
pub fn server_binary_name() -> &'static str {
    if cfg!(windows) {
        "rustcode-server.exe"
    } else {
        "rustcode-server"
    }
}

/// Locate the local `rustcode-server` binary: `$RUSTCODE_SERVER_BIN`, next to the
/// running executable (or its parent, for `deps/` test binaries), then `PATH`.
pub fn locate_server_binary() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("RUSTCODE_SERVER_BIN").map(PathBuf::from) {
        if p.is_file() {
            return Some(p);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        let mut dir = exe.parent().map(Path::to_path_buf);
        for _ in 0..2 {
            if let Some(d) = dir.clone() {
                let candidate = d.join(server_binary_name());
                if candidate.is_file() {
                    return Some(candidate);
                }
                dir = d.parent().map(Path::to_path_buf);
            }
        }
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|d| d.join(server_binary_name()))
        .find(|p| p.is_file())
}

/// Spec that launches a local `rustcode-server --stdio` (loopback remote).
pub fn local_server_spec(server_binary: &Path, extra_args: &[String]) -> TransportSpec {
    TransportSpec::Command {
        spec: CommandSpec::new(server_binary.display().to_string())
            .arg("--stdio")
            .args(extra_args.iter().cloned()),
        description: "local rustcode-server".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_spec_display_quotes_spaces() {
        let spec = CommandSpec::new("ssh").arg("-T").arg("my host");
        assert_eq!(spec.display(), "ssh -T \"my host\"");
    }

    #[test]
    fn local_server_spec_uses_stdio() {
        let spec = local_server_spec(
            Path::new("/opt/rustcode-server"),
            &["--node".into(), "/n".into()],
        );
        match spec {
            TransportSpec::Command { spec, .. } => {
                assert_eq!(spec.args, vec!["--stdio", "--node", "/n"]);
            }
            _ => panic!("expected command transport"),
        }
    }

    #[tokio::test]
    async fn failing_command_reports_unavailable() {
        let spec = TransportSpec::Command {
            spec: CommandSpec::new("rustcode-definitely-missing-binary-xyz"),
            description: "missing".into(),
        };
        let err = open_transport(&spec).await.unwrap_err();
        assert_eq!(err.code, RemoteError::UNAVAILABLE);
    }

    #[tokio::test]
    async fn tcp_connect_failure_reports_unavailable() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let err = open_transport(&TransportSpec::Tcp {
            host: "127.0.0.1".into(),
            port,
            connection_token: None,
        })
        .await
        .unwrap_err();
        assert_eq!(err.code, RemoteError::UNAVAILABLE);
    }

    #[tokio::test]
    async fn drain_stderr_tail_waits_for_eof_and_bounds_open_stream() {
        use tokio::io::AsyncWriteExt;

        let (r_stream, w_stream) = tokio::io::duplex(16);
        let (mut stderr_tx, stderr_rx) = tokio::io::duplex(256);
        let stderr_tail = Arc::new(Mutex::new(VecDeque::new()));
        let stderr_task = Some(spawn_stderr_reader(stderr_rx, Arc::clone(&stderr_tail)));
        let mut transport = OpenedTransport {
            streams: Some((Box::new(r_stream), Box::new(w_stream))),
            child: None,
            stderr_tail,
            stderr_task,
            guards: Vec::new(),
            connection_token: None,
            description: "test".into(),
        };

        let started = std::time::Instant::now();
        assert!(transport
            .drain_stderr_tail(Duration::from_millis(50))
            .await
            .is_empty());
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(transport.stderr_task.is_some());

        stderr_tx
            .write_all(b"denied-host: Permission denied (publickey).\n")
            .await
            .unwrap();
        drop(stderr_tx);
        let drained = transport.drain_stderr_tail(Duration::from_secs(2)).await;
        assert_eq!(
            drained,
            vec!["denied-host: Permission denied (publickey)."]
        );
        assert!(transport.stderr_task.is_none());
        assert_eq!(
            transport.drain_stderr_tail(Duration::from_secs(2)).await,
            vec!["denied-host: Permission denied (publickey)."]
        );
    }
}
