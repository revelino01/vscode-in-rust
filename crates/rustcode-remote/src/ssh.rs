//! Remote-SSH: OpenSSH client command construction, interactive `SSH_ASKPASS` authentication
//! & host-key verification, `ControlMaster` socket reuse, cross-OS/cross-arch `rustcode-server`
//! release download & atomic install (POSIX `sh` and Windows OpenSSH PowerShell), and full
//! OpenSSH config parsing wired through the verbatim lifted [`crate::ssh_config`] engine.

use crate::authority::RemoteAuthority;
use crate::mux::BoxFuture;
use crate::protocol::RemoteError;
use crate::ssh_config::{
    list_ssh_host_aliases, match_ssh_wildcard, resolve_ssh_host_config, SshResolvedConfig,
};
use crate::tls::{
    constant_time_token_eq, generate_connection_token, normalize_sha256_fingerprint, sha256_hex,
};
use crate::transport::{CommandSpec, TransportSpec};
use base64::engine::general_purpose::STANDARD as B64_STD;
use base64::Engine;
use flate2::read::GzDecoder;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::io::{BufRead, BufReader, Cursor, Read, Write};
use std::net::SocketAddr;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

/// Default install location of the server on the remote host.
pub const DEFAULT_REMOTE_INSTALL_DIR: &str = "~/.rustcode-server";

/// Maximum `Include` recursion depth in `~/.ssh/config`.
pub const MAX_INCLUDE_DEPTH: usize = 8;

/// Maximum byte length allowed for a Unix `ControlPath` socket (stays strictly under the
/// 104-byte `sun_path` limit on macOS/BSD and 108-byte limit on Linux).
pub const MAX_UNIX_CONTROL_PATH_BYTES: usize = 96;

/// Maximum extracted `rustcode-server` binary size accepted from a release archive (256 MiB).
pub const MAX_SERVER_BINARY_BYTES: u64 = 256 * 1024 * 1024;
/// Maximum total decompressed bytes read from a `.tar.gz` server release archive.
const MAX_SERVER_ARCHIVE_DECOMPRESSED_BYTES: u64 = MAX_SERVER_BINARY_BYTES + 64 * 1024 * 1024;

/// Default GitHub Releases download base URL for `rustcode-server` artifacts.
pub const DEFAULT_SERVER_RELEASE_BASE_URL: &str =
    "https://github.com/rustcode/rustcode/releases/download";

/// Environment variables passed to `rustcode-server --ssh-askpass`.
pub const ENV_ASKPASS_ADDR: &str = "RUSTCODE_ASKPASS_ADDR";
pub const ENV_ASKPASS_TOKEN: &str = "RUSTCODE_ASKPASS_TOKEN";

/// Configuration for OpenSSH `ControlMaster` connection multiplexing (skipped on Windows OpenSSH
/// where Unix control sockets are unsupported).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ControlMasterConfig {
    pub enabled: bool,
    /// OpenSSH `ControlPersist` value (e.g. `"10m"`, `"600"`, `"yes"`).
    pub persist: String,
    /// Optional base directory for control sockets; falls back to `XDG_RUNTIME_DIR` (if set and
    /// short enough) and then `/tmp` if the resulting path would exceed [`MAX_UNIX_CONTROL_PATH_BYTES`].
    pub socket_dir: Option<PathBuf>,
}

impl Default for ControlMasterConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            persist: "10m".to_string(),
            socket_dir: None,
        }
    }
}

/// Compute a short, collision-resistant SHA-256 Unix `ControlPath` socket path that always fits
/// strictly within [`MAX_UNIX_CONTROL_PATH_BYTES`] (96 bytes < 104-byte `sun_path` limit).
pub fn compute_control_socket_path_for_unix(
    destination: &str,
    port: Option<u16>,
    socket_dir: Option<&Path>,
) -> PathBuf {
    let xdg_runtime_dir = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    compute_control_socket_path_for_unix_with_runtime(
        destination,
        port,
        socket_dir,
        xdg_runtime_dir.as_deref(),
    )
}

fn compute_control_socket_path_for_unix_with_runtime(
    destination: &str,
    port: Option<u16>,
    socket_dir: Option<&Path>,
    xdg_runtime_dir: Option<&Path>,
) -> PathBuf {
    let key = format!("{destination}:{}", port.unwrap_or(22));
    let digest = sha256_hex(key.as_bytes());
    let file_name = format!("rc-{}.sock", &digest[..16]);

    let candidates: Vec<&Path> = socket_dir
        .into_iter()
        .chain(xdg_runtime_dir.filter(|p| !p.as_os_str().is_empty()))
        .chain(std::iter::once(Path::new("/tmp")))
        .collect();

    for dir in candidates {
        let base = dir.to_string_lossy().replace('\\', "/");
        let base = base.trim_end_matches('/');
        if base.is_empty() {
            continue;
        }
        let joined = format!("{base}/{file_name}");
        if joined.len() <= MAX_UNIX_CONTROL_PATH_BYTES {
            return PathBuf::from(joined);
        }
    }
    PathBuf::from(format!("/tmp/{file_name}"))
}

/// Compute a `ControlPath` for the current host OS (`None` on Windows OpenSSH where Unix control
/// sockets are unsupported).
pub fn compute_control_socket_path(
    destination: &str,
    port: Option<u16>,
    socket_dir: Option<&Path>,
) -> Option<PathBuf> {
    if cfg!(windows) {
        return None;
    }
    Some(compute_control_socket_path_for_unix(
        destination,
        port,
        socket_dir,
    ))
}

/// Parsed OpenSSH host-key verification prompt details.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostKeyChallenge {
    pub host: String,
    pub address: Option<String>,
    pub key_type: String,
    pub fingerprint: String,
    pub raw_prompt: String,
}

/// User decision for an unknown SSH host key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum HostKeyDecision {
    /// Answer `yes` so OpenSSH records the host key in `known_hosts` and proceeds.
    Accept,
    /// Answer `no` so OpenSSH rejects the connection without modifying `known_hosts`.
    Reject,
    /// Abort the prompt (non-zero askpass exit).
    Cancel,
}

/// Classification of an interactive OpenSSH `SSH_ASKPASS` prompt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SshAuthPromptKind {
    Password,
    KeyPassphrase { key_path: Option<String> },
    KeyboardInteractive,
    HostKeyVerification(HostKeyChallenge),
}

/// Prompt delivered to [`SshAuthPrompter`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SshAuthPrompt {
    pub kind: SshAuthPromptKind,
    pub message: String,
    pub echo: bool,
}

/// Answer returned by [`SshAuthPrompter`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SshAuthResponse {
    Secret(String),
    HostKey(HostKeyDecision),
    Cancel,
}

/// Interactive authentication callback used by SSH connections via `SSH_ASKPASS`.
pub trait SshAuthPrompter: Send + Sync {
    fn prompt(&self, request: SshAuthPrompt) -> BoxFuture<SshAuthResponse>;
}

/// Parse an OpenSSH `SSH_ASKPASS` prompt string into a structured [`SshAuthPrompt`].
pub fn parse_ssh_askpass_prompt(raw: &str) -> SshAuthPrompt {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();

    // Host-key verification prompt:
    // "The authenticity of host 'example.com (1.2.3.4)' can't be established.\n
    //  ED25519 key fingerprint is SHA256:abcdef...\n
    //  Are you sure you want to continue connecting (yes/no/[fingerprint])?"
    if lower.contains("authenticity of host")
        || (lower.contains("key fingerprint") && lower.contains("continue connecting"))
    {
        let (host, address) = extract_host_and_address(trimmed);
        let (key_type, fingerprint) = extract_key_fingerprint(trimmed);
        return SshAuthPrompt {
            kind: SshAuthPromptKind::HostKeyVerification(HostKeyChallenge {
                host,
                address,
                key_type,
                fingerprint,
                raw_prompt: trimmed.to_string(),
            }),
            message: trimmed.to_string(),
            echo: true,
        };
    }

    // Key passphrase prompt: "Enter passphrase for key '/home/me/.ssh/id_ed25519':"
    if lower.contains("passphrase for") {
        let key_path = extract_single_quoted(trimmed).map(str::to_string);
        return SshAuthPrompt {
            kind: SshAuthPromptKind::KeyPassphrase { key_path },
            message: trimmed.to_string(),
            echo: false,
        };
    }

    // 2FA / keyboard-interactive prompts
    if lower.contains("verification code")
        || lower.contains("one-time")
        || lower.contains("otp")
        || lower.contains("two-factor")
        || lower.contains("2fa")
        || lower.contains("authenticator")
        || lower.contains("token code")
        || lower.contains("passcode")
        || lower.contains("duo")
    {
        return SshAuthPrompt {
            kind: SshAuthPromptKind::KeyboardInteractive,
            message: trimmed.to_string(),
            echo: false,
        };
    }

    // Default password prompt (e.g. "user@host's password:")
    SshAuthPrompt {
        kind: SshAuthPromptKind::Password,
        message: trimmed.to_string(),
        echo: false,
    }
}

fn extract_single_quoted(text: &str) -> Option<&str> {
    let start = text.find('\'')?;
    let rest = &text[start + 1..];
    let end = rest.find('\'')?;
    Some(&rest[..end])
}

fn extract_host_and_address(text: &str) -> (String, Option<String>) {
    let Some(quoted) = extract_single_quoted(text) else {
        return ("unknown".to_string(), None);
    };
    if let Some((host_part, tail)) = quoted.split_once(" (") {
        let addr = tail.trim_end_matches(')').trim();
        (
            host_part.trim().to_string(),
            (!addr.is_empty()).then(|| addr.to_string()),
        )
    } else {
        (quoted.trim().to_string(), None)
    }
}

fn extract_key_fingerprint(text: &str) -> (String, String) {
    for line in text.lines() {
        let line = line.trim();
        if let Some((left, right)) = line.split_once("key fingerprint is ") {
            let key_type = left.trim().to_string();
            let fp = right.trim().trim_end_matches('.').trim().to_string();
            return (
                if key_type.is_empty() {
                    "UNKNOWN".to_string()
                } else {
                    key_type
                },
                fp,
            );
        }
    }
    ("UNKNOWN".to_string(), String::new())
}

/// Convert a [`SshAuthResponse`] into the single-line stdout text expected by OpenSSH `SSH_ASKPASS`.
/// Returns `None` when cancelled or when a secret contains unsafe newline/NUL characters.
pub fn format_askpass_answer(
    kind: &SshAuthPromptKind,
    response: &SshAuthResponse,
) -> Option<String> {
    match (kind, response) {
        (SshAuthPromptKind::HostKeyVerification(_), SshAuthResponse::HostKey(decision)) => {
            match decision {
                HostKeyDecision::Accept => Some("yes".to_string()),
                HostKeyDecision::Reject => Some("no".to_string()),
                HostKeyDecision::Cancel => None,
            }
        }
        (SshAuthPromptKind::HostKeyVerification(_), SshAuthResponse::Secret(s)) => {
            let trimmed = s.trim();
            if trimmed.eq_ignore_ascii_case("yes") || trimmed.eq_ignore_ascii_case("no") {
                Some(trimmed.to_ascii_lowercase())
            } else {
                None
            }
        }
        (_, SshAuthResponse::Secret(secret)) => {
            if secret.contains(['\r', '\n', '\0']) {
                None
            } else {
                Some(secret.clone())
            }
        }
        (_, SshAuthResponse::Cancel | SshAuthResponse::HostKey(_)) => None,
    }
}

/// A validated OpenSSH `known_hosts` record (`<host> <key_type> <base64_key>`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownHostEntry {
    pub host: String,
    pub key_type: String,
    pub public_key_base64: String,
}

