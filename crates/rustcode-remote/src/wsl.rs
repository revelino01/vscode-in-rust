//! Remote - WSL (`wsl+<distro>`): distro discovery (`wsl.exe --list --verbose` with
//! UTF-16LE decoding), Windows <-> WSL path translation, and [`WslTransport`] launching
//! `rustcode-server` inside a WSL distribution over stdio.
//!
//! Uses a mockable [`WslRunner`] trait so discovery, probing, and transport tests run
//! deterministically across Windows, Linux, and macOS CI.

use crate::authority::{validate_wsl_distro_name, RemoteAuthority};
use crate::mux::BoxFuture;
use crate::protocol::RemoteError;
use crate::ssh::{self, DEFAULT_REMOTE_INSTALL_DIR};
use crate::transport::{CommandSpec, TransportSpec};
use serde::{Deserialize, Serialize};
use std::process::Stdio;

/// Default WSL executable name (overridable via `$RUSTCODE_WSL_BIN`).
pub const DEFAULT_WSL_BINARY: &str = "wsl.exe";

/// Raw stdout/stderr bytes returned by a WSL command (needed for UTF-16LE output from `wsl.exe`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RawCommandOutput {
    pub status: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

impl RawCommandOutput {
    pub fn success(&self) -> bool {
        self.status == Some(0)
    }
}

/// Runs `wsl.exe` commands returning raw bytes so UTF-16LE output is decoded reliably.
pub trait WslRunner: Send + Sync {
    fn run_raw(
        &self,
        program: &str,
        args: &[String],
    ) -> BoxFuture<Result<RawCommandOutput, RemoteError>>;
}

/// Live [`WslRunner`] backed by `tokio::process::Command`.
#[derive(Debug, Clone, Default)]
pub struct SystemWslRunner;

impl WslRunner for SystemWslRunner {
    fn run_raw(
        &self,
        program: &str,
        args: &[String],
    ) -> BoxFuture<Result<RawCommandOutput, RemoteError>> {
        let program = program.to_string();
        let args = args.to_vec();
        Box::pin(async move {
            let mut cmd = tokio::process::Command::new(&program);
            cmd.args(&args)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true);
            #[cfg(windows)]
            {
                const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                cmd.creation_flags(CREATE_NO_WINDOW);
            }
            let out = cmd.output().await.map_err(|e| {
                RemoteError::new(
                    RemoteError::UNAVAILABLE,
                    format!("failed to run {program}: {e}"),
                )
            })?;
            Ok(RawCommandOutput {
                status: out.status.code(),
                stdout: out.stdout,
                stderr: out.stderr,
            })
        })
    }
}

/// Lifecycle state reported by `wsl.exe --list --verbose`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WslDistroState {
    Running,
    Stopped,
    Installing,
    Uninstalling,
    Converting,
    Unknown(String),
}

impl WslDistroState {
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "running" => Self::Running,
            "stopped" => Self::Stopped,
            "installing" => Self::Installing,
            "uninstalling" => Self::Uninstalling,
            "converting" => Self::Converting,
            _ => Self::Unknown(raw.trim().to_string()),
        }
    }

    pub fn as_label(&self) -> &str {
        match self {
            Self::Running => "Running",
            Self::Stopped => "Stopped",
            Self::Installing => "Installing",
            Self::Uninstalling => "Uninstalling",
            Self::Converting => "Converting",
            Self::Unknown(s) => s.as_str(),
        }
    }
}

/// A WSL distribution discovered from `wsl.exe --list --verbose`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WslDistro {
    pub name: String,
    pub state: WslDistroState,
    pub version: u8,
    pub is_default: bool,
}

impl WslDistro {
    /// Whether this distro is an internal infrastructure distro (e.g. Docker Desktop).
    pub fn is_internal(&self) -> bool {
        matches!(
            self.name.to_ascii_lowercase().as_str(),
            "docker-desktop" | "docker-desktop-data" | "rancher-desktop-data"
        )
    }

    pub fn authority(&self) -> RemoteAuthority {
        RemoteAuthority::Wsl {
            distro: self.name.clone(),
        }
    }
}