/// Atomically append `entry` to `known_hosts_path` if not already present, only after explicit
/// user confirmation. Rejects newline/NUL/whitespace injection in every field.
pub fn append_known_host_entry(
    known_hosts_path: &Path,
    entry: &KnownHostEntry,
) -> Result<bool, RemoteError> {
    for (label, val) in [
        ("host", entry.host.as_str()),
        ("key_type", entry.key_type.as_str()),
        ("public_key", entry.public_key_base64.as_str()),
    ] {
        if val.is_empty()
            || val.contains(['\r', '\n', '\0', ' ', '\t'])
            || val.starts_with('#')
        {
            return Err(RemoteError::invalid_params(format!(
                "invalid known_hosts {label}"
            )));
        }
    }
    let line = format!(
        "{} {} {}",
        entry.host, entry.key_type, entry.public_key_base64
    );
    let existing = match std::fs::read_to_string(known_hosts_path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(RemoteError::from_io(&e, "read known_hosts")),
    };
    if existing.lines().any(|l| l.trim() == line) {
        return Ok(false);
    }
    if let Some(parent) = known_hosts_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| RemoteError::from_io(&e, "create .ssh directory"))?;
    }
    let mut updated = existing;
    if !updated.is_empty() && !updated.ends_with('\n') {
        updated.push('\n');
    }
    updated.push_str(&line);
    updated.push('\n');

    let mut nonce = [0u8; 6];
    let _ = getrandom::getrandom(&mut nonce);
    let tmp = known_hosts_path.with_extension(format!(
        "tmp.{}",
        crate::authority::hex_encode(&nonce)
    ));
    std::fs::write(&tmp, updated.as_bytes())
        .map_err(|e| RemoteError::from_io(&e, "write temporary known_hosts"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    }
    if let Err(e) = std::fs::rename(&tmp, known_hosts_path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(RemoteError::from_io(&e, "replace known_hosts"));
    }
    Ok(true)
}

#[derive(Serialize, Deserialize)]
struct AskpassWireRequest {
    token: String,
    prompt: String,
}

#[derive(Serialize, Deserialize)]
struct AskpassWireResponse {
    ok: bool,
    answer: Option<String>,
}

/// Authenticated loopback IPC broker answering `SSH_ASKPASS` requests from `ssh` via
/// [`SshAuthPrompter`]. Stops listening automatically when dropped.
pub struct SshAskpassBroker {
    addr: SocketAddr,
    token: String,
    task: JoinHandle<()>,
}

impl std::fmt::Debug for SshAskpassBroker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SshAskpassBroker")
            .field("addr", &self.addr)
            .finish()
    }
}

impl Drop for SshAskpassBroker {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl SshAskpassBroker {
    /// Start listening on `127.0.0.1:0` with a fresh 256-bit CSPRNG session token.
    pub async fn start(prompter: Arc<dyn SshAuthPrompter>) -> Result<Self, RemoteError> {
        let token = generate_connection_token()?;
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .await
            .map_err(|e| RemoteError::from_io(&e, "bind SSH askpass broker"))?;
        let addr = listener
            .local_addr()
            .map_err(|e| RemoteError::from_io(&e, "askpass broker local_addr"))?;
        let expected_token = token.clone();
        let task = tokio::spawn(async move {
            loop {
                let Ok((stream, _peer)) = listener.accept().await else {
                    break;
                };
                let expected = expected_token.clone();
                let prompter = Arc::clone(&prompter);
                tokio::spawn(async move {
                    let (r, mut w) = stream.into_split();
                    let mut reader = tokio::io::BufReader::new(r.take(65_537));
                    let mut line = String::new();
                    if reader.read_line(&mut line).await.is_err() || line.len() > 64 * 1024 {
                        return;
                    }
                    let resp = match serde_json::from_str::<AskpassWireRequest>(&line) {
                        Ok(req) if constant_time_token_eq(&req.token, &expected) => {
                            let parsed = parse_ssh_askpass_prompt(&req.prompt);
                            let answer_raw = prompter.prompt(parsed.clone()).await;
                            match format_askpass_answer(&parsed.kind, &answer_raw) {
                                Some(ans) => AskpassWireResponse {
                                    ok: true,
                                    answer: Some(ans),
                                },
                                None => AskpassWireResponse {
                                    ok: false,
                                    answer: None,
                                },
                            }
                        }
                        _ => AskpassWireResponse {
                            ok: false,
                            answer: None,
                        },
                    };
                    if let Ok(encoded) = serde_json::to_string(&resp) {
                        let _ = w.write_all(encoded.as_bytes()).await;
                        let _ = w.write_all(b"\n").await;
                        let _ = w.shutdown().await;
                    }
                });
            }
        });
        Ok(Self { addr, token, task })
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Environment variables enabling `SSH_ASKPASS` (`SSH_ASKPASS_REQUIRE=force`) using
    /// `helper_program` (typically `rustcode-server` invoked via wrapper or direct shim).
    pub fn env_vars(&self, helper_program: &Path) -> Vec<(String, String)> {
        vec![
            (
                "SSH_ASKPASS".to_string(),
                helper_program.display().to_string(),
            ),
            ("SSH_ASKPASS_REQUIRE".to_string(), "force".to_string()),
            // Fallback for OpenSSH < 8.4 which requires DISPLAY alongside SSH_ASKPASS.
            ("DISPLAY".to_string(), "rustcode:0".to_string()),
            (ENV_ASKPASS_ADDR.to_string(), self.addr.to_string()),
            (ENV_ASKPASS_TOKEN.to_string(), self.token.clone()),
        ]
    }
}

/// Create a tiny single-file executable wrapper invoking `server_binary --ssh-askpass "$1"`,
/// because OpenSSH executes `SSH_ASKPASS` as a single executable path with the prompt as argv[1].
pub fn write_askpass_wrapper(
    dir: &Path,
    server_binary: &Path,
) -> Result<PathBuf, RemoteError> {
    std::fs::create_dir_all(dir)
        .map_err(|e| RemoteError::from_io(&e, "create askpass wrapper dir"))?;
    #[cfg(windows)]
    {
        let path = dir.join("rustcode-ssh-askpass.cmd");
        let exe = server_binary.display().to_string().replace('"', "");
        let content = format!("@echo off\r\n\"{exe}\" --ssh-askpass %*\r\n");
        std::fs::write(&path, content.as_bytes())
            .map_err(|e| RemoteError::from_io(&e, "write askpass cmd wrapper"))?;
        Ok(path)
    }
    #[cfg(not(windows))]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
        let path = dir.join("rustcode-ssh-askpass.sh");
        let content = format!(
            "#!/bin/sh\nexec {} --ssh-askpass \"$1\"\n",
            shell_quote(&server_binary.display().to_string())
        );
        std::fs::write(&path, content.as_bytes())
            .map_err(|e| RemoteError::from_io(&e, "write askpass sh wrapper"))?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| RemoteError::from_io(&e, "chmod askpass sh wrapper"))?;
        Ok(path)
    }
}

/// Client side executed by `rustcode-server --ssh-askpass <prompt>`.
/// Reads `$RUSTCODE_ASKPASS_ADDR` and `$RUSTCODE_ASKPASS_TOKEN` (never passed in argv),
/// queries the local broker, prints the answer on stdout, and returns exit code 0 (or 1 on cancel).
pub fn run_askpass_helper(prompt: &str) -> i32 {
    let Ok(addr) = std::env::var(ENV_ASKPASS_ADDR) else {
        eprintln!("missing {ENV_ASKPASS_ADDR}");
        return 1;
    };
    let Ok(token) = std::env::var(ENV_ASKPASS_TOKEN) else {
        eprintln!("missing {ENV_ASKPASS_TOKEN}");
        return 1;
    };
    match query_askpass_broker(&addr, &token, prompt) {
        Ok(Some(answer)) => {
            let mut out = std::io::stdout().lock();
            if writeln!(out, "{answer}").is_ok() && out.flush().is_ok() {
                0
            } else {
                1
            }
        }
        Ok(None) | Err(_) => 1,
    }
}

/// Send a single authenticated askpass prompt request to `addr`.
pub fn query_askpass_broker(
    addr: &str,
    token: &str,
    prompt: &str,
) -> Result<Option<String>, RemoteError> {
    let mut stream = std::net::TcpStream::connect(addr)
        .map_err(|e| RemoteError::from_io(&e, "connect to SSH askpass broker"))?;
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(120)));
    let _ = stream.set_write_timeout(Some(std::time::Duration::from_secs(5)));
    let req = AskpassWireRequest {
        token: token.to_string(),
        prompt: prompt.to_string(),
    };
    let line = serde_json::to_string(&req).map_err(|e| RemoteError::internal(e.to_string()))?;
    stream
        .write_all(line.as_bytes())
        .and_then(|_| stream.write_all(b"\n"))
        .and_then(|_| stream.flush())
        .map_err(|e| RemoteError::from_io(&e, "send askpass request"))?;
    let mut reader = BufReader::new(stream);
    let mut resp_line = String::new();
    reader
        .read_line(&mut resp_line)
        .map_err(|e| RemoteError::from_io(&e, "read askpass response"))?;
    let resp: AskpassWireResponse = serde_json::from_str(&resp_line)
        .map_err(|e| RemoteError::new(RemoteError::PROTOCOL, format!("bad askpass reply: {e}")))?;
    if resp.ok {
        Ok(resp.answer)
    } else {
        Ok(None)
    }
}

/// A resolved SSH destination.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshTarget {
    /// Host alias or hostname passed to `ssh` (aliases are resolved by OpenSSH itself).
    pub host: String,
    pub user: Option<String>,
    pub port: Option<u16>,
    pub identity_file: Option<PathBuf>,
    pub config_file: Option<PathBuf>,
    /// Extra `-o Key=Value` options.
    pub options: Vec<String>,
    /// `ssh` executable (`$RUSTCODE_SSH_BIN` or `ssh`).
    pub ssh_binary: String,
    /// Disable interactive prompts (`BatchMode=yes`). Set to `false` when an interactive
    /// [`SshAuthPrompter`] + `SSH_ASKPASS` broker is configured.
    pub batch_mode: bool,
    pub connect_timeout_secs: u32,
    /// Optional `ControlMaster` / `ControlPath` / `ControlPersist` multiplexing settings.
    pub control_master: Option<ControlMasterConfig>,
    /// Optional `StrictHostKeyChecking` override (only `"ask"` or `"yes"` is set automatically;
    /// RustCode never disables host-key verification on its own).
    pub strict_host_key_checking: Option<String>,
    /// Environment variables attached to spawned `ssh` commands (e.g. `SSH_ASKPASS`).
    pub env: Vec<(String, String)>,
}

impl SshTarget {
    pub fn new(host: impl Into<String>) -> Self {
        Self {
            host: host.into(),
            user: None,
            port: None,
            identity_file: None,
            config_file: None,
            options: Vec::new(),
            ssh_binary: std::env::var("RUSTCODE_SSH_BIN")
                .ok()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "ssh".to_string()),
            batch_mode: true,
            connect_timeout_secs: 15,
            control_master: None,
            strict_host_key_checking: None,
            env: Vec::new(),
        }
    }

    pub fn from_authority(authority: &RemoteAuthority) -> Option<Self> {
        match authority {
            RemoteAuthority::SshRemote { host, user, port } => {
                let mut t = Self::new(host.clone());
                t.user = user.clone();
                t.port = *port;
                Some(t)
            }
            _ => None,
        }
    }

    /// Enable interactive `SSH_ASKPASS` authentication (`BatchMode` disabled, strict host-key
    /// prompting enabled via `StrictHostKeyChecking=ask`).
    pub fn enable_interactive_askpass(&mut self, askpass_env: Vec<(String, String)>) {
        self.batch_mode = false;
        if self.strict_host_key_checking.is_none() {
            self.strict_host_key_checking = Some("ask".to_string());
        }
        self.env.retain(|(k, _)| {
            !matches!(
                k.as_str(),
                "SSH_ASKPASS" | "SSH_ASKPASS_REQUIRE" | "DISPLAY" | ENV_ASKPASS_ADDR | ENV_ASKPASS_TOKEN
            )
        });
        self.env.extend(askpass_env);
    }

    /// `[user@]host`
    pub fn destination(&self) -> String {
        match &self.user {
            Some(u) => format!("{u}@{}", self.host),
            None => self.host.clone(),
        }
    }

    fn has_option_prefix(&self, key_lower: &str) -> bool {
        self.options.iter().any(|opt| {
            opt.split(['=', ' ', '\t'])
                .next()
                .is_some_and(|k| k.eq_ignore_ascii_case(key_lower))
        })
    }

    /// Arguments that precede the destination.
    pub fn base_args(&self) -> Vec<String> {
        let mut args = vec!["-T".to_string()];
        if self.batch_mode {
            args.push("-o".into());
            args.push("BatchMode=yes".into());
        } else if let Some(strict) = &self.strict_host_key_checking {
            if !self.has_option_prefix("stricthostkeychecking") {
                args.push("-o".into());
                args.push(format!("StrictHostKeyChecking={strict}"));
            }
        }
        args.push("-o".into());
        args.push(format!("ConnectTimeout={}", self.connect_timeout_secs));
        args.push("-o".into());
        args.push("ServerAliveInterval=15".into());
        if let Some(cm) = self.control_master.as_ref().filter(|c| c.enabled) {
            if let Some(sock) = compute_control_socket_path(
                &self.destination(),
                self.port,
                cm.socket_dir.as_deref(),
            ) {
                if !self.has_option_prefix("controlmaster") {
                    args.push("-o".into());
                    args.push("ControlMaster=auto".into());
                }
                if !self.has_option_prefix("controlpath") {
                    args.push("-o".into());
                    args.push(format!("ControlPath={}", sock.display()));
                }
                if !cm.persist.is_empty() && !self.has_option_prefix("controlpersist") {
                    args.push("-o".into());
                    args.push(format!("ControlPersist={}", cm.persist));
                }
            }
        }
        if let Some(port) = self.port {
            args.push("-p".into());
            args.push(port.to_string());
        }
        if let Some(id) = &self.identity_file {
            args.push("-i".into());
            args.push(id.display().to_string());
        }
        if let Some(cfg) = &self.config_file {
            args.push("-F".into());
            args.push(cfg.display().to_string());
        }
        for opt in &self.options {
            args.push("-o".into());
            args.push(opt.clone());
        }
        args
    }

    /// `ssh <base args> <destination> -- <remote command>`
    pub fn command_for(&self, remote_command: &str) -> CommandSpec {
        let mut spec = CommandSpec::new(self.ssh_binary.clone())
            .args(self.base_args())
            .arg(self.destination())
            .arg("--")
            .arg(remote_command);
        spec.env = self.env.clone();
        spec
    }

    /// Tunnel transport: run the remote server in `--stdio` mode over this SSH session.
    pub fn transport(&self, server_command: &str) -> TransportSpec {
        TransportSpec::Command {
            spec: self.command_for(server_command),
            description: format!("ssh {}", self.destination()),
        }
    }
}

/// POSIX single-quote a word for a remote `sh` command line. A leading `~/` is kept
/// outside the quotes so the remote shell still expands it.
pub fn shell_quote(word: &str) -> String {
    if !word.is_empty()
        && word
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_./=:,+@%".contains(&b))
    {
        return word.to_string();
    }
    if let Some(rest) = word.strip_prefix("~/") {
        return format!("~/{}", shell_quote(rest));
    }
    format!("'{}'", word.replace('\'', r"'\''"))
}

/// PowerShell single-quote a string (escaping `'` as `''`).
pub fn powershell_single_quote(word: &str) -> String {
    format!("'{}'", word.replace('\'', "''"))
}

/// Encode a PowerShell script as UTF-16LE base64 for `powershell -EncodedCommand`.
pub fn powershell_encoded_command(script: &str) -> String {
    let mut utf16 = Vec::with_capacity(script.len() * 2);
    for unit in script.encode_utf16() {
        utf16.extend_from_slice(&unit.to_le_bytes());
    }
    B64_STD.encode(utf16)
}

/// Wrap a PowerShell script for safe execution over Windows OpenSSH regardless of default shell
/// (`cmd.exe` or `powershell.exe`).
pub fn powershell_command_line(script: &str) -> String {
    format!(
        "powershell -NoProfile -NonInteractive -ExecutionPolicy Bypass -EncodedCommand {}",
        powershell_encoded_command(script)
    )
}

// ---------------------------------------------------------------------------
// Cross-OS / cross-arch rustcode-server release download & install bootstrap
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RemoteOs {
    Linux,
    Darwin,
    Windows,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RemoteArch {
    X86_64,
    Aarch64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RemoteLibc {
    Gnu,
    Musl,
}

/// Supported cross-OS / cross-arch remote server target (`x86_64`/`aarch64` x
/// `linux-gnu`/`linux-musl`/`darwin`/`windows`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemotePlatform {
    pub os: RemoteOs,
    pub arch: RemoteArch,
    pub libc: Option<RemoteLibc>,
}

/// All 8 supported prebuilt `rustcode-server` release matrix platforms.
pub const SUPPORTED_SERVER_PLATFORMS: [RemotePlatform; 8] = [
    RemotePlatform {
        os: RemoteOs::Linux,
        arch: RemoteArch::X86_64,
        libc: Some(RemoteLibc::Gnu),
    },
    RemotePlatform {
        os: RemoteOs::Linux,
        arch: RemoteArch::Aarch64,
        libc: Some(RemoteLibc::Gnu),
    },
    RemotePlatform {
        os: RemoteOs::Linux,
        arch: RemoteArch::X86_64,
        libc: Some(RemoteLibc::Musl),
    },
    RemotePlatform {
        os: RemoteOs::Linux,
        arch: RemoteArch::Aarch64,
        libc: Some(RemoteLibc::Musl),
    },
    RemotePlatform {
        os: RemoteOs::Darwin,
        arch: RemoteArch::X86_64,
        libc: None,
    },
    RemotePlatform {
        os: RemoteOs::Darwin,
        arch: RemoteArch::Aarch64,
        libc: None,
    },
    RemotePlatform {
        os: RemoteOs::Windows,
        arch: RemoteArch::X86_64,
        libc: None,
    },
    RemotePlatform {
        os: RemoteOs::Windows,
        arch: RemoteArch::Aarch64,
        libc: None,
    },
];

impl RemotePlatform {
    pub fn from_parts(os: &str, arch: &str, libc: Option<RemoteLibc>) -> Option<Self> {
        let os = match os.to_ascii_lowercase().as_str() {
            "linux" => RemoteOs::Linux,
            "macos" | "darwin" => RemoteOs::Darwin,
            "windows" | "win32" => RemoteOs::Windows,
            _ => return None,
        };
        let arch = match arch.to_ascii_lowercase().as_str() {
            "x86_64" | "amd64" | "x64" => RemoteArch::X86_64,
            "aarch64" | "arm64" => RemoteArch::Aarch64,
            _ => return None,
        };
        let libc = match os {
            RemoteOs::Linux => Some(libc.unwrap_or(RemoteLibc::Gnu)),
            RemoteOs::Darwin | RemoteOs::Windows => None,
        };
        Some(Self { os, arch, libc })
    }

    /// Canonical Rust target triple used in release asset filenames.
    pub fn target_triple(self) -> &'static str {
        match (self.os, self.arch, self.libc) {
            (RemoteOs::Linux, RemoteArch::X86_64, Some(RemoteLibc::Musl)) => {
                "x86_64-unknown-linux-musl"
            }
            (RemoteOs::Linux, RemoteArch::Aarch64, Some(RemoteLibc::Musl)) => {
                "aarch64-unknown-linux-musl"
            }
            (RemoteOs::Linux, RemoteArch::X86_64, _) => "x86_64-unknown-linux-gnu",
            (RemoteOs::Linux, RemoteArch::Aarch64, _) => "aarch64-unknown-linux-gnu",
            (RemoteOs::Darwin, RemoteArch::X86_64, _) => "x86_64-apple-darwin",
            (RemoteOs::Darwin, RemoteArch::Aarch64, _) => "aarch64-apple-darwin",
            (RemoteOs::Windows, RemoteArch::X86_64, _) => "x86_64-pc-windows-msvc",
            (RemoteOs::Windows, RemoteArch::Aarch64, _) => "aarch64-pc-windows-msvc",
        }
    }

    pub fn archive_extension(self) -> &'static str {
        match self.os {
            RemoteOs::Windows => "zip",
            RemoteOs::Linux | RemoteOs::Darwin => "tar.gz",
        }
    }

    pub fn binary_name(self) -> &'static str {
        match self.os {
            RemoteOs::Windows => "rustcode-server.exe",
            RemoteOs::Linux | RemoteOs::Darwin => "rustcode-server",
        }
    }

    pub fn archive_filename(self, version: &str) -> String {
        format!(
            "rustcode-server-v{}-{}.{}",
            version.trim_start_matches('v'),
            self.target_triple(),
            self.archive_extension()
        )
    }

    pub fn matches_local(self) -> bool {
        let local_os = match std::env::consts::OS {
            "linux" => Some(RemoteOs::Linux),
            "macos" => Some(RemoteOs::Darwin),
            "windows" => Some(RemoteOs::Windows),
            _ => None,
        };
        let local_arch = match std::env::consts::ARCH {
            "x86_64" => Some(RemoteArch::X86_64),
            "aarch64" => Some(RemoteArch::Aarch64),
            _ => None,
        };
        local_os == Some(self.os) && local_arch == Some(self.arch)
    }
}

/// Validate a commit / build identifier used inside `~/.rustcode-server/bin/<commit>/`.
pub fn validate_commit_id(commit: &str) -> Result<(), RemoteError> {
    if commit.is_empty() || commit.len() > 64 {
        return Err(RemoteError::invalid_params("invalid server commit id length"));
    }
    if commit == "." || commit == ".." || commit.contains("..") || commit.starts_with('-') {
        return Err(RemoteError::invalid_params(format!(
            "unsafe server commit id '{commit}'"
        )));
    }
    if !commit
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(RemoteError::invalid_params(format!(
            "server commit id '{commit}' contains disallowed characters"
        )));
    }
    Ok(())
}

/// Descriptor for downloading a prebuilt `rustcode-server` release archive and verifying its
/// SHA-256 checksum.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerReleaseSpec {
    pub base_url: String,
    pub version: String,
    pub commit: String,
    pub platform: RemotePlatform,
    pub expected_sha256: Option<String>,
}

impl ServerReleaseSpec {
    pub fn validate(&self) -> Result<(), RemoteError> {
        validate_commit_id(&self.commit)?;
        validate_commit_id(&self.version)?;
        let base = self.base_url.trim();
        if !(base.starts_with("https://") || base.starts_with("http://"))
            || base.bytes().any(|b| b <= 0x20 || b == 0x7f)
        {
            return Err(RemoteError::invalid_params(format!(
                "invalid release base_url '{base}'"
            )));
        }
        if let Some(sha) = &self.expected_sha256 {
            normalize_sha256_fingerprint(sha)?;
        }
        Ok(())
    }

    pub fn filename(&self) -> String {
        self.platform.archive_filename(&self.version)
    }

    pub fn download_url(&self) -> Result<String, RemoteError> {
        self.validate()?;
        let base = self.base_url.trim().trim_end_matches('/');
        let tag = format!("v{}", self.version.trim_start_matches('v'));
        Ok(format!("{base}/{tag}/{}", self.filename()))
    }

    pub fn checksums_url(&self) -> Result<String, RemoteError> {
        self.validate()?;
        let base = self.base_url.trim().trim_end_matches('/');
        let tag = format!("v{}", self.version.trim_start_matches('v'));
        Ok(format!("{base}/{tag}/SHA256SUMS"))
    }
}

/// Verify that `bytes` matches `expected_hex` SHA-256 in constant time.
pub fn verify_sha256(bytes: &[u8], expected_hex: &str) -> Result<(), RemoteError> {
    let expected = normalize_sha256_fingerprint(expected_hex)?;
    let actual = sha256_hex(bytes);
    if constant_time_token_eq(&actual, &expected) {
        Ok(())
    } else {
        Err(RemoteError::new(
            RemoteError::NO_PERMISSIONS,
            format!("SHA-256 verification failed: expected {expected}, got {actual}"),
        ))
    }
}

/// Parse a GNU/BSD `SHA256SUMS` file and locate the 64-hex digest for `filename`.
pub fn parse_sha256sums(manifest: &str, filename: &str) -> Option<String> {
    for raw in manifest.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.splitn(2, char::is_whitespace);
        let digest = parts.next()?.trim();
        let name = parts.next()?.trim().trim_start_matches('*');
        let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
        if base == filename || name == filename {
            return normalize_sha256_fingerprint(digest).ok();
        }
    }
    None
}