/// Resolve the configured `wsl.exe` executable (`$RUSTCODE_WSL_BIN` or `wsl.exe`).
pub fn resolve_wsl_binary() -> String {
    std::env::var("RUSTCODE_WSL_BIN")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_WSL_BINARY.to_string())
}

/// Validate an optional Linux username passed to `wsl.exe -u <user>`.
pub fn validate_wsl_user(user: &str) -> Result<(), RemoteError> {
    if user.is_empty() || user.len() > 64 {
        return Err(RemoteError::invalid_params("invalid WSL username length"));
    }
    if user.starts_with('-') {
        return Err(RemoteError::invalid_params(
            "WSL username must not start with '-'",
        ));
    }
    if !user
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
    {
        return Err(RemoteError::invalid_params(format!(
            "WSL username '{user}' contains invalid characters"
        )));
    }
    Ok(())
}

/// Decode raw `wsl.exe` stdout/stderr bytes (UTF-16LE with/without BOM, UTF-16BE with BOM,
/// or UTF-8 with/without BOM). Windows `wsl.exe --list` outputs UTF-16LE by default unless
/// `WSL_UTF8=1` is set.
pub fn decode_wsl_output(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return String::new();
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        return decode_utf16_le(rest);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        return decode_utf16_be(rest);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(rest).replace('\0', "");
    }
    // Heuristic for BOM-less UTF-16LE emitted by Windows `wsl.exe`:
    // even byte count and a high ratio of NUL odd-indexed bytes.
    if bytes.len() >= 2 && bytes.len().is_multiple_of(2) {
        let chunks = bytes.as_chunks::<2>().0;
        let pairs = chunks.len();
        let odd_nuls = chunks.iter().filter(|c| c[1] == 0).count();
        let even_nuls = chunks.iter().filter(|c| c[0] == 0).count();
        if odd_nuls > 0 && odd_nuls * 3 >= pairs && odd_nuls > even_nuls {
            return decode_utf16_le(bytes);
        }
        if even_nuls > 0 && even_nuls * 3 >= pairs && even_nuls > odd_nuls {
            return decode_utf16_be(bytes);
        }
    }
    String::from_utf8_lossy(bytes).replace('\0', "")
}

fn decode_utf16_le(bytes: &[u8]) -> String {
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&c| u16::from_le_bytes(c))
        .filter(|&u| u != 0)
        .collect();
    String::from_utf16_lossy(&units)
}

fn decode_utf16_be(bytes: &[u8]) -> String {
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&c| u16::from_be_bytes(c))
        .filter(|&u| u != 0)
        .collect();
    String::from_utf16_lossy(&units)
}

/// Parse raw output bytes from `wsl.exe --list --verbose` (UTF-16LE or UTF-8).
/// Unsafe/malformed distro names are filtered out defensively.
pub fn parse_wsl_list_verbose(bytes: &[u8]) -> Vec<WslDistro> {
    let text = decode_wsl_output(bytes);
    let mut distros = Vec::new();
    for raw_line in text.lines() {
        let line = raw_line.trim_end_matches('\r');
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let (is_default, body) = match trimmed.strip_prefix('*') {
            Some(rest) => (true, rest.trim()),
            None => (false, trimmed),
        };
        let cols: Vec<&str> = body.split_whitespace().collect();
        if cols.len() < 3 {
            continue;
        }
        // Version column is the final integer token (1 or 2). The header line has non-numeric
        // text in the final column (e.g. `VERSION` or localized equivalents).
        let Ok(version) = cols[cols.len() - 1].parse::<u8>() else {
            continue;
        };
        let state_raw = cols[cols.len() - 2];
        let name = cols[..cols.len() - 2].join(" ");
        if validate_wsl_distro_name(&name).is_err() {
            continue;
        }
        distros.push(WslDistro {
            name,
            state: WslDistroState::parse(state_raw),
            version,
            is_default,
        });
    }
    distros
}

/// Pick the default WSL distribution (explicit `*` default first, otherwise first non-internal
/// distro, otherwise first distro).
pub fn default_distro(distros: &[WslDistro]) -> Option<&WslDistro> {
    distros
        .iter()
        .find(|d| d.is_default && !d.is_internal())
        .or_else(|| distros.iter().find(|d| !d.is_internal()))
        .or_else(|| distros.iter().find(|d| d.is_default))
        .or_else(|| distros.first())
}