/// Abstraction for fetching release bytes/manifests (mockable for offline CI tests).
pub trait ReleaseFetcher: Send + Sync {
    fn fetch_bytes(&self, url: &str) -> BoxFuture<Result<Vec<u8>, RemoteError>>;
}

/// Download a `rustcode-server` release archive via `fetcher` and enforce SHA-256 verification
/// (from `spec.expected_sha256` or fetched `SHA256SUMS`).
pub async fn download_and_verify_release(
    fetcher: &dyn ReleaseFetcher,
    spec: &ServerReleaseSpec,
) -> Result<Vec<u8>, RemoteError> {
    let url = spec.download_url()?;
    let expected = match &spec.expected_sha256 {
        Some(sha) => normalize_sha256_fingerprint(sha)?,
        None => {
            let sums_url = spec.checksums_url()?;
            let sums_bytes = fetcher.fetch_bytes(&sums_url).await?;
            let sums_text = String::from_utf8_lossy(&sums_bytes);
            parse_sha256sums(&sums_text, &spec.filename()).ok_or_else(|| {
                RemoteError::new(
                    RemoteError::NO_PERMISSIONS,
                    format!("SHA256SUMS does not contain checksum for {}", spec.filename()),
                )
            })?
        }
    };
    let archive = fetcher.fetch_bytes(&url).await?;
    verify_sha256(&archive, &expected)?;
    Ok(archive)
}

/// Extract the `rustcode-server` binary from a `.tar.gz` (Unix) or `.zip` (Windows) release
/// archive, guarding against path traversal and oversized binaries.
pub fn extract_server_from_archive(
    archive_bytes: &[u8],
    platform: RemotePlatform,
) -> Result<Vec<u8>, RemoteError> {
    let want_name = platform.binary_name();
    match platform.os {
        RemoteOs::Windows => {
            let mut zip = zip::ZipArchive::new(Cursor::new(archive_bytes)).map_err(|e| {
                RemoteError::invalid_params(format!("invalid release zip archive: {e}"))
            })?;
            for i in 0..zip.len() {
                let mut entry = zip.by_index(i).map_err(|e| {
                    RemoteError::invalid_params(format!("corrupt zip entry {i}: {e}"))
                })?;
                if entry.is_dir() || entry.is_symlink() {
                    continue;
                }
                let entry_name = entry
                    .name()
                    .map_err(|e| RemoteError::invalid_params(format!("invalid zip entry name: {e}")))?
                    .into_owned();
                let normalized = entry_name.replace('\\', "/");
                if Path::new(&normalized)
                    .components()
                    .any(|c| matches!(c, Component::ParentDir | Component::RootDir | Component::Prefix(_)))
                {
                    return Err(RemoteError::new(
                        RemoteError::NO_PERMISSIONS,
                        format!("unsafe archive entry path '{entry_name}'"),
                    ));
                }
                let file_name = normalized.rsplit('/').next().unwrap_or("");
                if file_name.eq_ignore_ascii_case(want_name) {
                    if entry.size() > MAX_SERVER_BINARY_BYTES {
                        return Err(RemoteError::invalid_params(
                            "rustcode-server archive entry exceeds size limit",
                        ));
                    }
                    let mut out = Vec::new();
                    entry
                        .by_ref()
                        .take(MAX_SERVER_BINARY_BYTES + 1)
                        .read_to_end(&mut out)
                        .map_err(|e| RemoteError::from_io(&e, "read zip binary"))?;
                    if out.len() as u64 > MAX_SERVER_BINARY_BYTES {
                        return Err(RemoteError::invalid_params(
                            "rustcode-server binary exceeds size limit",
                        ));
                    }
                    return Ok(out);
                }
            }
            Err(RemoteError::new(
                RemoteError::NOT_FOUND,
                format!("'{want_name}' not found inside release zip"),
            ))
        }
        RemoteOs::Linux | RemoteOs::Darwin => {
            let mut decoder = GzDecoder::new(Cursor::new(archive_bytes))
                .take(MAX_SERVER_ARCHIVE_DECOMPRESSED_BYTES + 1);
            let mut header = [0u8; 512];
            loop {
                if !read_exact_or_eof(&mut decoder, &mut header)? {
                    if decoder.limit() == 0 {
                        return Err(RemoteError::invalid_params(
                            "rustcode-server tar.gz archive exceeds decompressed size limit",
                        ));
                    }
                    break;
                }
                if decoder.limit() == 0 {
                    return Err(RemoteError::invalid_params(
                        "rustcode-server tar.gz archive exceeds decompressed size limit",
                    ));
                }
                if header.iter().all(|&b| b == 0) {
                    break;
                }
                let name = parse_tar_cstr(&header[0..100]);
                let prefix = parse_tar_cstr(&header[345..500]);
                let full_name = if prefix.is_empty() {
                    name
                } else {
                    format!("{prefix}/{name}")
                };
                let size = parse_tar_octal(&header[124..136])?;
                let typeflag = header[156];
                let padded = size.div_ceil(512) * 512;

                if Path::new(&full_name)
                    .components()
                    .any(|c| matches!(c, Component::ParentDir | Component::RootDir | Component::Prefix(_)))
                {
                    return Err(RemoteError::new(
                        RemoteError::NO_PERMISSIONS,
                        format!("unsafe tar entry path '{full_name}'"),
                    ));
                }

                let is_regular = typeflag == 0 || typeflag == b'0';
                let base = full_name.rsplit('/').next().unwrap_or("");
                if is_regular && base == want_name {
                    if size > MAX_SERVER_BINARY_BYTES {
                        return Err(RemoteError::invalid_params(
                            "rustcode-server tar entry exceeds size limit",
                        ));
                    }
                    let mut out = vec![0u8; size as usize];
                    decoder.read_exact(&mut out).map_err(|e| {
                        if decoder.limit() == 0 {
                            RemoteError::invalid_params(
                                "rustcode-server tar.gz archive exceeds decompressed size limit",
                            )
                        } else {
                            RemoteError::from_io(&e, "read tar binary")
                        }
                    })?;
                    return Ok(out);
                }
                // Skip payload + padding.
                let mut remaining = padded;
                let mut scratch = [0u8; 8192];
                while remaining > 0 {
                    let chunk = remaining.min(scratch.len() as u64) as usize;
                    decoder.read_exact(&mut scratch[..chunk]).map_err(|e| {
                        if decoder.limit() == 0 {
                            RemoteError::invalid_params(
                                "rustcode-server tar.gz archive exceeds decompressed size limit",
                            )
                        } else {
                            RemoteError::from_io(&e, "skip tar entry")
                        }
                    })?;
                    remaining -= chunk as u64;
                }
            }
            Err(RemoteError::new(
                RemoteError::NOT_FOUND,
                format!("'{want_name}' not found inside release tar.gz"),
            ))
        }
    }
}

fn read_exact_or_eof<R: Read>(reader: &mut R, buf: &mut [u8]) -> Result<bool, RemoteError> {
    let mut filled = 0;
    while filled < buf.len() {
        match reader.read(&mut buf[filled..]) {
            Ok(0) if filled == 0 => return Ok(false),
            Ok(0) => {
                return Err(RemoteError::invalid_params(
                    "truncated tar archive header",
                ))
            }
            Ok(n) => filled += n,
            Err(e) => return Err(RemoteError::from_io(&e, "read tar archive")),
        }
    }
    Ok(true)
}

fn parse_tar_cstr(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).to_string()
}

fn parse_tar_octal(bytes: &[u8]) -> Result<u64, RemoteError> {
    let s = parse_tar_cstr(bytes);
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return Ok(0);
    }
    u64::from_str_radix(trimmed, 8)
        .map_err(|_| RemoteError::invalid_params(format!("invalid tar octal size '{trimmed}'")))
}

/// Remote path of the server binary inside an install dir.
pub fn remote_server_path(install_dir: &str) -> String {
    format!("{}/bin/rustcode-server", install_dir.trim_end_matches('/'))
}

/// Commit-pinned server path: `~/.rustcode-server/bin/<commit>/rustcode-server[.exe]`.
pub fn commit_server_path(
    install_dir: &str,
    commit: &str,
    os: RemoteOs,
) -> Result<String, RemoteError> {
    validate_commit_id(commit)?;
    let dir = install_dir.trim_end_matches(['/', '\\']);
    match os {
        RemoteOs::Windows => {
            let win_dir = dir.replace('/', "\\");
            let win_dir = if let Some(rest) = win_dir.strip_prefix("~\\") {
                format!("%USERPROFILE%\\{rest}")
            } else if win_dir == "~" {
                "%USERPROFILE%".to_string()
            } else {
                win_dir
            };
            Ok(format!("{win_dir}\\bin\\{commit}\\rustcode-server.exe"))
        }
        RemoteOs::Linux | RemoteOs::Darwin => {
            Ok(format!("{dir}/bin/{commit}/rustcode-server"))
        }
    }
}

/// Remote command that starts the server in stdio mode (POSIX shell).
pub fn remote_server_command(server_path: &str, extra_args: &[String]) -> String {
    let mut parts = vec![shell_quote(server_path), "--stdio".to_string()];
    parts.extend(extra_args.iter().map(|a| shell_quote(a)));
    parts.join(" ")
}

/// Remote command that starts the server in stdio mode for POSIX or Windows OpenSSH.
pub fn remote_server_command_for_os(
    server_path: &str,
    os: RemoteOs,
    extra_args: &[String],
) -> String {
    match os {
        RemoteOs::Linux | RemoteOs::Darwin => remote_server_command(server_path, extra_args),
        RemoteOs::Windows => {
            let mut ps_args = vec!["'--stdio'".to_string()];
            ps_args.extend(extra_args.iter().map(|a| powershell_single_quote(a)));
            let expanded = if let Some(rest) = server_path
                .strip_prefix("%USERPROFILE%\\")
                .or_else(|| server_path.strip_prefix("~/"))
                .or_else(|| server_path.strip_prefix("~\\"))
            {
                format!(
                    "(Join-Path $HOME {})",
                    powershell_single_quote(&rest.replace('/', "\\"))
                )
            } else {
                powershell_single_quote(server_path)
            };
            let script = format!("& {expanded} {}", ps_args.join(" "));
            powershell_command_line(&script)
        }
    }
}

/// Remote script that receives the server binary on stdin and installs it atomically.
pub fn install_script(install_dir: &str) -> String {
    let dir = install_dir.trim_end_matches('/');
    let bin = format!("{dir}/bin");
    let target = remote_server_path(dir);
    let tmp = format!("{target}.tmp");
    format!(
        "mkdir -p {bin} && cat > {tmp} && chmod +x {tmp} && mv -f {tmp} {target} && {target} --version",
        bin = shell_quote(&bin),
        tmp = shell_quote(&tmp),
        target = shell_quote(&target),
    )
}

/// POSIX atomic install script reading a binary on stdin into `~/.rustcode-server/bin/<commit>/`
/// with optional SHA-256 verification before swapping into place.
pub fn install_script_commit_posix(
    install_dir: &str,
    commit: &str,
    expected_sha256: Option<&str>,
) -> Result<String, RemoteError> {
    validate_commit_id(commit)?;
    let dir = install_dir.trim_end_matches('/');
    let bin = format!("{dir}/bin/{commit}");
    let target = format!("{bin}/rustcode-server");
    let tmp = format!("{bin}/.rustcode-server.tmp.$$");
    let verify = match expected_sha256 {
        Some(sha) => {
            let norm = normalize_sha256_fingerprint(sha)?;
            format!(
                "actual=$( (command -v sha256sum >/dev/null 2>&1 && sha256sum {tmp} | awk '{{print $1}}') || \
                 (command -v shasum >/dev/null 2>&1 && shasum -a 256 {tmp} | awk '{{print $1}}') || \
                 (openssl dgst -sha256 {tmp} | awk '{{print $NF}}') ) && \
                 [ \"$actual\" = '{norm}' ] || {{ rm -f {tmp}; echo 'SHA-256 mismatch' >&2; exit 1; }}; ",
                tmp = shell_quote(&tmp),
            )
        }
        None => String::new(),
    };
    Ok(format!(
        "set -e; mkdir -p {bin}; cat > {tmp}; {verify}chmod 755 {tmp}; mv -f {tmp} {target}; {target} --version",
        bin = shell_quote(&bin),
        tmp = shell_quote(&tmp),
        target = shell_quote(&target),
    ))
}

/// POSIX script that downloads a prebuilt `rustcode-server` `.tar.gz`, verifies its SHA-256
/// checksum (when specified), extracts and atomically moves it into
/// `~/.rustcode-server/bin/<commit>/rustcode-server`.
pub fn download_and_install_script_posix(
    install_dir: &str,
    spec: &ServerReleaseSpec,
) -> Result<String, RemoteError> {
    if spec.platform.os == RemoteOs::Windows {
        return Err(RemoteError::invalid_params(
            "use powershell_download_and_install_script for Windows remote hosts",
        ));
    }
    let url = spec.download_url()?;
    let dir = install_dir.trim_end_matches('/');
    let commit_dir = format!("{dir}/bin/{}", spec.commit);
    let stage = format!("{dir}/bin/.stage-{}.$$", spec.commit);
    let archive = format!("{stage}/server.tar.gz");
    let target = format!("{commit_dir}/rustcode-server");
    let verify = match &spec.expected_sha256 {
        Some(sha) => {
            let norm = normalize_sha256_fingerprint(sha)?;
            format!(
                "actual=$( (command -v sha256sum >/dev/null 2>&1 && sha256sum {archive} | awk '{{print $1}}') || \
                 (command -v shasum >/dev/null 2>&1 && shasum -a 256 {archive} | awk '{{print $1}}') || \
                 (openssl dgst -sha256 {archive} | awk '{{print $NF}}') ); \
                 if [ \"$actual\" != '{norm}' ]; then rm -rf {stage}; echo 'SHA-256 mismatch' >&2; exit 1; fi; ",
                archive = shell_quote(&archive),
                stage = shell_quote(&stage),
            )
        }
        None => String::new(),
    };
    Ok(format!(
        "set -e; mkdir -p {stage} {commit_dir}; \
         if command -v curl >/dev/null 2>&1; then curl -fsSL {url} -o {archive}; \
         elif command -v wget >/dev/null 2>&1; then wget -qO {archive} {url}; \
         else rm -rf {stage}; echo 'curl or wget required' >&2; exit 1; fi; \
         {verify}tar -xzf {archive} -C {stage}; \
         bin=$(find {stage} -type f -name rustcode-server | head -n 1); \
         if [ -z \"$bin\" ]; then rm -rf {stage}; echo 'rustcode-server missing in archive' >&2; exit 1; fi; \
         chmod 755 \"$bin\"; mv -f \"$bin\" {target}; rm -rf {stage}; {target} --version",
        stage = shell_quote(&stage),
        commit_dir = shell_quote(&commit_dir),
        url = shell_quote(&url),
        archive = shell_quote(&archive),
        target = shell_quote(&target),
    ))
}

fn powershell_install_dir_expr(install_dir: &str) -> String {
    let cleaned = install_dir.trim_end_matches(['/', '\\']).replace('/', "\\");
    if let Some(rest) = cleaned.strip_prefix("~\\") {
        format!("(Join-Path $HOME {})", powershell_single_quote(rest))
    } else if cleaned == "~" {
        "$HOME".to_string()
    } else {
        powershell_single_quote(&cleaned)
    }
}

/// PowerShell script for Windows OpenSSH remote hosts receiving `rustcode-server.exe` on stdin,
/// verifying optional SHA-256 via `Get-FileHash`, and installing atomically into
/// `$HOME\.rustcode-server\bin\<commit>\rustcode-server.exe`.
pub fn powershell_install_script_stdin(
    install_dir: &str,
    commit: &str,
    expected_sha256: Option<&str>,
) -> Result<String, RemoteError> {
    validate_commit_id(commit)?;
    let root_expr = powershell_install_dir_expr(install_dir);
    let verify = match expected_sha256 {
        Some(sha) => {
            let norm = normalize_sha256_fingerprint(sha)?;
            format!(
                "$actual = (Get-FileHash -Algorithm SHA256 -LiteralPath $tmp).Hash.ToLowerInvariant(); \
                 if ($actual -ne '{norm}') {{ Remove-Item -Force -LiteralPath $tmp; throw \"SHA-256 mismatch: $actual\" }}; "
            )
        }
        None => String::new(),
    };
    Ok(format!(
        "$ErrorActionPreference = 'Stop'; \
         $binDir = Join-Path (Join-Path {root_expr} 'bin') {commit_q}; \
         New-Item -ItemType Directory -Force -Path $binDir | Out-Null; \
         $target = Join-Path $binDir 'rustcode-server.exe'; \
         $tmp = Join-Path $binDir (\".rustcode-server.tmp.\" + $PID); \
         $in = [Console]::OpenStandardInput(); \
         $out = [IO.File]::Create($tmp); \
         try {{ $in.CopyTo($out) }} finally {{ $out.Dispose() }}; \
         {verify}Move-Item -Force -LiteralPath $tmp -Destination $target; \
         & $target --version",
        commit_q = powershell_single_quote(commit),
    ))
}

/// PowerShell script for Windows OpenSSH remote hosts that downloads a release `.zip` via
/// TLS 1.2+ `Invoke-WebRequest`, verifies SHA-256 via `Get-FileHash`, extracts with
/// `Expand-Archive`, and moves atomically into `$HOME\.rustcode-server\bin\<commit>\rustcode-server.exe`.
pub fn powershell_download_and_install_script(
    install_dir: &str,
    spec: &ServerReleaseSpec,
) -> Result<String, RemoteError> {
    if spec.platform.os != RemoteOs::Windows {
        return Err(RemoteError::invalid_params(
            "powershell_download_and_install_script requires a Windows RemotePlatform",
        ));
    }
    let url = spec.download_url()?;
    let root_expr = powershell_install_dir_expr(install_dir);
    let verify = match &spec.expected_sha256 {
        Some(sha) => {
            let norm = normalize_sha256_fingerprint(sha)?;
            format!(
                "$actual = (Get-FileHash -Algorithm SHA256 -LiteralPath $zip).Hash.ToLowerInvariant(); \
                 if ($actual -ne '{norm}') {{ Remove-Item -Recurse -Force -LiteralPath $stage; throw \"SHA-256 mismatch: $actual\" }}; "
            )
        }
        None => String::new(),
    };
    Ok(format!(
        "$ErrorActionPreference = 'Stop'; \
         [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12; \
         $baseBin = Join-Path {root_expr} 'bin'; \
         $binDir = Join-Path $baseBin {commit_q}; \
         $stage = Join-Path $baseBin (\".stage-{commit}.\" + $PID); \
         New-Item -ItemType Directory -Force -Path $stage, $binDir | Out-Null; \
         $zip = Join-Path $stage 'server.zip'; \
         $target = Join-Path $binDir 'rustcode-server.exe'; \
         try {{ \
           Invoke-WebRequest -UseBasicParsing -Uri {url_q} -OutFile $zip; \
           {verify}Expand-Archive -Force -LiteralPath $zip -DestinationPath $stage; \
           $exe = Get-ChildItem -Path $stage -Filter 'rustcode-server.exe' -Recurse -File | Select-Object -First 1; \
           if (-not $exe) {{ throw 'rustcode-server.exe missing in archive' }}; \
           Move-Item -Force -LiteralPath $exe.FullName -Destination $target; \
         }} finally {{ Remove-Item -Recurse -Force -ErrorAction SilentlyContinue -LiteralPath $stage }}; \
         & $target --version",
        commit = spec.commit,
        commit_q = powershell_single_quote(&spec.commit),
        url_q = powershell_single_quote(&url),
    ))
}

/// Detect glibc vs musl from `ldd --version` / `/lib/ld-musl-*` output.
pub fn detect_linux_libc(probe_output: &str) -> RemoteLibc {
    let lower = probe_output.to_ascii_lowercase();
    if lower.contains("musl") || lower.contains("ld-musl-") {
        RemoteLibc::Musl
    } else {
        RemoteLibc::Gnu
    }
}

/// Parse Windows OpenSSH platform probe output (`Windows_NT AMD64`, `X64`, `Arm64`, etc.).
pub fn parse_windows_platform_probe(output: &str) -> Option<RemotePlatform> {
    let upper = output.trim().to_ascii_uppercase();
    if upper.contains("ARM64") || upper.contains("AARCH64") {
        Some(RemotePlatform {
            os: RemoteOs::Windows,
            arch: RemoteArch::Aarch64,
            libc: None,
        })
    } else if upper.contains("AMD64") || upper.contains("X86_64") || upper.contains("X64") {
        Some(RemotePlatform {
            os: RemoteOs::Windows,
            arch: RemoteArch::X86_64,
            libc: None,
        })
    } else {
        None
    }
}

/// Map `uname -s -m` output to Rust's `(os, arch)` naming.
pub fn parse_uname(output: &str) -> Option<(String, String)> {
    let mut parts = output.split_whitespace();
    let os = match parts.next()?.to_ascii_lowercase().as_str() {
        "linux" => "linux",
        "darwin" => "macos",
        "freebsd" => "freebsd",
        other
            if other.starts_with("mingw")
                || other.starts_with("msys")
                || other.starts_with("cygwin") =>
        {
            "windows"
        }
        other => return Some((other.to_string(), parts.next().unwrap_or("").to_string())),
    };
    let arch = match parts.next()? {
        "x86_64" | "amd64" => "x86_64",
        "aarch64" | "arm64" => "aarch64",
        "armv7l" | "armv7" => "arm",
        "i686" | "i386" => "x86",
        other => other,
    };
    Some((os.to_string(), arch.to_string()))
}

/// Whether the local `rustcode-server` build can run on a remote platform.
pub fn platform_matches_local(os: &str, arch: &str) -> bool {
    os == std::env::consts::OS && arch == std::env::consts::ARCH
}

async fn run_ssh(
    target: &SshTarget,
    remote_command: &str,
    stdin: Option<&[u8]>,
) -> Result<std::process::Output, RemoteError> {
    let spec = target.command_for(remote_command);
    let mut cmd = tokio::process::Command::new(&spec.program);
    cmd.args(&spec.args)
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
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
            format!("failed to run {}: {e}", spec.display()),
        )
    })?;
    if let Some(input) = stdin {
        if let Some(mut pipe) = child.stdin.take() {
            pipe.write_all(input)
                .await
                .map_err(|e| RemoteError::from_io(&e, "ssh stdin"))?;
            drop(pipe);
        }
    }
    child
        .wait_with_output()
        .await
        .map_err(|e| RemoteError::from_io(&e, "ssh"))
}