/// Parse a Windows WSL UNC path (`\\wsl.localhost\<distro>\...` or `\\wsl$\<distro>\...`)
/// into `(distro, posix_path)`.
pub fn parse_wsl_unc_path(path: &str) -> Option<(String, String)> {
    let normalized = path.replace('/', "\\");
    let rest = normalized
        .strip_prefix(r"\\wsl.localhost\")
        .or_else(|| normalized.strip_prefix(r"\\WSL.LOCALHOST\"))
        .or_else(|| {
            let lower = normalized.to_ascii_lowercase();
            if lower.starts_with(r"\\wsl.localhost\") {
                Some(&normalized[r"\\wsl.localhost\".len()..])
            } else if lower.starts_with(r"\\wsl$\") {
                Some(&normalized[r"\\wsl$\".len()..])
            } else {
                None
            }
        })?;
    let (distro, tail) = match rest.find('\\') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };
    validate_wsl_distro_name(distro).ok()?;
    let mut posix = tail.replace('\\', "/");
    if posix.is_empty() {
        posix.push('/');
    } else if !posix.starts_with('/') {
        posix.insert(0, '/');
    }
    while posix.len() > 1 && posix.ends_with('/') {
        posix.pop();
    }
    Some((distro.to_string(), posix))
}

/// Translate a Windows path into a WSL Linux path:
/// - `\\wsl.localhost\<distro>\home\user\proj` -> `/home/user/proj`
/// - `\\wsl$\<distro>\home\user\proj` -> `/home/user/proj`
/// - `C:\Users\me\proj` (or `c:/Users/me/proj`) -> `/mnt/c/Users/me/proj`
/// - `C:\` -> `/mnt/c`
pub fn windows_to_wsl_path(win_path: &str) -> Option<String> {
    let trimmed = win_path.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return None;
    }
    if let Some((_, posix)) = parse_wsl_unc_path(trimmed) {
        return Some(posix);
    }
    let stripped = trimmed.strip_prefix(r"\\?\").unwrap_or(trimmed);
    let bytes = stripped.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        let drive = (bytes[0] as char).to_ascii_lowercase();
        let tail = &stripped[2..];
        if !tail.is_empty() && !tail.starts_with(['\\', '/']) {
            // Drive-relative paths like `C:foo` cannot be translated unambiguously.
            return None;
        }
        let rest = tail.replace('\\', "/");
        let rest = rest.trim_matches('/');
        if rest.is_empty() {
            return Some(format!("/mnt/{drive}"));
        }
        return Some(format!("/mnt/{drive}/{rest}"));
    }
    None
}

/// Translate a WSL Linux path to a Windows UNC path `\\wsl.localhost\<distro>\...`.
pub fn wsl_to_unc_path(wsl_path: &str, distro: &str) -> Result<String, RemoteError> {
    validate_wsl_distro_name(distro).map_err(RemoteError::invalid_params)?;
    if wsl_path.contains('\0') {
        return Err(RemoteError::invalid_params("WSL path contains NUL byte"));
    }
    let cleaned = wsl_path.trim().replace('\\', "/");
    let trimmed = cleaned.trim_start_matches('/');
    if trimmed.is_empty() {
        return Ok(format!(r"\\wsl.localhost\{distro}\"));
    }
    let win_tail = trimmed
        .split('/')
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\\");
    Ok(format!(r"\\wsl.localhost\{distro}\{win_tail}"))
}

/// Translate a WSL Linux path into a Windows path:
/// - `/mnt/c/Users/me/proj` -> `C:\Users\me\proj`
/// - `/mnt/c` -> `C:\`
/// - `/home/user/proj` -> `\\wsl.localhost\<distro>\home\user\proj`
pub fn wsl_to_windows_path(wsl_path: &str, distro: &str) -> Result<String, RemoteError> {
    validate_wsl_distro_name(distro).map_err(RemoteError::invalid_params)?;
    if wsl_path.contains('\0') {
        return Err(RemoteError::invalid_params("WSL path contains NUL byte"));
    }
    let cleaned = wsl_path.trim().replace('\\', "/");
    if let Some(after_mnt) = cleaned.strip_prefix("/mnt/") {
        let bytes = after_mnt.as_bytes();
        if let Some(&drive_byte) = bytes.first() {
            if drive_byte.is_ascii_alphabetic()
                && (bytes.len() == 1 || bytes[1] == b'/')
            {
                let drive = (drive_byte as char).to_ascii_uppercase();
                let tail = if bytes.len() > 2 {
                    after_mnt[2..]
                        .split('/')
                        .filter(|s| !s.is_empty())
                        .collect::<Vec<_>>()
                        .join("\\")
                } else {
                    String::new()
                };
                return if tail.is_empty() {
                    Ok(format!("{drive}:\\"))
                } else {
                    Ok(format!("{drive}:\\{tail}"))
                };
            }
        }
    }
    wsl_to_unc_path(&cleaned, distro)
}

/// Transport descriptor for launching `rustcode-server --stdio` inside a WSL distribution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WslTransport {
    pub distro: String,
    pub wsl_binary: String,
    pub user: Option<String>,
    pub server_path: String,
    pub extra_args: Vec<String>,
}

impl WslTransport {
    /// Construct a validated [`WslTransport`] for `distro`.
    pub fn new(distro: impl Into<String>) -> Result<Self, RemoteError> {
        let distro = distro.into();
        validate_wsl_distro_name(&distro).map_err(RemoteError::invalid_params)?;
        Ok(Self {
            distro,
            wsl_binary: resolve_wsl_binary(),
            user: None,
            server_path: ssh::remote_server_path(DEFAULT_REMOTE_INSTALL_DIR),
            extra_args: Vec::new(),
        })
    }

    pub fn from_authority(authority: &RemoteAuthority) -> Result<Option<Self>, RemoteError> {
        match authority {
            RemoteAuthority::Wsl { distro } => Self::new(distro.clone()).map(Some),
            _ => Ok(None),
        }
    }

    pub fn with_wsl_binary(mut self, binary: impl Into<String>) -> Self {
        self.wsl_binary = binary.into();
        self
    }

    pub fn with_user(mut self, user: Option<String>) -> Result<Self, RemoteError> {
        if let Some(u) = &user {
            validate_wsl_user(u)?;
        }
        self.user = user;
        Ok(self)
    }

    pub fn with_server_path(mut self, path: impl Into<String>) -> Self {
        self.server_path = path.into();
        self
    }

    pub fn with_extra_args(mut self, args: Vec<String>) -> Self {
        self.extra_args = args;
        self
    }

    /// Build the `wsl.exe -d <distro> [-u <user>] -- <cmd>` command specification.
    pub fn command_for(&self, argv: &[String]) -> Result<CommandSpec, RemoteError> {
        validate_wsl_distro_name(&self.distro).map_err(RemoteError::invalid_params)?;
        if let Some(u) = &self.user {
            validate_wsl_user(u)?;
        }
        if argv.is_empty() {
            return Err(RemoteError::invalid_params("WSL command argv is empty"));
        }
        let mut spec = CommandSpec::new(self.wsl_binary.clone())
            .arg("-d")
            .arg(self.distro.clone());
        if let Some(u) = &self.user {
            spec = spec.arg("-u").arg(u.clone());
        }
        spec = spec.arg("--").args(argv.iter().cloned());
        Ok(spec)
    }

    /// Build the `CommandSpec` launching `rustcode-server --stdio` inside the distro.
    pub fn server_command_spec(&self) -> Result<CommandSpec, RemoteError> {
        if self.server_path.trim().is_empty() || self.server_path.contains('\0') {
            return Err(RemoteError::invalid_params("invalid WSL server path"));
        }
        // `wsl.exe --` execs directly without expanding `~/`; wrap in `sh -lc exec ...`
        // only when tilde expansion is needed.
        if self.server_path.starts_with("~/") {
            let cmd = format!(
                "exec {}",
                ssh::remote_server_command(&self.server_path, &self.extra_args)
            );
            self.command_for(&["sh".to_string(), "-lc".to_string(), cmd])
        } else {
            let mut argv = vec![self.server_path.clone(), "--stdio".to_string()];
            argv.extend(self.extra_args.iter().cloned());
            self.command_for(&argv)
        }
    }

    /// Convert into a [`TransportSpec::Command`] ready for [`crate::open_transport`].
    pub fn transport_spec(&self) -> Result<TransportSpec, RemoteError> {
        Ok(TransportSpec::Command {
            spec: self.server_command_spec()?,
            description: format!("wsl {}", self.distro),
        })
    }
}

/// Discover installed WSL distributions via `wsl.exe --list --verbose`.
pub async fn discover_distros_with(
    runner: &dyn WslRunner,
    wsl_binary: &str,
) -> Result<Vec<WslDistro>, RemoteError> {
    let args = vec!["--list".to_string(), "--verbose".to_string()];
    let out = runner.run_raw(wsl_binary, &args).await?;
    if !out.success() {
        let stderr = decode_wsl_output(&out.stderr);
        let stdout = decode_wsl_output(&out.stdout);
        let detail = if !stderr.trim().is_empty() {
            stderr.trim().to_string()
        } else {
            stdout.trim().to_string()
        };
        return Err(RemoteError::new(
            RemoteError::UNAVAILABLE,
            format!("wsl --list --verbose failed: {detail}"),
        ));
    }
    Ok(parse_wsl_list_verbose(&out.stdout))
}

/// Discover installed WSL distributions using the live `wsl.exe` binary.
pub async fn discover_distros() -> Result<Vec<WslDistro>, RemoteError> {
    discover_distros_with(&SystemWslRunner, &resolve_wsl_binary()).await
}

/// Synchronous WSL distribution discovery helper for workbench UI background threads.
pub fn discover_distros_sync() -> Result<Vec<WslDistro>, String> {
    let wsl = resolve_wsl_binary();
    let mut cmd = std::process::Command::new(&wsl);
    cmd.args(["--list", "--verbose"]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let out = cmd
        .output()
        .map_err(|e| format!("Could not run '{wsl} --list --verbose': {e}"))?;
    if !out.status.success() {
        let err = decode_wsl_output(&out.stderr);
        let msg = if err.trim().is_empty() {
            decode_wsl_output(&out.stdout)
        } else {
            err
        };
        return Err(msg.trim().to_string());
    }
    Ok(parse_wsl_list_verbose(&out.stdout))
}

/// Resolve the default WSL distribution name via `runner`.
pub async fn resolve_default_distro_with(
    runner: &dyn WslRunner,
    wsl_binary: &str,
) -> Result<String, RemoteError> {
    let distros = discover_distros_with(runner, wsl_binary).await?;
    default_distro(&distros)
        .map(|d| d.name.clone())
        .ok_or_else(|| {
            RemoteError::new(
                RemoteError::UNAVAILABLE,
                "no WSL distributions are installed",
            )
        })
}

/// Probe `(os, arch)` inside a WSL distribution (`uname -s -m`).
pub async fn probe_wsl_platform(
    runner: &dyn WslRunner,
    transport: &WslTransport,
) -> Result<(String, String), RemoteError> {
    let spec = transport.command_for(&["uname".into(), "-s".into(), "-m".into()])?;
    let out = runner.run_raw(&spec.program, &spec.args).await?;
    if !out.success() {
        return Err(RemoteError::new(
            RemoteError::UNAVAILABLE,
            format!(
                "wsl {} uname failed: {}",
                transport.distro,
                decode_wsl_output(&out.stderr).trim()
            ),
        ));
    }
    let text = decode_wsl_output(&out.stdout);
    ssh::parse_uname(&text).ok_or_else(|| {
        RemoteError::new(
            RemoteError::PROTOCOL,
            format!("unexpected uname output from WSL: {text}"),
        )
    })
}

/// Query the installed `rustcode-server --version` inside a WSL distribution, if present.
pub async fn installed_server_version_with(
    runner: &dyn WslRunner,
    transport: &WslTransport,
) -> Option<String> {
    let argv = if transport.server_path.starts_with("~/") {
        vec![
            "sh".into(),
            "-lc".into(),
            format!("{} --version", ssh::shell_quote(&transport.server_path)),
        ]
    } else {
        vec![transport.server_path.clone(), "--version".into()]
    };
    let spec = transport.command_for(&argv).ok()?;
    let out = runner.run_raw(&spec.program, &spec.args).await.ok()?;
    if !out.success() {
        return None;
    }
    let text = decode_wsl_output(&out.stdout).trim().to_string();
    (!text.is_empty()).then_some(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use parking_lot::Mutex;
    use std::collections::VecDeque;

    fn to_utf16_le(text: &str, with_bom: bool) -> Vec<u8> {
        let mut out = Vec::new();
        if with_bom {
            out.extend_from_slice(&[0xFF, 0xFE]);
        }
        for unit in text.encode_utf16() {
            out.extend_from_slice(&unit.to_le_bytes());
        }
        out
    }

    #[derive(Default)]
    struct MockWslRunner {
        calls: Mutex<Vec<(String, Vec<String>)>>,
        responses: Mutex<VecDeque<RawCommandOutput>>,
    }

    impl MockWslRunner {
        fn push_ok(&self, stdout: Vec<u8>) {
            self.responses.lock().push_back(RawCommandOutput {
                status: Some(0),
                stdout,
                stderr: Vec::new(),
            });
        }
    }

    impl WslRunner for MockWslRunner {
        fn run_raw(
            &self,
            program: &str,
            args: &[String],
        ) -> BoxFuture<Result<RawCommandOutput, RemoteError>> {
            self.calls
                .lock()
                .push((program.to_string(), args.to_vec()));
            let out = self
                .responses
                .lock()
                .pop_front()
                .unwrap_or_else(|| RawCommandOutput {
                    status: Some(1),
                    stdout: Vec::new(),
                    stderr: b"no mock response".to_vec(),
                });
            Box::pin(async move { Ok(out) })
        }
    }

    #[test]
    fn parses_utf16le_wsl_list_verbose_with_and_without_bom() {
        let sample = "\
  NAME                   STATE           VERSION\r\n\
* Ubuntu-22.04           Running         2\r\n\
  Debian                 Stopped         2\r\n\
  docker-desktop         Running         2\r\n\
  Legacy                 Stopped         1\r\n\
  --malicious            Running         2\r\n";

        for raw in [
            to_utf16_le(sample, true),
            to_utf16_le(sample, false),
            sample.as_bytes().to_vec(),
        ] {
            let list = parse_wsl_list_verbose(&raw);
            assert_eq!(list.len(), 4);
            assert_eq!(
                list[0],
                WslDistro {
                    name: "Ubuntu-22.04".into(),
                    state: WslDistroState::Running,
                    version: 2,
                    is_default: true,
                }
            );
            assert_eq!(list[1].name, "Debian");
            assert_eq!(list[1].state, WslDistroState::Stopped);
            assert!(!list[1].is_default);
            assert!(list[2].is_internal());
            assert_eq!(list[3].version, 1);
            assert_eq!(default_distro(&list).map(|d| d.name.as_str()), Some("Ubuntu-22.04"));
        }
    }

    #[test]
    fn default_distro_skips_docker_desktop_when_possible() {
        let list = vec![
            WslDistro {
                name: "docker-desktop".into(),
                state: WslDistroState::Running,
                version: 2,
                is_default: true,
            },
            WslDistro {
                name: "Ubuntu".into(),
                state: WslDistroState::Stopped,
                version: 2,
                is_default: false,
            },
        ];
        assert_eq!(default_distro(&list).map(|d| d.name.as_str()), Some("Ubuntu"));
    }

    #[test]
    fn translates_windows_and_wsl_paths_bidirectionally() {
        assert_eq!(
            windows_to_wsl_path(r"C:\Users\me\my proj").as_deref(),
            Some("/mnt/c/Users/me/my proj")
        );
        assert_eq!(windows_to_wsl_path(r"D:\").as_deref(), Some("/mnt/d"));
        assert_eq!(
            windows_to_wsl_path(r"\\?\C:\src\app").as_deref(),
            Some("/mnt/c/src/app")
        );
        assert_eq!(
            windows_to_wsl_path(r"\\wsl.localhost\Ubuntu-22.04\home\user\proj").as_deref(),
            Some("/home/user/proj")
        );
        assert_eq!(
            windows_to_wsl_path(r"\\wsl$\Debian\etc\hosts").as_deref(),
            Some("/etc/hosts")
        );
        assert_eq!(
            parse_wsl_unc_path(r"\\wsl.localhost\Ubuntu\home\user"),
            Some(("Ubuntu".into(), "/home/user".into()))
        );
        assert_eq!(parse_wsl_unc_path(r"\\wsl.localhost\-bad\etc"), None);
        assert_eq!(windows_to_wsl_path("C:relative"), None);
        assert_eq!(windows_to_wsl_path("C:\\a\0b"), None);

        assert_eq!(
            wsl_to_windows_path("/mnt/c/Users/me/proj", "Ubuntu").unwrap(),
            r"C:\Users\me\proj"
        );
        assert_eq!(wsl_to_windows_path("/mnt/e", "Ubuntu").unwrap(), r"E:\");
        assert_eq!(
            wsl_to_windows_path("/home/user/proj", "Ubuntu-22.04").unwrap(),
            r"\\wsl.localhost\Ubuntu-22.04\home\user\proj"
        );
        assert_eq!(
            wsl_to_unc_path("/mnt/c/foo", "Ubuntu").unwrap(),
            r"\\wsl.localhost\Ubuntu\mnt\c\foo"
        );
        assert!(wsl_to_windows_path("/home/user", "-bad").is_err());
        assert!(wsl_to_windows_path("/home/user\0", "Ubuntu").is_err());
    }

    #[test]
    fn wsl_transport_builds_safe_command_specs() {
        assert!(WslTransport::new("-exec").is_err());
        assert!(WslTransport::new("Ubuntu;id").is_err());
        assert!(WslTransport::new("Ubuntu\0").is_err());

        let t = WslTransport::new("Ubuntu")
            .unwrap()
            .with_wsl_binary("wsl.exe")
            .with_server_path("/opt/rustcode-server")
            .with_user(Some("dev".into()))
            .unwrap();
        let spec = t.server_command_spec().unwrap();
        assert_eq!(spec.program, "wsl.exe");
        assert_eq!(
            spec.args,
            vec!["-d", "Ubuntu", "-u", "dev", "--", "/opt/rustcode-server", "--stdio"]
        );

        let tilde = WslTransport::new("Ubuntu")
            .unwrap()
            .with_wsl_binary("wsl.exe");
        let tspec = tilde.server_command_spec().unwrap();
        assert_eq!(
            tspec.args,
            vec![
                "-d",
                "Ubuntu",
                "--",
                "sh",
                "-lc",
                "exec ~/.rustcode-server/bin/rustcode-server --stdio"
            ]
        );
        assert!(WslTransport::new("Ubuntu")
            .unwrap()
            .with_user(Some("-root".into()))
            .is_err());
    }

    #[tokio::test]
    async fn mock_runner_discovers_and_probes_cross_platform() {
        let runner = MockWslRunner::default();
        let list_out = to_utf16_le("  NAME STATE VERSION\r\n* Ubuntu Running 2\r\n", true);
        runner.push_ok(list_out);
        runner.push_ok(b"Linux x86_64\n".to_vec());
        runner.push_ok(b"rustcode-server 1.0.0\n".to_vec());

        let distro = resolve_default_distro_with(&runner, "wsl.exe").await.unwrap();
        assert_eq!(distro, "Ubuntu");
        let transport = WslTransport::new(distro)
            .unwrap()
            .with_wsl_binary("wsl.exe")
            .with_server_path("/usr/local/bin/rustcode-server");
        let (os, arch) = probe_wsl_platform(&runner, &transport).await.unwrap();
        assert_eq!((os.as_str(), arch.as_str()), ("linux", "x86_64"));
        let ver = installed_server_version_with(&runner, &transport).await;
        assert_eq!(ver.as_deref(), Some("rustcode-server 1.0.0"));
        assert_eq!(runner.calls.lock().len(), 3);
    }
}