/// Probe the remote platform with `uname -s -m`.
pub async fn probe_remote_platform(target: &SshTarget) -> Result<(String, String), RemoteError> {
    let out = run_ssh(target, "uname -s -m", None).await?;
    if !out.status.success() {
        return Err(RemoteError::new(
            RemoteError::UNAVAILABLE,
            format!(
                "ssh {} failed: {}",
                target.destination(),
                String::from_utf8_lossy(&out.stderr).trim()
            ),
        ));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    parse_uname(&text).ok_or_else(|| {
        RemoteError::new(
            RemoteError::PROTOCOL,
            format!("unexpected uname output: {text}"),
        )
    })
}

/// Probe remote OS, architecture, and Linux libc (`gnu` vs `musl`), including Windows OpenSSH
/// hosts where `uname` is absent.
pub async fn probe_remote_platform_full(
    target: &SshTarget,
) -> Result<RemotePlatform, RemoteError> {
    if let Ok((os, arch)) = probe_remote_platform(target).await {
        let libc = if os == "linux" {
            let probe = run_ssh(
                target,
                "(ldd --version 2>&1 || true; ls /lib/ld-musl-* 2>/dev/null || true)",
                None,
            )
            .await
            .ok()
            .map(|o| {
                format!(
                    "{}{}",
                    String::from_utf8_lossy(&o.stdout),
                    String::from_utf8_lossy(&o.stderr)
                )
            })
            .unwrap_or_default();
            Some(detect_linux_libc(&probe))
        } else {
            None
        };
        return RemotePlatform::from_parts(&os, &arch, libc).ok_or_else(|| {
            RemoteError::new(
                RemoteError::UNAVAILABLE,
                format!("unsupported remote platform {os}/{arch}"),
            )
        });
    }

    // Fallback: Windows OpenSSH host via PowerShell RuntimeInformation.
    let ps_probe = powershell_command_line(
        "Write-Output ([System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture)",
    );
    let out = run_ssh(target, &ps_probe, None).await?;
    if out.status.success() {
        let text = String::from_utf8_lossy(&out.stdout);
        if let Some(platform) = parse_windows_platform_probe(&text) {
            return Ok(platform);
        }
    }
    Err(RemoteError::new(
        RemoteError::UNAVAILABLE,
        format!(
            "unable to probe remote platform on {}: {}",
            target.destination(),
            String::from_utf8_lossy(&out.stderr).trim()
        ),
    ))
}

/// Version reported by the installed remote server, if present.
pub async fn installed_server_version(target: &SshTarget, server_path: &str) -> Option<String> {
    let out = run_ssh(
        target,
        &format!("{} --version", shell_quote(server_path)),
        None,
    )
    .await
    .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!text.is_empty()).then_some(text)
}

/// Query installed `rustcode-server --version` on either POSIX or Windows OpenSSH targets.
pub async fn installed_server_version_for_os(
    target: &SshTarget,
    server_path: &str,
    os: RemoteOs,
) -> Option<String> {
    match os {
        RemoteOs::Linux | RemoteOs::Darwin => installed_server_version(target, server_path).await,
        RemoteOs::Windows => {
            let expanded = if let Some(rest) = server_path
                .strip_prefix("%USERPROFILE%\\")
                .or_else(|| server_path.strip_prefix("~/"))
            {
                format!(
                    "(Join-Path $HOME {})",
                    powershell_single_quote(&rest.replace('/', "\\"))
                )
            } else {
                powershell_single_quote(server_path)
            };
            let cmd = powershell_command_line(&format!(
                "if (Test-Path -LiteralPath {expanded}) {{ & {expanded} --version }} else {{ exit 1 }}"
            ));
            let out = run_ssh(target, &cmd, None).await.ok()?;
            if !out.status.success() {
                return None;
            }
            let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
            (!text.is_empty()).then_some(text)
        }
    }
}

/// Upload `local_binary` to `install_dir` on the remote host (same OS/arch required).
pub async fn install_server(
    target: &SshTarget,
    local_binary: &Path,
    install_dir: &str,
) -> Result<String, RemoteError> {
    let (os, arch) = probe_remote_platform(target).await?;
    if !platform_matches_local(&os, &arch) {
        return Err(RemoteError::new(
            RemoteError::UNAVAILABLE,
            format!(
                "remote host is {os}/{arch} but this rustcode-server build is {}/{}; install a matching \
                 rustcode-server at {} or set remote.SSH.serverPath",
                std::env::consts::OS,
                std::env::consts::ARCH,
                remote_server_path(install_dir)
            ),
        ));
    }
    let bytes = tokio::fs::read(local_binary)
        .await
        .map_err(|e| RemoteError::from_io(&e, "read local rustcode-server"))?;
    let out = run_ssh(target, &install_script(install_dir), Some(&bytes)).await?;
    if !out.status.success() {
        return Err(RemoteError::new(
            RemoteError::UNAVAILABLE,
            format!(
                "install failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ),
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Cross-OS / cross-arch commit-scoped install over SSH: uploads `local_binary` when the remote
/// platform matches local (with SHA-256 verification), or downloads the matching prebuilt release
/// directly on the remote host using POSIX `sh` or Windows PowerShell.
pub async fn install_server_release(
    target: &SshTarget,
    install_dir: &str,
    spec: &ServerReleaseSpec,
    local_binary: Option<&Path>,
) -> Result<String, RemoteError> {
    if spec.platform.matches_local() {
        if let Some(bin) = local_binary {
            let bytes = tokio::fs::read(bin)
                .await
                .map_err(|e| RemoteError::from_io(&e, "read local rustcode-server"))?;
            let digest = sha256_hex(&bytes);
            let cmd = match spec.platform.os {
                RemoteOs::Windows => powershell_command_line(&powershell_install_script_stdin(
                    install_dir,
                    &spec.commit,
                    Some(&digest),
                )?),
                RemoteOs::Linux | RemoteOs::Darwin => {
                    install_script_commit_posix(install_dir, &spec.commit, Some(&digest))?
                }
            };
            let out = run_ssh(target, &cmd, Some(&bytes)).await?;
            if !out.status.success() {
                return Err(RemoteError::new(
                    RemoteError::UNAVAILABLE,
                    format!(
                        "remote server upload failed: {}",
                        String::from_utf8_lossy(&out.stderr).trim()
                    ),
                ));
            }
            return Ok(String::from_utf8_lossy(&out.stdout).trim().to_string());
        }
    }

    let cmd = match spec.platform.os {
        RemoteOs::Windows => {
            powershell_command_line(&powershell_download_and_install_script(install_dir, spec)?)
        }
        RemoteOs::Linux | RemoteOs::Darwin => download_and_install_script_posix(install_dir, spec)?,
    };
    let out = run_ssh(target, &cmd, None).await?;
    if !out.status.success() {
        return Err(RemoteError::new(
            RemoteError::UNAVAILABLE,
            format!(
                "remote server download/install failed for {}: {}",
                spec.platform.target_triple(),
                String::from_utf8_lossy(&out.stderr).trim()
            ),
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

// ---------------------------------------------------------------------------
// OpenSSH client config parsing (delegated to verbatim lifted `ssh_config.rs`)
// ---------------------------------------------------------------------------

/// One `Host` block of an OpenSSH client config.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SshConfigBlock {
    /// Host patterns (`*`, `?` globs; `!` negation). Empty = global options.
    pub patterns: Vec<String>,
    /// Lower-cased keyword -> value, in file order.
    pub options: Vec<(String, String)>,
}

/// Resolved options for a host alias.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResolvedSshHost {
    pub alias: String,
    pub hostname: String,
    pub user: Option<String>,
    pub port: Option<u16>,
    pub identity_files: Vec<String>,
    pub proxy_jump: Option<String>,
    pub proxy_command: Option<String>,
    pub forward_agent: Option<String>,
    pub control_master: Option<String>,
    pub control_path: Option<String>,
    pub control_persist: Option<String>,
    pub local_forwards: Vec<String>,
    pub remote_forwards: Vec<String>,
    pub strict_host_key_checking: Option<String>,
}

/// Parsed `~/.ssh/config` backed by the verbatim lifted [`crate::ssh_config`] engine with
/// cycle-guarded `Include` expansion.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SshConfig {
    pub blocks: Vec<SshConfigBlock>,
    /// Flattened config text after safe `Include` expansion (fed directly into `ssh_config.rs`).
    expanded_text: String,
}

fn split_keyword(line: &str) -> Option<(String, String)> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let idx = line.find(|c: char| c.is_whitespace() || c == '=')?;
    let key = line[..idx].to_ascii_lowercase();
    let mut value = line[idx..]
        .trim_start_matches(|c: char| c.is_whitespace() || c == '=')
        .trim();
    if let Some(pos) = value.find(" #") {
        value = value[..pos].trim_end();
    }
    Some((key, value.to_string()))
}

fn unquote_words(value: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    for c in value.chars() {
        match c {
            '"' => in_quotes = !in_quotes,
            c if c.is_whitespace() && !in_quotes => {
                if !current.is_empty() {
                    words.push(std::mem::take(&mut current));
                }
            }
            c => current.push(c),
        }
    }
    if !current.is_empty() {
        words.push(current);
    }
    words
}

/// OpenSSH-style glob match (`*`, `?`, case-insensitive), powered by [`match_ssh_wildcard`].
pub fn glob_match(pattern: &str, text: &str) -> bool {
    match_ssh_wildcard(
        &pattern.to_ascii_lowercase(),
        &text.to_ascii_lowercase(),
    )
}

impl SshConfigBlock {
    pub fn matches(&self, host: &str) -> bool {
        if self.patterns.is_empty() {
            return true;
        }
        let mut matched = false;
        for pattern in &self.patterns {
            if let Some(neg) = pattern.strip_prefix('!') {
                if glob_match(neg, host) {
                    return false;
                }
            } else if glob_match(pattern, host) {
                matched = true;
            }
        }
        matched
    }
}

fn current_local_user() -> String {
    std::env::var("USER")
        .or_else(|_| std::env::var("USERNAME"))
        .unwrap_or_default()
}

fn expand_includes_text(
    text: &str,
    base_dir: Option<&Path>,
    depth: usize,
    visited: &mut HashSet<PathBuf>,
    out: &mut String,
) {
    for line in text.lines() {
        if let Some((key, value)) = split_keyword(line) {
            if key == "include" && depth < MAX_INCLUDE_DEPTH {
                for pattern in unquote_words(&value) {
                    for path in expand_include(&pattern, base_dir) {
                        let canon = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
                        if !visited.insert(canon.clone()) {
                            // Break cyclic Include chains safely.
                            continue;
                        }
                        if let Ok(nested_text) = std::fs::read_to_string(&path) {
                            let nested_base = base_dir.or_else(|| path.parent());
                            expand_includes_text(
                                &nested_text,
                                nested_base,
                                depth + 1,
                                visited,
                                out,
                            );
                        }
                        visited.remove(&canon);
                    }
                }
                continue;
            }
        }
        out.push_str(line);
        out.push('\n');
    }
}

fn build_blocks_view(expanded_text: &str) -> Vec<SshConfigBlock> {
    let mut blocks = Vec::new();
    let mut current = SshConfigBlock::default();
    let mut in_match = false;
    for line in expanded_text.lines() {
        let Some((key, value)) = split_keyword(line) else {
            continue;
        };
        match key.as_str() {
            "host" => {
                if !current.patterns.is_empty() || !current.options.is_empty() {
                    blocks.push(std::mem::take(&mut current));
                }
                in_match = false;
                current.patterns = unquote_words(&value);
            }
            "match" => {
                if !current.patterns.is_empty() || !current.options.is_empty() {
                    blocks.push(std::mem::take(&mut current));
                }
                in_match = true;
            }
            _ if in_match => {}
            _ => current.options.push((key, value)),
        }
    }
    if !current.patterns.is_empty() || !current.options.is_empty() {
        blocks.push(current);
    }
    blocks
}

fn has_explicit_port_22(expanded_text: &str, alias: &str, local_user: &str, is_canonical: bool) -> bool {
    // Re-check with an injected trailing `Port 65535` fallback: if the lifted resolver still
    // resolves 22, `Port 22` was explicitly configured in the user's config.
    let mut probe = String::with_capacity(expanded_text.len() + 24);
    probe.push_str(expanded_text);
    probe.push_str("\nHost *\n  Port 65535\n");
    resolve_ssh_host_config(&probe, alias, local_user, is_canonical).port == 22
}

impl SshConfig {
    /// Parse config text. `Include` directives are resolved relative to `base_dir` with both
    /// depth limit ([`MAX_INCLUDE_DEPTH`]) and cycle detection.
    pub fn parse_with_base(text: &str, base_dir: Option<&Path>, depth: usize) -> Self {
        let mut visited = HashSet::new();
        Self::parse_with_visited(text, base_dir, depth, &mut visited)
    }

    fn parse_with_visited(
        text: &str,
        base_dir: Option<&Path>,
        depth: usize,
        visited: &mut HashSet<PathBuf>,
    ) -> Self {
        let mut expanded_text = String::with_capacity(text.len());
        expand_includes_text(text, base_dir, depth, visited, &mut expanded_text);
        let blocks = build_blocks_view(&expanded_text);
        Self {
            blocks,
            expanded_text,
        }
    }

    pub fn parse(text: &str) -> Self {
        Self::parse_with_base(text, None, 0)
    }

    /// The `Include`-expanded config text passed to [`crate::ssh_config`].
    pub fn expanded_text(&self) -> &str {
        &self.expanded_text
    }

    /// Default user config path (`~/.ssh/config`).
    pub fn default_path() -> Option<PathBuf> {
        let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))?;
        Some(PathBuf::from(home).join(".ssh").join("config"))
    }

    pub fn load(path: &Path) -> Self {
        let text = std::fs::read_to_string(path).unwrap_or_default();
        let mut visited = HashSet::new();
        let canon = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        visited.insert(canon);
        Self::parse_with_visited(&text, path.parent(), 0, &mut visited)
    }

    pub fn load_default() -> Self {
        Self::default_path()
            .map(|p| Self::load(&p))
            .unwrap_or_default()
    }

    /// Concrete host aliases suitable for a "Connect to Host..." picker (via lifted `ssh_config`).
    pub fn host_aliases(&self) -> Vec<String> {
        list_ssh_host_aliases(&self.expanded_text)
    }

    /// Full OpenSSH option resolution via the verbatim lifted [`resolve_ssh_host_config`],
    /// supporting `Host` wildcards/negation, `Match` blocks (`host`, `user`, `originalhost`,
    /// `canonical`, `exec`, `all`), first-match-wins semantics, and `%h`/`%p`/`%r`/`%n`/`%%`
    /// token expansion.
    pub fn resolve_full(
        &self,
        alias: &str,
        local_user: &str,
        is_canonical: bool,
    ) -> SshResolvedConfig {
        resolve_ssh_host_config(&self.expanded_text, alias, local_user, is_canonical)
    }

    /// Resolve options for `alias` with OpenSSH first-match-wins semantics.
    pub fn resolve(&self, alias: &str) -> ResolvedSshHost {
        let local_user = current_local_user();
        self.resolve_with_context(alias, &local_user, false)
    }

    /// Resolve options for `alias` with explicit `local_user` and `is_canonical` for `Match`.
    pub fn resolve_with_context(
        &self,
        alias: &str,
        local_user: &str,
        is_canonical: bool,
    ) -> ResolvedSshHost {
        let full = self.resolve_full(alias, local_user, is_canonical);
        let port = if full.port != 22
            || has_explicit_port_22(&self.expanded_text, alias, local_user, is_canonical)
        {
            Some(full.port)
        } else {
            None
        };
        ResolvedSshHost {
            alias: full.alias,
            hostname: full.host_name,
            user: full.user,
            port,
            identity_files: full.identity_files,
            proxy_jump: full.proxy_jump,
            proxy_command: full.proxy_command,
            forward_agent: full.forward_agent,
            control_master: full.control_master,
            control_path: full.control_path,
            control_persist: full.control_persist,
            local_forwards: full.local_forwards,
            remote_forwards: full.remote_forwards,
            strict_host_key_checking: full.strict_host_key_checking,
        }
    }
}

fn expand_include(pattern: &str, base_dir: Option<&Path>) -> Vec<PathBuf> {
    let expanded = if let Some(rest) = pattern.strip_prefix("~/") {
        match std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
            Some(home) => PathBuf::from(home).join(rest),
            None => PathBuf::from(pattern),
        }
    } else {
        let p = PathBuf::from(pattern);
        match (p.is_absolute(), base_dir) {
            (false, Some(base)) => base.join(p),
            _ => p,
        }
    };
    let name = expanded
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    if !name.contains(['*', '?']) {
        return vec![expanded];
    }
    let Some(dir) = expanded.parent() else {
        return Vec::new();
    };
    let mut out: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.is_file()
                        && p.file_name()
                            .map(|n| glob_match(&name, &n.to_string_lossy()))
                            .unwrap_or(false)
                })
                .collect()
        })
        .unwrap_or_default();
    out.sort();
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::write::GzEncoder;
    use flate2::Compression;
    use std::collections::HashMap;
    use zip::write::SimpleFileOptions;

    struct StaticPrompter {
        reply: SshAuthResponse,
    }

    impl SshAuthPrompter for StaticPrompter {
        fn prompt(&self, _request: SshAuthPrompt) -> BoxFuture<SshAuthResponse> {
            let reply = self.reply.clone();
            Box::pin(async move { reply })
        }
    }

    struct MapFetcher(HashMap<String, Vec<u8>>);

    impl ReleaseFetcher for MapFetcher {
        fn fetch_bytes(&self, url: &str) -> BoxFuture<Result<Vec<u8>, RemoteError>> {
            let res = self.0.get(url).cloned().ok_or_else(|| {
                RemoteError::new(RemoteError::NOT_FOUND, format!("missing mock url {url}"))
            });
            Box::pin(async move { res })
        }
    }

    fn make_tar_gz(entry_name: &str, data: &[u8]) -> Vec<u8> {
        let mut header = [0u8; 512];
        let nb = entry_name.as_bytes();
        header[..nb.len()].copy_from_slice(nb);
        header[100..107].copy_from_slice(b"0000755");
        let size_oct = format!("{:011o}", data.len());
        header[124..135].copy_from_slice(size_oct.as_bytes());
        header[156] = b'0';
        header[148..156].fill(b' ');
        let cksum: u32 = header.iter().map(|&b| u32::from(b)).sum();
        let ck_oct = format!("{cksum:06o}\0 ");
        header[148..156].copy_from_slice(ck_oct.as_bytes());

        let mut tar = Vec::new();
        tar.extend_from_slice(&header);
        tar.extend_from_slice(data);
        let pad = (512 - (data.len() % 512)) % 512;
        tar.extend(std::iter::repeat_n(0u8, pad));
        tar.extend(std::iter::repeat_n(0u8, 1024));

        let mut enc = GzEncoder::new(Vec::new(), Compression::default());
        enc.write_all(&tar).unwrap();
        enc.finish().unwrap()
    }

    #[test]
    fn ssh_command_line_is_built_for_tunnel() {
        let mut t = SshTarget::new("box");
        t.ssh_binary = "ssh".into();
        t.user = Some("me".into());
        t.port = Some(2222);
        t.identity_file = Some(PathBuf::from("/k/id_ed25519"));
        let spec = t.command_for("~/.rustcode-server/bin/rustcode-server --stdio");
        assert_eq!(spec.program, "ssh");
        assert_eq!(
            spec.args,
            vec![
                "-T",
                "-o",
                "BatchMode=yes",
                "-o",
                "ConnectTimeout=15",
                "-o",
                "ServerAliveInterval=15",
                "-p",
                "2222",
                "-i",
                "/k/id_ed25519",
                "me@box",
                "--",
                "~/.rustcode-server/bin/rustcode-server --stdio"
            ]
        );
        let auth = RemoteAuthority::parse("ssh-remote+me@box:2222").unwrap();
        let from = SshTarget::from_authority(&auth).unwrap();
        assert_eq!(from.destination(), "me@box");
        assert_eq!(from.port, Some(2222));
        assert!(SshTarget::from_authority(&RemoteAuthority::LocalServer).is_none());
    }

    #[test]
    fn interactive_askpass_omits_batch_mode_and_enforces_host_key_ask() {
        let mut t = SshTarget::new("prod.example");
        t.ssh_binary = "ssh".into();
        t.enable_interactive_askpass(vec![
            ("SSH_ASKPASS".into(), "/tmp/askpass".into()),
            ("SSH_ASKPASS_REQUIRE".into(), "force".into()),
        ]);
        let spec = t.command_for("rustcode-server --stdio");
        assert!(!spec.args.iter().any(|a| a == "BatchMode=yes"));
        assert!(spec.args.iter().any(|a| a == "StrictHostKeyChecking=ask"));
        assert!(spec
            .env
            .iter()
            .any(|(k, v)| k == "SSH_ASKPASS_REQUIRE" && v == "force"));
    }

    #[test]
    fn parses_all_ssh_askpass_prompt_kinds_and_known_hosts() {
        let hk = parse_ssh_askpass_prompt(
            "The authenticity of host 'prod.example.com (203.0.113.10)' can't be established.\n\
             ED25519 key fingerprint is SHA256:AbCdEf123456.\n\
             Are you sure you want to continue connecting (yes/no/[fingerprint])?",
        );
        match &hk.kind {
            SshAuthPromptKind::HostKeyVerification(c) => {
                assert_eq!(c.host, "prod.example.com");
                assert_eq!(c.address.as_deref(), Some("203.0.113.10"));
                assert_eq!(c.key_type, "ED25519");
                assert_eq!(c.fingerprint, "SHA256:AbCdEf123456");
            }
            other => panic!("unexpected {other:?}"),
        }
        assert_eq!(
            format_askpass_answer(&hk.kind, &SshAuthResponse::HostKey(HostKeyDecision::Accept))
                .as_deref(),
            Some("yes")
        );
        assert_eq!(
            format_askpass_answer(&hk.kind, &SshAuthResponse::HostKey(HostKeyDecision::Reject))
                .as_deref(),
            Some("no")
        );
        assert_eq!(
            format_askpass_answer(&hk.kind, &SshAuthResponse::HostKey(HostKeyDecision::Cancel)),
            None
        );

        let pp = parse_ssh_askpass_prompt("Enter passphrase for key '/home/dev/.ssh/id_ed25519':");
        assert_eq!(
            pp.kind,
            SshAuthPromptKind::KeyPassphrase {
                key_path: Some("/home/dev/.ssh/id_ed25519".into())
            }
        );
        assert_eq!(
            format_askpass_answer(&pp.kind, &SshAuthResponse::Secret("bad\nline".into())),
            None
        );

        let otp = parse_ssh_askpass_prompt("(dev@prod) Verification code:");
        assert_eq!(otp.kind, SshAuthPromptKind::KeyboardInteractive);

        let pw = parse_ssh_askpass_prompt("dev@prod's password:");
        assert_eq!(pw.kind, SshAuthPromptKind::Password);

        let dir = tempfile::tempdir().unwrap();
        let kh = dir.path().join("known_hosts");
        let entry = KnownHostEntry {
            host: "prod.example.com".into(),
            key_type: "ssh-ed25519".into(),
            public_key_base64: "AAAAC3NzaC1lZDI1NTE5AAAAITest".into(),
        };
        assert!(append_known_host_entry(&kh, &entry).unwrap());
        assert!(!append_known_host_entry(&kh, &entry).unwrap());
        assert!(append_known_host_entry(
            &kh,
            &KnownHostEntry {
                host: "bad\nhost".into(),
                ..entry
            }
        )
        .is_err());
    }

    #[tokio::test]
    async fn askpass_broker_authenticates_with_csprng_token() {
        let prompter = Arc::new(StaticPrompter {
            reply: SshAuthResponse::Secret("hunter2".into()),
        });
        let broker = SshAskpassBroker::start(prompter).await.unwrap();
        let addr = broker.addr().to_string();
        let token = broker.token.clone();

        let good = tokio::task::spawn_blocking(move || {
            query_askpass_broker(&addr, &token, "dev@box's password:")
        })
        .await
        .unwrap()
        .unwrap();
        assert_eq!(good.as_deref(), Some("hunter2"));

        let addr2 = broker.addr().to_string();
        let bad = tokio::task::spawn_blocking(move || {
            query_askpass_broker(&addr2, "wrong-token", "dev@box's password:")
        })
        .await
        .unwrap()
        .unwrap();
        assert_eq!(bad, None);
    }

    #[test]
    fn control_socket_path_stays_below_104_byte_unix_limit() {
        let long_dir = PathBuf::from(format!("/{}", "very-long-directory-segment/".repeat(6)));
        let dest = "very-long-username@very-long-hostname.internal.corp.example.com";

        // Without XDG_RUNTIME_DIR (or when it is also too long), falls back to /tmp/rc-*.sock.
        let sock_tmp = compute_control_socket_path_for_unix_with_runtime(
            dest,
            Some(2222),
            Some(&long_dir),
            None,
        );
        assert!(
            sock_tmp.to_string_lossy().len() <= MAX_UNIX_CONTROL_PATH_BYTES,
            "path too long: {}",
            sock_tmp.display()
        );
        assert!(
            sock_tmp.to_string_lossy().starts_with("/tmp/rc-"),
            "expected /tmp fallback, got {}",
            sock_tmp.display()
        );

        let sock_long_xdg = compute_control_socket_path_for_unix_with_runtime(
            dest,
            Some(2222),
            Some(&long_dir),
            Some(&long_dir),
        );
        assert_eq!(sock_long_xdg, sock_tmp);

        // With a short XDG_RUNTIME_DIR (e.g. Linux systemd /run/user/<uid>), prefers it over /tmp.
        let sock_xdg = compute_control_socket_path_for_unix_with_runtime(
            dest,
            Some(2222),
            Some(&long_dir),
            Some(Path::new("/run/user/1001")),
        );
        assert!(sock_xdg.to_string_lossy().len() <= MAX_UNIX_CONTROL_PATH_BYTES);
        assert!(
            sock_xdg.to_string_lossy().starts_with("/run/user/1001/rc-"),
            "expected XDG_RUNTIME_DIR fallback, got {}",
            sock_xdg.display()
        );

        // Public entrypoint honors host XDG_RUNTIME_DIR (when short) or falls back to /tmp.
        let sock = compute_control_socket_path_for_unix(dest, Some(2222), Some(&long_dir));
        let sock_str = sock.to_string_lossy();
        assert!(
            sock_str.len() <= MAX_UNIX_CONTROL_PATH_BYTES,
            "path too long: {sock_str}"
        );
        let expected_xdg_prefix = std::env::var_os("XDG_RUNTIME_DIR")
            .filter(|v| !v.is_empty())
            .map(|v| {
                let b = v.to_string_lossy().replace('\\', "/");
                format!("{}/rc-", b.trim_end_matches('/'))
            })
            .filter(|p| p != "/rc-" && p.len() + 21 <= MAX_UNIX_CONTROL_PATH_BYTES);
        match expected_xdg_prefix {
            Some(prefix) => assert!(
                sock_str.starts_with(&prefix),
                "expected {prefix}*, got {sock_str}"
            ),
            None => assert!(
                sock_str.starts_with("/tmp/rc-"),
                "expected /tmp/rc-*, got {sock_str}"
            ),
        }

        let short = compute_control_socket_path_for_unix("me@box", Some(22), Some(Path::new("/tmp")));
        assert_ne!(sock, short);
    }

    #[test]
    fn cross_os_release_matrix_and_scripts() {
        assert_eq!(SUPPORTED_SERVER_PLATFORMS.len(), 8);
        let triples: HashSet<&str> = SUPPORTED_SERVER_PLATFORMS
            .iter()
            .map(|p| p.target_triple())
            .collect();
        for want in [
            "x86_64-unknown-linux-gnu",
            "aarch64-unknown-linux-gnu",
            "x86_64-unknown-linux-musl",
            "aarch64-unknown-linux-musl",
            "x86_64-apple-darwin",
            "aarch64-apple-darwin",
            "x86_64-pc-windows-msvc",
            "aarch64-pc-windows-msvc",
        ] {
            assert!(triples.contains(want), "missing triple {want}");
        }

        let sha = "a".repeat(64);
        let linux_spec = ServerReleaseSpec {
            base_url: DEFAULT_SERVER_RELEASE_BASE_URL.into(),
            version: "1.0.0".into(),
            commit: "abc1234".into(),
            platform: RemotePlatform::from_parts("linux", "aarch64", Some(RemoteLibc::Musl))
                .unwrap(),
            expected_sha256: Some(sha.clone()),
        };
        let sh = download_and_install_script_posix("~/.rustcode-server", &linux_spec).unwrap();
        assert!(sh.contains("aarch64-unknown-linux-musl.tar.gz"));
        assert!(sh.contains(&sha));
        assert!(sh.contains("bin/abc1234/rustcode-server"));

        let win_spec = ServerReleaseSpec {
            base_url: DEFAULT_SERVER_RELEASE_BASE_URL.into(),
            version: "1.0.0".into(),
            commit: "abc1234".into(),
            platform: RemotePlatform::from_parts("windows", "x86_64", None).unwrap(),
            expected_sha256: Some(sha.clone()),
        };
        let ps = powershell_download_and_install_script("~/.rustcode-server", &win_spec).unwrap();
        assert!(ps.contains("Get-FileHash -Algorithm SHA256"));
        assert!(ps.contains("Expand-Archive"));
        assert!(ps.contains("Move-Item -Force"));
        assert!(ps.contains("x86_64-pc-windows-msvc.zip"));
        let cmdline = powershell_command_line(&ps);
        assert!(cmdline.contains("-EncodedCommand "));

        assert_eq!(detect_linux_libc("musl libc (x86_64)"), RemoteLibc::Musl);
        assert_eq!(detect_linux_libc("ldd (GNU libc) 2.39"), RemoteLibc::Gnu);
        assert_eq!(
            parse_windows_platform_probe("Arm64\r\n").unwrap().arch,
            RemoteArch::Aarch64
        );
        assert!(validate_commit_id("../evil").is_err());
    }

    #[tokio::test]
    async fn download_verify_and_extract_release_archives() {
        let tar_gz = make_tar_gz("bin/rustcode-server", b"ELF-mock-binary");
        let tar_sha = sha256_hex(&tar_gz);
        let spec = ServerReleaseSpec {
            base_url: "https://example.invalid/releases".into(),
            version: "1.0.0".into(),
            commit: "deadbeef".into(),
            platform: RemotePlatform::from_parts("linux", "x86_64", Some(RemoteLibc::Gnu)).unwrap(),
            expected_sha256: None,
        };
        let mut map = HashMap::new();
        map.insert(spec.download_url().unwrap(), tar_gz);
        map.insert(
            spec.checksums_url().unwrap(),
            format!("{tar_sha}  {}\n", spec.filename()).into_bytes(),
        );
        let fetcher = MapFetcher(map);
        let downloaded = download_and_verify_release(&fetcher, &spec).await.unwrap();
        let extracted = extract_server_from_archive(&downloaded, spec.platform).unwrap();
        assert_eq!(extracted, b"ELF-mock-binary");

        // Windows zip extraction
        let mut cursor = Cursor::new(Vec::new());
        {
            let mut z = zip::ZipWriter::new(&mut cursor);
            z.start_file("rustcode-server/rustcode-server.exe", SimpleFileOptions::default())
                .unwrap();
            z.write_all(b"MZ-mock-exe").unwrap();
            z.finish().unwrap();
        }
        let win_plat = RemotePlatform::from_parts("windows", "x86_64", None).unwrap();
        assert_eq!(
            extract_server_from_archive(cursor.get_ref(), win_plat).unwrap(),
            b"MZ-mock-exe"
        );
    }

    #[test]
    fn shell_quoting() {
        assert_eq!(shell_quote("plain-word_1.2"), "plain-word_1.2");
        assert_eq!(shell_quote("a b"), "'a b'");
        assert_eq!(shell_quote("it's"), "'it'\\''s'");
        assert_eq!(shell_quote("~/dir with space/x"), "~/'dir with space/x'");
        assert_eq!(shell_quote(""), "''");
        assert_eq!(
            remote_server_command(
                "~/.rustcode-server/bin/rustcode-server",
                &["--node".into(), "/usr/bin/node".into()]
            ),
            "~/.rustcode-server/bin/rustcode-server --stdio --node /usr/bin/node"
        );
    }

    #[test]
    fn install_script_is_atomic() {
        let script = install_script("~/.rustcode-server/");
        assert_eq!(
            script,
            "mkdir -p ~/.rustcode-server/bin && cat > ~/.rustcode-server/bin/rustcode-server.tmp && \
             chmod +x ~/.rustcode-server/bin/rustcode-server.tmp && mv -f ~/.rustcode-server/bin/rustcode-server.tmp \
             ~/.rustcode-server/bin/rustcode-server && ~/.rustcode-server/bin/rustcode-server --version"
        );
    }

    #[test]
    fn uname_parsing() {
        assert_eq!(
            parse_uname("Linux x86_64\n"),
            Some(("linux".into(), "x86_64".into()))
        );
        assert_eq!(
            parse_uname("Darwin arm64"),
            Some(("macos".into(), "aarch64".into()))
        );
        assert_eq!(
            parse_uname("MINGW64_NT-10.0 x86_64"),
            Some(("windows".into(), "x86_64".into()))
        );
        assert_eq!(parse_uname(""), None);
        assert!(platform_matches_local(
            std::env::consts::OS,
            std::env::consts::ARCH
        ));
        assert!(!platform_matches_local("plan9", "mips"));
    }

    #[test]
    fn ssh_config_parsing_match_blocks_and_tokens() {
        let text = r#"
# global
ServerAliveInterval 30

Host build-box
    HostName 10.1.2.3
    User dev
    Port 2200
    IdentityFile ~/.ssh/build-%r@%h:%p
    ControlMaster auto
    ControlPath ~/.ssh/cm-%r@%n:%p

Host "quoted alias" other
  HostName=other.example.com

Host *.corp !secret.corp
    User corpuser
    ProxyJump bastion

Match host foo
    User matched-foo
    Port 2229

Match originalhost web-* user ops
    ForwardAgent yes

Host *
    IdentityFile ~/.ssh/id_ed25519
    User fallback
"#;
        let cfg = SshConfig::parse(text);
        assert_eq!(
            cfg.host_aliases(),
            vec!["build-box", "quoted alias", "other"]
        );
        let r = cfg.resolve("build-box");
        assert_eq!(r.hostname, "10.1.2.3");
        assert_eq!(r.user.as_deref(), Some("dev"));
        assert_eq!(r.port, Some(2200));
        assert_eq!(
            r.identity_files,
            vec!["~/.ssh/build-dev@10.1.2.3:2200", "~/.ssh/id_ed25519"]
        );
        assert_eq!(r.control_master.as_deref(), Some("auto"));
        assert_eq!(
            r.control_path.as_deref(),
            Some("~/.ssh/cm-dev@build-box:2200")
        );

        let r = cfg.resolve("web.corp");
        assert_eq!(r.user.as_deref(), Some("corpuser"));
        assert_eq!(r.proxy_jump.as_deref(), Some("bastion"));
        assert_eq!(r.port, None);

        let r = cfg.resolve("secret.corp");
        assert_eq!(r.user.as_deref(), Some("fallback"));
        assert_eq!(r.proxy_jump, None);

        // Match blocks are now evaluated via lifted ssh_config.rs!
        let foo = cfg.resolve("foo");
        assert_eq!(foo.user.as_deref(), Some("matched-foo"));
        assert_eq!(foo.port, Some(2229));

        let ops_web = cfg.resolve_with_context("web-1", "ops", false);
        assert_eq!(ops_web.forward_agent.as_deref(), Some("yes"));
        let non_ops_web = cfg.resolve_with_context("web-1", "alice", false);
        assert_eq!(non_ops_web.forward_agent, None);

        assert_eq!(cfg.resolve("other").hostname, "other.example.com");
        assert_eq!(cfg.resolve("unknown").hostname, "unknown");
    }

    #[test]
    fn ssh_config_includes_are_followed_and_cycles_guarded() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("conf.d")).unwrap();
        std::fs::write(
            root.join("conf.d/a.conf"),
            "Host inc-a\n  HostName a.example\nInclude conf.d/b.conf\n",
        )
        .unwrap();
        std::fs::write(
            root.join("conf.d/b.conf"),
            "Host inc-b\n  Port 2022\nInclude conf.d/a.conf\n",
        )
        .unwrap();
        std::fs::write(
            root.join("config"),
            "Include conf.d/*.conf\nHost main\n  User x\n",
        )
        .unwrap();
        let cfg = SshConfig::load(&root.join("config"));
        assert_eq!(cfg.host_aliases(), vec!["inc-a", "inc-b", "main"]);
        assert_eq!(cfg.resolve("inc-b").port, Some(2022));
    }

    #[test]
    fn glob_matching() {
        assert!(glob_match("*.corp", "a.corp"));
        assert!(glob_match("h?st", "HOST"));
        assert!(!glob_match("*.corp", "corp"));
        assert!(glob_match("*", ""));
        assert!(glob_match("a*b*c", "aXXbYYc"));
        assert!(!glob_match("a*b*c", "aXXbYY"));
    }
}
