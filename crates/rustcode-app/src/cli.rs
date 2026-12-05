//! Command-line interface parser and execution helpers for the `rustcode` binary.

use serde::{Deserialize, Serialize};
use std::ffi::OsString;
use std::fmt;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// Default maximum bytes read when capturing stdin via `-` (64 MiB).
pub const DEFAULT_STDIN_MAX_BYTES: usize = 64 * 1024 * 1024;

static TRANSIENT_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Target file and 1-based cursor position parsed from `--goto <file:line[:col]>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GotoTarget {
    pub path: PathBuf,
    pub line: usize,
    pub column: usize,
}

impl GotoTarget {
    pub fn line_zero_based(&self) -> usize {
        self.line.saturating_sub(1)
    }

    pub fn col_zero_based(&self) -> usize {
        self.column.saturating_sub(1)
    }
}

/// Two-file diff request parsed from `-d` / `--diff <file1> <file2>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffTarget {
    pub left: PathBuf,
    pub right: PathBuf,
}

/// Three-way merge request parsed from `-m` / `--merge <path1> <path2> <base> <result>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergeTarget {
    pub path1: PathBuf,
    pub path2: PathBuf,
    pub base: PathBuf,
    pub result: PathBuf,
}

/// Supported log verbosity levels for `--log <level>` and `--log <ext>:<level>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogLevel {
    Critical,
    Error,
    Warn,
    Info,
    Debug,
    Trace,
    Off,
}

impl LogLevel {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "critical" => Some(Self::Critical),
            "error" => Some(Self::Error),
            "warn" | "warning" => Some(Self::Warn),
            "info" => Some(Self::Info),
            "debug" => Some(Self::Debug),
            "trace" => Some(Self::Trace),
            "off" => Some(Self::Off),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Critical => "critical",
            Self::Error => "error",
            Self::Warn => "warn",
            Self::Info => "info",
            Self::Debug => "debug",
            Self::Trace => "trace",
            Self::Off => "off",
        }
    }
}

impl fmt::Display for LogLevel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Parsed `--log` entry (`<level>` for global verbosity or `<target>:<level>` for a
/// specific extension / component logger).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogSpec {
    pub target: Option<String>,
    pub level: LogLevel,
}

impl LogSpec {
    pub fn parse(raw: &str) -> Result<Self, CliError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(CliError::EmptyValue("--log".to_string()));
        }
        if let Some((target, level_str)) = trimmed.rsplit_once(':') {
            let target = target.trim();
            if target.is_empty() {
                return Err(CliError::InvalidValue {
                    flag: "--log".to_string(),
                    value: raw.to_string(),
                    reason: "extension or logger target before ':' cannot be empty".to_string(),
                });
            }
            let level = LogLevel::parse(level_str).ok_or_else(|| CliError::InvalidValue {
                flag: "--log".to_string(),
                value: raw.to_string(),
                reason: "expected level critical|error|warn|info|debug|trace|off".to_string(),
            })?;
            return Ok(Self {
                target: Some(target.to_string()),
                level,
            });
        }
        let level = LogLevel::parse(trimmed).ok_or_else(|| CliError::InvalidValue {
            flag: "--log".to_string(),
            value: raw.to_string(),
            reason: "expected level critical|error|warn|info|debug|trace|off or <ext>:<level>"
                .to_string(),
        })?;
        Ok(Self {
            target: None,
            level,
        })
    }
}

/// Options parsed for the `rustcode serve-web` subcommand.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServeWebOptions {
    pub host: String,
    pub port: u16,
    pub without_connection_token: bool,
    pub connection_token: Option<String>,
    pub connection_token_file: Option<PathBuf>,
    pub accept_server_license_terms: bool,
    pub server_base_path: Option<String>,
}

impl Default for ServeWebOptions {
    fn default() -> Self {
        Self {
            host: "127.0.0.1".to_string(),
            port: 8000,
            without_connection_token: false,
            connection_token: None,
            connection_token_file: None,
            accept_server_license_terms: false,
            server_base_path: None,
        }
    }
}

/// Resolved startup execution mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartupMode {
    Headless,
    Desktop,
}

/// Parsed CLI flags, subcommands, and positional paths.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CliOptions {
    pub paths: Vec<PathBuf>,
    pub goto: Vec<GotoTarget>,
    /// `-d` / `--diff <file1> <file2>` pairs.
    pub diff: Vec<DiffTarget>,
    /// `-m` / `--merge <path1> <path2> <base> <result>`.
    pub merge: Option<MergeTarget>,
    /// `-a` / `--add <folder>` (repeatable).
    pub add_folders: Vec<PathBuf>,
    /// `--remove <folder>` (repeatable).
    pub remove_folders: Vec<PathBuf>,
    /// `-w` / `--wait`: wait for the opened files/window to close before returning.
    pub wait: bool,
    /// `-`: read stdin into an untitled buffer.
    pub read_stdin: bool,
    pub headless: bool,
    pub gui: bool,
    pub new_window: bool,
    pub reuse_window: bool,
    pub user_data_dir: Option<PathBuf>,
    pub extensions_dir: Option<PathBuf>,
    /// `--profile <name>`: launch with the named user profile.
    pub profile: Option<String>,
    /// `--transient`: launch with an ephemeral isolated user-data + extensions session cleaned on exit.
    pub transient: bool,
    pub locale: Option<String>,
    /// `--disable-extensions`: disable all extensions.
    pub disable_extensions: bool,
    /// `--disable-extension <id>`: disable individual extension(s) for this session (repeatable).
    pub disable_extension: Vec<String>,
    /// `--list-extensions`: print installed extensions and exit.
    pub list_extensions: bool,
    /// `--show-versions`: with `--list-extensions`, include `@version`.
    pub show_versions: bool,
    /// `--category <cat>`: with `--list-extensions`, filter by extension category.
    pub extension_category: Option<String>,
    /// `--install-extension <id[@version]|path.vsix>` (repeatable).
    pub install_extensions: Vec<String>,
    /// `--pre-release`: with `--install-extension`, install the pre-release version.
    pub pre_release: bool,
    /// `--force`: with `--install-extension`, reinstall / update to latest without prompt.
    pub force: bool,
    /// `--uninstall-extension <id>` (repeatable).
    pub uninstall_extensions: Vec<String>,
    /// `--update-extensions`: update all installed extensions to their latest versions and exit.
    pub update_extensions: bool,
    /// `--verbose`: print verbose diagnostics to stdout.
    pub verbose: bool,
    /// `--log <level>` or `--log <ext>:<level>` (repeatable).
    pub log_specs: Vec<LogSpec>,
    /// `-s` / `--status`: print process/workspace/memory diagnostics and exit.
    pub status: bool,
    /// `--inspect-extensions <port>`: enable extension host V8 inspector on `port` (`1..=65535`).
    pub inspect_extensions: Option<u16>,
    /// `--inspect-brk-extensions <port>`: enable inspector and break before user code (`1..=65535`).
    pub inspect_brk_extensions: Option<u16>,
    /// `--locate-shell-integration-path <bash|pwsh|zsh|fish>`.
    pub locate_shell_integration_path: Option<String>,
    /// `--open-url <rustcode://...>`: OS URL scheme dispatch targets.
    pub open_urls: Vec<String>,
    /// `serve-web` subcommand options when invoked as `rustcode serve-web [...]`.
    pub serve_web: Option<ServeWebOptions>,
    /// `--remote <authority>`: open the given paths on a remote host
    /// (e.g. `ssh-remote+build-box`, `dev-container+<hex>`, `tcp+host:port`).
    pub remote: Option<String>,
    /// `--folder-uri <vscode-remote://...>`: remote folders to open.
    pub folder_uris: Vec<String>,
    /// `--import-vscode`: import settings, keybindings, snippets, tasks and extensions from
    /// VS Code and exit.
    pub import_vscode: bool,
    /// `--from <SOURCE>` for `--import-vscode` (`code`, `insiders`, `vscodium`, `cursor`, `windsurf`, `portable`, or a path).
    pub import_from: Option<String>,
    /// `--dry-run` for `--import-vscode`: report without writing or installing anything.
    pub dry_run: bool,
    /// `--smoke-screenshot <PNG>`: GUI smoke test. Render the desktop window, write a screenshot
    /// rendered through `WgpuRenderSurface::new_headless`, then exit.
    pub smoke_screenshot: Option<PathBuf>,
    /// `--smoke-frames <N>`: window frames to present before the smoke screenshot.
    pub smoke_frames: Option<u32>,
    /// `--test-driver <SCRIPT.json>`: drive the GUI through a scripted session, write
    /// `<SCRIPT>.report.json` and exit (see [`crate::test_driver`]).
    pub test_driver: Option<PathBuf>,
}

impl CliOptions {
    /// Returns `true` when any extension management CLI flag was passed.
    pub fn has_extension_management_flags(&self) -> bool {
        self.list_extensions
            || !self.install_extensions.is_empty()
            || !self.uninstall_extensions.is_empty()
            || self.update_extensions
    }

    /// Returns `true` for one-shot CLI operations that execute without opening a desktop window.
    pub fn is_cli_only_command(&self) -> bool {
        self.import_vscode
            || self.status
            || self.locate_shell_integration_path.is_some()
            || self.has_extension_management_flags()
            || self.serve_web.is_some()
    }

    /// Return the effective global log level from `--verbose` and `--log` flags.
    ///
    /// When multiple global `--log` flags are passed, the last one wins. `--verbose` defaults
    /// global logging to [`LogLevel::Trace`] unless an explicit global `--log` overrides it.
    pub fn effective_global_log_level(&self) -> LogLevel {
        if let Some(last) = self.log_specs.iter().rev().find(|s| s.target.is_none()) {
            last.level
        } else if self.verbose {
            LogLevel::Trace
        } else {
            LogLevel::Info
        }
    }

    /// Return the first diff pair passed via `-d` / `--diff`, if any.
    pub fn diff_pair(&self) -> Option<&DiffTarget> {
        self.diff.first()
    }

    /// Determine whether to launch the headless bootstrap or desktop `winit` event loop.
    ///
    /// A desktop build opens its window unless `--headless` (or a CLI-only flag such as
    /// `--status`, `--list-extensions`, `--locate-shell-integration-path`, or `serve-web`)
    /// is given, so that starting the executable with no arguments (a double click) shows the
    /// app. Builds without the `desktop` feature are always headless.
    pub fn startup_mode(&self, desktop_compiled: bool) -> StartupMode {
        if desktop_compiled && !self.headless && !self.is_cli_only_command() {
            StartupMode::Desktop
        } else {
            StartupMode::Headless
        }
    }

    /// Resolve effective [`rustcode_platform::AppPaths`], honoring `--transient`,
    /// explicit `--user-data-dir` / `--extensions-dir`, and portable mode (`RUSTCODE_PORTABLE`
    /// or sibling `data/` directory).
    ///
    /// When `--transient` is active, returns a [`TransientSessionGuard`] inside
    /// [`ResolvedCliPaths`] that removes the temporary session directory when dropped.
    pub fn resolve_app_paths(&self) -> std::io::Result<ResolvedCliPaths> {
        if self.transient {
            let guard = TransientSessionGuard::create(None)?;
            let paths = rustcode_platform::AppPaths::resolve(
                Some(self.user_data_dir.as_deref().unwrap_or(guard.user_data_dir())),
                Some(
                    self.extensions_dir
                        .as_deref()
                        .unwrap_or(guard.extensions_dir()),
                ),
            );
            return Ok(ResolvedCliPaths {
                paths,
                portable_root: None,
                transient_guard: Some(guard),
            });
        }

        let portable = rustcode_platform::os_ux::detect_portable_mode();
        let paths = rustcode_platform::AppPaths::resolve_with_portable(
            self.user_data_dir.as_deref(),
            self.extensions_dir.as_deref(),
            portable.as_ref(),
        );
        Ok(ResolvedCliPaths {
            paths,
            portable_root: portable.map(|p| p.root),
            transient_guard: None,
        })
    }
}

/// Resolved application paths plus an optional RAII cleanup guard for `--transient` sessions.
#[derive(Debug)]
pub struct ResolvedCliPaths {
    pub paths: rustcode_platform::AppPaths,
    pub portable_root: Option<PathBuf>,
    pub transient_guard: Option<TransientSessionGuard>,
}

/// Ephemeral isolated `user-data/` + `extensions/` + `tmp/` session directory created for
/// `--transient` runs and removed automatically on drop.
#[derive(Debug)]
pub struct TransientSessionGuard {
    root: PathBuf,
    user_data_dir: PathBuf,
    extensions_dir: PathBuf,
    tmp_dir: PathBuf,
}

impl TransientSessionGuard {
    /// Create a fresh transient session directory under `base_parent` (or `std::env::temp_dir()`).
    pub fn create(base_parent: Option<&Path>) -> std::io::Result<Self> {
        let parent = base_parent
            .map(Path::to_path_buf)
            .unwrap_or_else(std::env::temp_dir);
        let pid = std::process::id();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let seq = TRANSIENT_COUNTER.fetch_add(1, Ordering::Relaxed);
        let root = parent.join(format!("rustcode-transient-{pid}-{now}-{seq}"));
        let user_data_dir = root.join("user-data");
        let extensions_dir = root.join("extensions");
        let tmp_dir = root.join("tmp");
        std::fs::create_dir_all(&user_data_dir)?;
        std::fs::create_dir_all(&extensions_dir)?;
        std::fs::create_dir_all(&tmp_dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700));
        }
        Ok(Self {
            root,
            user_data_dir,
            extensions_dir,
            tmp_dir,
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn user_data_dir(&self) -> &Path {
        &self.user_data_dir
    }

    pub fn extensions_dir(&self) -> &Path {
        &self.extensions_dir
    }

    pub fn tmp_dir(&self) -> &Path {
        &self.tmp_dir
    }
}

impl Drop for TransientSessionGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// Captured standard input content produced for `rustcode -`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StdinCapture {
    pub text: String,
    pub bytes_read: usize,
    pub truncated: bool,
}

/// Read up to `max_bytes` from `reader` (converting invalid UTF-8 lossily) for `rustcode -`.
pub fn read_stdin_to_buffer<R: Read>(reader: R, max_bytes: usize) -> std::io::Result<StdinCapture> {
    let limit = max_bytes.saturating_add(1) as u64;
    let mut buf = Vec::new();
    reader.take(limit).read_to_end(&mut buf)?;
    let truncated = buf.len() > max_bytes;
    if truncated {
        buf.truncate(max_bytes);
    }
    let bytes_read = buf.len();
    let text = String::from_utf8_lossy(&buf).into_owned();
    Ok(StdinCapture {
        text,
        bytes_read,
        truncated,
    })
}

/// Capture `reader` into a uniquely named temp file inside `dir` so a desktop instance can open
/// piped stdin content cleanly via an untitled/temp buffer handle.
pub fn capture_stdin_to_temp_file<R: Read>(
    reader: R,
    dir: &Path,
    max_bytes: usize,
) -> std::io::Result<(PathBuf, StdinCapture)> {
    let capture = read_stdin_to_buffer(reader, max_bytes)?;
    std::fs::create_dir_all(dir)?;
    let seq = TRANSIENT_COUNTER.fetch_add(1, Ordering::Relaxed);
    let file_path = dir.join(format!("code-stdin-{}-{seq}.txt", std::process::id()));
    std::fs::write(&file_path, capture.text.as_bytes())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&file_path, std::fs::Permissions::from_mode(0o600));
    }
    Ok((file_path, capture))
}

/// Parsed extension install target (`<publisher>.<name>[@<version>]` or `<path>.vsix`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExtensionInstallTarget {
    VsixPath(PathBuf),
    Marketplace {
        id: String,
        version: Option<String>,
    },
}

/// Parse an argument to `--install-extension`.
pub fn parse_extension_install_target(spec: &str) -> Result<ExtensionInstallTarget, CliError> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return Err(CliError::EmptyValue("--install-extension".to_string()));
    }
    if trimmed.to_ascii_lowercase().ends_with(".vsix") {
        return Ok(ExtensionInstallTarget::VsixPath(PathBuf::from(trimmed)));
    }
    let (id, version) = match trimmed.split_once('@') {
        Some((id_part, ver_part)) => {
            let ver = ver_part.trim();
            if ver.is_empty() {
                return Err(CliError::InvalidValue {
                    flag: "--install-extension".to_string(),
                    value: spec.to_string(),
                    reason: "version after '@' cannot be empty".to_string(),
                });
            }
            (id_part.trim(), Some(ver.to_string()))
        }
        None => (trimmed, None),
    };
    let Some((publisher, name)) = id.split_once('.') else {
        return Err(CliError::InvalidValue {
            flag: "--install-extension".to_string(),
            value: spec.to_string(),
            reason: "expected <publisher>.<name>[@<version>] or path to a .vsix file".to_string(),
        });
    };
    if publisher.is_empty()
        || name.is_empty()
        || name.contains('.')
        || id.chars().any(char::is_whitespace)
    {
        return Err(CliError::InvalidValue {
            flag: "--install-extension".to_string(),
            value: spec.to_string(),
            reason: "invalid extension identifier format".to_string(),
        });
    }
    Ok(ExtensionInstallTarget::Marketplace {
        id: id.to_ascii_lowercase(),
        version,
    })
}

/// Process, workspace, and memory diagnostics rendered by `-s` / `--status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusDiagnostics {
    pub version: String,
    pub os: String,
    pub arch: String,
    pub pid: u32,
    pub cpu_count: usize,
    pub rss_bytes: Option<u64>,
    pub user_data_dir: PathBuf,
    pub extensions_dir: PathBuf,
    pub portable_mode: bool,
    pub installed_extensions_count: usize,
    pub workspace_folders: Vec<PathBuf>,
}

/// Collect local process/workspace/memory diagnostics for `-s` / `--status`.
pub fn collect_status_diagnostics(
    paths: &rustcode_platform::AppPaths,
    portable_mode: bool,
    workspace_folders: &[PathBuf],
) -> StatusDiagnostics {
    let installed_extensions_count = std::fs::read_dir(&paths.extensions_dir)
        .map(|entries| {
            entries
                .flatten()
                .filter(|e| e.path().join("package.json").is_file())
                .count()
        })
        .unwrap_or(0);
    let cpu_count = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);
    StatusDiagnostics {
        version: env!("CARGO_PKG_VERSION").to_string(),
        os: std::env::consts::OS.to_string(),
        arch: std::env::consts::ARCH.to_string(),
        pid: std::process::id(),
        cpu_count,
        rss_bytes: current_process_rss_bytes(),
        user_data_dir: paths.user_data_dir.clone(),
        extensions_dir: paths.extensions_dir.clone(),
        portable_mode,
        installed_extensions_count,
        workspace_folders: workspace_folders.to_vec(),
    }
}

/// Format [`StatusDiagnostics`] in the familiar `code --status` human-readable layout.
pub fn format_status_report(diag: &StatusDiagnostics) -> String {
    let mem_mb = match diag.rss_bytes {
        Some(bytes) => format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0)),
        None => "unavailable".to_string(),
    };
    let mut lines = vec![
        format!("Version:          rustcode {}", diag.version),
        format!("OS Version:       {} ({})", diag.os, diag.arch),
        format!("CPUs:             {}", diag.cpu_count),
        format!("Process PID:      {}", diag.pid),
        format!("Memory (RSS):     {mem_mb}"),
        format!("Portable Mode:    {}", if diag.portable_mode { "yes" } else { "no" }),
        format!("User Data Dir:    {}", diag.user_data_dir.display()),
        format!("Extensions Dir:   {}", diag.extensions_dir.display()),
        format!("Extensions:       {}", diag.installed_extensions_count),
        String::new(),
        "Workspace Stats:".to_string(),
    ];
    if diag.workspace_folders.is_empty() {
        lines.push("  (no open workspace folders)".to_string());
    } else {
        for folder in &diag.workspace_folders {
            lines.push(format!("|  Folder ({})", folder.display()));
        }
    }
    lines.join("\n")
}

#[cfg(target_os = "linux")]
fn current_process_rss_bytes() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            let kb: u64 = rest.split_whitespace().next()?.parse().ok()?;
            return Some(kb.saturating_mul(1024));
        }
    }
    None
}

#[cfg(not(target_os = "linux"))]
fn current_process_rss_bytes() -> Option<u64> {
    None
}

/// Resolve and materialize the terminal shell integration script for
/// `--locate-shell-integration-path <bash|pwsh|zsh|fish>`.
pub fn resolve_shell_integration_path(
    shell: &str,
    base_dir: Option<&Path>,
) -> Result<PathBuf, CliError> {
    rustcode_terminal::locate_shell_integration_path_by_name(shell, base_dir).map_err(|reason| {
        CliError::InvalidValue {
            flag: "--locate-shell-integration-path".to_string(),
            value: shell.to_string(),
            reason,
        }
    })
}

/// Top-level CLI outcome.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::large_enum_variant)]
pub enum CliAction {
    ShowHelp,
    ShowVersion,
    Run(CliOptions),
}

/// Structured CLI parse error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliError {
    UnknownFlag(String),
    MissingValue(String),
    InvalidGoto(String),
    EmptyValue(String),
    InvalidValue {
        flag: String,
        value: String,
        reason: String,
    },
    ConflictingFlags(String),
}

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CliError::UnknownFlag(flag) => write!(f, "Unknown option: {flag}"),
            CliError::MissingValue(flag) => write!(f, "Missing value for option: {flag}"),
            CliError::InvalidGoto(spec) => {
                write!(
                    f,
                    "Invalid --goto location '{spec}' (expected <file>[:line[:col]])"
                )
            }
            CliError::EmptyValue(flag) => write!(f, "Empty value for option: {flag}"),
            CliError::InvalidValue {
                flag,
                value,
                reason,
            } => write!(f, "Invalid value '{value}' for {flag}: {reason}"),
            CliError::ConflictingFlags(msg) => write!(f, "Conflicting options: {msg}"),
        }
    }
}

impl std::error::Error for CliError {}

pub fn version_text() -> String {
    format!("rustcode {}", env!("CARGO_PKG_VERSION"))
}

pub fn usage_text() -> &'static str {
    "\
Usage: rustcode [OPTIONS] [PATH...]
       rustcode serve-web [SERVE-WEB OPTIONS]

Options:
  -d, --diff <FILE1> <FILE2>  Compare two files with each other
  -m, --merge <P1> <P2> <BASE> <RESULT>
                              Perform a three-way merge by providing two modified files,
                              their common ancestor, and the output result path
  -a, --add <FOLDER>          Add folder(s) to the last active window (repeatable)
      --remove <FOLDER>       Remove folder(s) from the last active window (repeatable)
  -g, --goto <FILE:LINE[:COL]>
                              Open file at 1-based line and optional column
  -n, --new-window            Force opening a new desktop window
  -r, --reuse-window          Force reusing the last active desktop window
  -w, --wait                  Wait for the files to be closed before returning
  -                           Read output from stdin into an untitled buffer
      --locale <LOCALE>       Set display language locale (e.g. en, de, zh-tw)
      --user-data-dir <DIR>   Override user data/config directory
      --profile <NAME>        Open workspace/folder with the given profile
      --transient             Run with an isolated temporary user-data and extensions session
  -h, --help                  Print help information
  -v, -V, --version           Print version information

Extensions Management:
      --extensions-dir <DIR>  Override user extensions directory
      --list-extensions       List installed extensions
      --show-versions         Show versions of installed extensions with --list-extensions
      --category <CATEGORY>   Filter installed extensions by category with --list-extensions
      --install-extension <EXT-ID[@VER] | VSIX>
                              Install or update an extension (repeatable)
      --pre-release           Install the pre-release version of an extension
      --force                 Avoid prompts when installing/updating extensions
      --uninstall-extension <EXT-ID>
                              Uninstall an extension (repeatable)
      --update-extensions     Update all installed extensions to their latest versions
      --disable-extensions    Disable all installed extensions
      --disable-extension <EXT-ID>
                              Disable a specific extension for this session (repeatable)

Troubleshooting & Diagnostics:
      --verbose               Print verbose output (implies --log trace)
      --log <LEVEL | EXT:LEVEL>
                              Log level: critical, error, warn, info, debug, trace, off
  -s, --status                Print process usage and diagnostics information
      --inspect-extensions <PORT>
                              Allow debugging/profiling of extensions on port (1-65535)
      --inspect-brk-extensions <PORT>
                              Allow debugging of extensions paused at startup (1-65535)
      --locate-shell-integration-path <bash|pwsh|zsh|fish>
                              Print path to the shell integration script for a shell

Remote, Migration & Runtime:
      --remote <AUTHORITY>    Open PATHs on a remote (ssh-remote+HOST, dev-container+HEX,
                              attached-container+HEX, wsl+DISTRO, tcp+HOST:PORT, local-server)
      --folder-uri <URI>      Open a vscode-remote:// folder URI
      --open-url <URI>        Open a rustcode:// or rustcode-insiders:// URL
      --headless              Run headless bootstrap and exit
      --gui                   Launch native desktop window (requires desktop feature)
      --import-vscode         Import settings, keybindings, snippets, tasks and extensions
                              from a VS Code-family editor, then exit
      --from <SOURCE>         With --import-vscode: code, insiders, vscodium, cursor,
                              windsurf, portable, or a path to a User directory
      --dry-run               With --import-vscode: show what would be imported
      --smoke-screenshot <PNG>
                              GUI smoke test: render, save a screenshot and exit
      --smoke-frames <N>      Frames to present before the smoke screenshot (default 10)
      --test-driver <SCRIPT>  GUI test: run a JSON script, write a report and exit

Subcommands:
  serve-web                   Run a local web server serving the RustCode web client
      --host <HOST>           Host interface to bind (default: 127.0.0.1)
      --port <PORT>           TCP port to listen on (1-65535, default: 8000)
      --connection-token <TOKEN>
                              Require a specific connection token string
      --connection-token-file <FILE>
                              Read the required connection token from a file
      --without-connection-token
                              Run without a connection token (unsafe on public interfaces)
      --accept-server-license-terms
                              Accept the server license terms non-interactively
      --server-base-path <PATH>
                              Serve the web UI beneath the given URL base path"
}

/// Parse arguments from `std::env::args_os()` (skipping argv[0]).
pub fn parse_env_args() -> Result<CliAction, CliError> {
    parse_cli_args(std::env::args_os().skip(1))
}

fn next_non_empty_os(
    iter: &mut impl Iterator<Item = OsString>,
    flag: &str,
) -> Result<OsString, CliError> {
    let val = iter
        .next()
        .ok_or_else(|| CliError::MissingValue(flag.to_string()))?;
    if val.is_empty() {
        return Err(CliError::EmptyValue(flag.to_string()));
    }
    Ok(val)
}

fn next_non_empty_string(
    iter: &mut impl Iterator<Item = OsString>,
    flag: &str,
) -> Result<String, CliError> {
    let val = iter
        .next()
        .ok_or_else(|| CliError::MissingValue(flag.to_string()))?;
    let s = val.to_string_lossy().into_owned();
    if s.trim().is_empty() {
        return Err(CliError::EmptyValue(flag.to_string()));
    }
    Ok(s.trim().to_string())
}

fn parse_inline_non_empty<'a>(arg: &'a str, prefix: &str, flag: &str) -> Result<&'a str, CliError> {
    let val = &arg[prefix.len()..];
    if val.trim().is_empty() {
        return Err(CliError::EmptyValue(flag.to_string()));
    }
    Ok(val.trim())
}

fn parse_port(flag: &str, raw: &str) -> Result<u16, CliError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(CliError::EmptyValue(flag.to_string()));
    }
    let port: u16 = trimmed.parse().map_err(|_| CliError::InvalidValue {
        flag: flag.to_string(),
        value: raw.to_string(),
        reason: "expected an integer port in range 1..=65535".to_string(),
    })?;
    if port == 0 {
        return Err(CliError::InvalidValue {
            flag: flag.to_string(),
            value: raw.to_string(),
            reason: "port must be in range 1..=65535 (0 is not allowed)".to_string(),
        });
    }
    Ok(port)
}

fn validate_shell_integration_name(raw: &str) -> Result<String, CliError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(CliError::EmptyValue(
            "--locate-shell-integration-path".to_string(),
        ));
    }
    let lower = trimmed.to_ascii_lowercase();
    match lower.as_str() {
        "bash" | "pwsh" | "zsh" | "fish" => Ok(lower),
        _ => Err(CliError::InvalidValue {
            flag: "--locate-shell-integration-path".to_string(),
            value: raw.to_string(),
            reason: "supported shells: bash, pwsh, zsh, fish".to_string(),
        }),
    }
}

fn parse_serve_web_args(
    iter: &mut impl Iterator<Item = OsString>,
    opts: &mut CliOptions,
) -> Result<Option<CliAction>, CliError> {
    let mut sw = ServeWebOptions::default();
    while let Some(raw) = iter.next() {
        let Some(s) = raw.to_str() else {
            return Err(CliError::UnknownFlag(raw.to_string_lossy().into_owned()));
        };
        match s {
            "-h" | "--help" => return Ok(Some(CliAction::ShowHelp)),
            "-v" | "-V" | "--version" => return Ok(Some(CliAction::ShowVersion)),
            "--without-connection-token" => sw.without_connection_token = true,
            "--accept-server-license-terms" => sw.accept_server_license_terms = true,
            "--verbose" => opts.verbose = true,
            "--host" => {
                sw.host = next_non_empty_string(iter, "--host")?;
            }
            _ if s.starts_with("--host=") => {
                sw.host = parse_inline_non_empty(s, "--host=", "--host")?.to_string();
            }
            "--port" => {
                let val = next_non_empty_string(iter, "--port")?;
                sw.port = parse_port("--port", &val)?;
            }
            _ if s.starts_with("--port=") => {
                sw.port = parse_port("--port", &s["--port=".len()..])?;
            }
            "--connection-token" => {
                sw.connection_token = Some(next_non_empty_string(iter, "--connection-token")?);
            }
            _ if s.starts_with("--connection-token=") => {
                sw.connection_token = Some(
                    parse_inline_non_empty(s, "--connection-token=", "--connection-token")?
                        .to_string(),
                );
            }
            "--connection-token-file" => {
                sw.connection_token_file =
                    Some(PathBuf::from(next_non_empty_os(iter, "--connection-token-file")?));
            }
            _ if s.starts_with("--connection-token-file=") => {
                let val = &s["--connection-token-file=".len()..];
                if val.is_empty() {
                    return Err(CliError::EmptyValue("--connection-token-file".to_string()));
                }
                sw.connection_token_file = Some(PathBuf::from(val));
            }
            "--server-base-path" => {
                let val = next_non_empty_string(iter, "--server-base-path")?;
                sw.server_base_path = Some(normalize_server_base_path(&val)?);
            }
            _ if s.starts_with("--server-base-path=") => {
                let val = parse_inline_non_empty(s, "--server-base-path=", "--server-base-path")?;
                sw.server_base_path = Some(normalize_server_base_path(val)?);
            }
            "--user-data-dir" => {
                opts.user_data_dir = Some(PathBuf::from(next_non_empty_os(iter, "--user-data-dir")?));
            }
            _ if s.starts_with("--user-data-dir=") => {
                let val = &s["--user-data-dir=".len()..];
                if val.is_empty() {
                    return Err(CliError::EmptyValue("--user-data-dir".to_string()));
                }
                opts.user_data_dir = Some(PathBuf::from(val));
            }
            "--extensions-dir" => {
                opts.extensions_dir =
                    Some(PathBuf::from(next_non_empty_os(iter, "--extensions-dir")?));
            }
            _ if s.starts_with("--extensions-dir=") => {
                let val = &s["--extensions-dir=".len()..];
                if val.is_empty() {
                    return Err(CliError::EmptyValue("--extensions-dir".to_string()));
                }
                opts.extensions_dir = Some(PathBuf::from(val));
            }
            "--log" => {
                let val = next_non_empty_string(iter, "--log")?;
                opts.log_specs.push(LogSpec::parse(&val)?);
            }
            _ if s.starts_with("--log=") => {
                opts.log_specs.push(LogSpec::parse(&s["--log=".len()..])?);
            }
            _ => return Err(CliError::UnknownFlag(s.to_string())),
        }
    }

    let token_modes = usize::from(sw.without_connection_token)
        + usize::from(sw.connection_token.is_some())
        + usize::from(sw.connection_token_file.is_some());
    if token_modes > 1 {
        return Err(CliError::ConflictingFlags(
            "serve-web accepts at most one of --without-connection-token, --connection-token, and --connection-token-file"
                .to_string(),
        ));
    }

    opts.serve_web = Some(sw);
    Ok(None)
}

fn normalize_server_base_path(raw: &str) -> Result<String, CliError> {
    if raw.contains("..") || raw.contains('?') || raw.contains('#') || raw.contains('\0') {
        return Err(CliError::InvalidValue {
            flag: "--server-base-path".to_string(),
            value: raw.to_string(),
            reason: "base path must not contain '..', '?', '#', or NUL".to_string(),
        });
    }
    let with_leading = if raw.starts_with('/') {
        raw.to_string()
    } else {
        format!("/{raw}")
    };
    let trimmed = with_leading.trim_end_matches('/');
    if trimmed.is_empty() {
        Ok("/".to_string())
    } else {
        Ok(trimmed.to_string())
    }
}

/// Parse an iterator of CLI arguments (without argv[0]).
pub fn parse_cli_args<I, S>(args: I) -> Result<CliAction, CliError>
where
    I: IntoIterator<Item = S>,
    S: Into<OsString>,
{
    let mut opts = CliOptions::default();
    let mut iter = args.into_iter().map(Into::into);
    let mut positional_only = false;
    let mut is_first_arg = true;

    while let Some(raw) = iter.next() {
        let first = is_first_arg;
        is_first_arg = false;

        let Some(s) = raw.to_str() else {
            // Non-UTF-8 paths are valid positional filesystem paths.
            opts.paths.push(PathBuf::from(raw));
            continue;
        };

        if positional_only {
            opts.paths.push(PathBuf::from(raw));
            continue;
        }

        if s == "--" {
            positional_only = true;
            continue;
        }

        if first && s == "serve-web" {
            if let Some(early) = parse_serve_web_args(&mut iter, &mut opts)? {
                return Ok(early);
            }
            break;
        }

        match s {
            "-h" | "--help" => return Ok(CliAction::ShowHelp),
            "-v" | "-V" | "--version" => return Ok(CliAction::ShowVersion),
            "-" => opts.read_stdin = true,
            "--headless" => opts.headless = true,
            "--gui" => opts.gui = true,
            "-n" | "--new-window" => opts.new_window = true,
            "-r" | "--reuse-window" => opts.reuse_window = true,
            "-w" | "--wait" => opts.wait = true,
            "--transient" => opts.transient = true,
            "--disable-extensions" => opts.disable_extensions = true,
            "--list-extensions" => opts.list_extensions = true,
            "--show-versions" => opts.show_versions = true,
            "--pre-release" => opts.pre_release = true,
            "--force" => opts.force = true,
            "--update-extensions" => opts.update_extensions = true,
            "--verbose" => opts.verbose = true,
            "-s" | "--status" => opts.status = true,
            "--import-vscode" => opts.import_vscode = true,
            "--dry-run" => opts.dry_run = true,
            "-d" | "--diff" => {
                let left = PathBuf::from(next_non_empty_os(&mut iter, s)?);
                let right = PathBuf::from(next_non_empty_os(&mut iter, s)?);
                opts.diff.push(DiffTarget { left, right });
            }
            "-m" | "--merge" => {
                let path1 = PathBuf::from(next_non_empty_os(&mut iter, s)?);
                let path2 = PathBuf::from(next_non_empty_os(&mut iter, s)?);
                let base = PathBuf::from(next_non_empty_os(&mut iter, s)?);
                let result = PathBuf::from(next_non_empty_os(&mut iter, s)?);
                opts.merge = Some(MergeTarget {
                    path1,
                    path2,
                    base,
                    result,
                });
            }
            "-a" | "--add" => {
                opts.add_folders
                    .push(PathBuf::from(next_non_empty_os(&mut iter, s)?));
            }
            _ if s.starts_with("--add=") => {
                let val = &s["--add=".len()..];
                if val.is_empty() {
                    return Err(CliError::EmptyValue("--add".to_string()));
                }
                opts.add_folders.push(PathBuf::from(val));
            }
            "--remove" => {
                opts.remove_folders
                    .push(PathBuf::from(next_non_empty_os(&mut iter, s)?));
            }
            _ if s.starts_with("--remove=") => {
                let val = &s["--remove=".len()..];
                if val.is_empty() {
                    return Err(CliError::EmptyValue("--remove".to_string()));
                }
                opts.remove_folders.push(PathBuf::from(val));
            }
            "--profile" => {
                opts.profile = Some(next_non_empty_string(&mut iter, s)?);
            }
            _ if s.starts_with("--profile=") => {
                opts.profile =
                    Some(parse_inline_non_empty(s, "--profile=", "--profile")?.to_string());
            }
            "--category" => {
                opts.extension_category = Some(next_non_empty_string(&mut iter, s)?);
            }
            _ if s.starts_with("--category=") => {
                opts.extension_category =
                    Some(parse_inline_non_empty(s, "--category=", "--category")?.to_string());
            }
            "--install-extension" => {
                opts.install_extensions
                    .push(next_non_empty_string(&mut iter, s)?);
            }
            _ if s.starts_with("--install-extension=") => {
                opts.install_extensions.push(
                    parse_inline_non_empty(s, "--install-extension=", "--install-extension")?
                        .to_string(),
                );
            }
            "--uninstall-extension" => {
                opts.uninstall_extensions
                    .push(next_non_empty_string(&mut iter, s)?);
            }
            _ if s.starts_with("--uninstall-extension=") => {
                opts.uninstall_extensions.push(
                    parse_inline_non_empty(s, "--uninstall-extension=", "--uninstall-extension")?
                        .to_string(),
                );
            }
            "--disable-extension" => {
                opts.disable_extension
                    .push(next_non_empty_string(&mut iter, s)?);
            }
            _ if s.starts_with("--disable-extension=") => {
                opts.disable_extension.push(
                    parse_inline_non_empty(s, "--disable-extension=", "--disable-extension")?
                        .to_string(),
                );
            }
            "--log" => {
                let val = next_non_empty_string(&mut iter, s)?;
                opts.log_specs.push(LogSpec::parse(&val)?);
            }
            _ if s.starts_with("--log=") => {
                opts.log_specs.push(LogSpec::parse(&s["--log=".len()..])?);
            }
            "--inspect-extensions" => {
                let val = next_non_empty_string(&mut iter, s)?;
                opts.inspect_extensions = Some(parse_port(s, &val)?);
            }
            _ if s.starts_with("--inspect-extensions=") => {
                opts.inspect_extensions =
                    Some(parse_port("--inspect-extensions", &s["--inspect-extensions=".len()..])?);
            }
            "--inspect-brk-extensions" => {
                let val = next_non_empty_string(&mut iter, s)?;
                opts.inspect_brk_extensions = Some(parse_port(s, &val)?);
            }
            _ if s.starts_with("--inspect-brk-extensions=") => {
                opts.inspect_brk_extensions = Some(parse_port(
                    "--inspect-brk-extensions",
                    &s["--inspect-brk-extensions=".len()..],
                )?);
            }
            "--locate-shell-integration-path" => {
                let val = next_non_empty_string(&mut iter, s)?;
                opts.locate_shell_integration_path = Some(validate_shell_integration_name(&val)?);
            }
            _ if s.starts_with("--locate-shell-integration-path=") => {
                opts.locate_shell_integration_path = Some(validate_shell_integration_name(
                    &s["--locate-shell-integration-path=".len()..],
                )?);
            }
            "--open-url" => {
                opts.open_urls.push(next_non_empty_string(&mut iter, s)?);
            }
            _ if s.starts_with("--open-url=") => {
                opts.open_urls
                    .push(parse_inline_non_empty(s, "--open-url=", "--open-url")?.to_string());
            }
            "--smoke-screenshot" => {
                opts.smoke_screenshot = Some(PathBuf::from(next_non_empty_os(&mut iter, s)?));
            }
            _ if s.starts_with("--smoke-screenshot=") => {
                let val = &s["--smoke-screenshot=".len()..];
                if val.is_empty() {
                    return Err(CliError::EmptyValue("--smoke-screenshot".to_string()));
                }
                opts.smoke_screenshot = Some(PathBuf::from(val));
            }
            "--test-driver" => {
                opts.test_driver = Some(PathBuf::from(next_non_empty_os(&mut iter, s)?));
            }
            _ if s.starts_with("--test-driver=") => {
                let val = &s["--test-driver=".len()..];
                if val.is_empty() {
                    return Err(CliError::EmptyValue("--test-driver".to_string()));
                }
                opts.test_driver = Some(PathBuf::from(val));
            }
            "--smoke-frames" => {
                let val = iter
                    .next()
                    .ok_or_else(|| CliError::MissingValue(s.to_string()))?;
                let frames = val
                    .to_str()
                    .and_then(|v| v.trim().parse::<u32>().ok())
                    .ok_or_else(|| CliError::EmptyValue(s.to_string()))?;
                opts.smoke_frames = Some(frames.max(1));
            }
            _ if s.starts_with("--smoke-frames=") => {
                let val = &s["--smoke-frames=".len()..];
                let frames = val
                    .trim()
                    .parse::<u32>()
                    .map_err(|_| CliError::EmptyValue("--smoke-frames".to_string()))?;
                opts.smoke_frames = Some(frames.max(1));
            }
            "--from" => {
                opts.import_from = Some(next_non_empty_string(&mut iter, s)?);
            }
            _ if s.starts_with("--from=") => {
                opts.import_from = Some(parse_inline_non_empty(s, "--from=", "--from")?.to_string());
            }
            "-g" | "--goto" => {
                let val = iter
                    .next()
                    .ok_or_else(|| CliError::MissingValue(s.to_string()))?;
                let val_str = val
                    .to_str()
                    .ok_or_else(|| CliError::InvalidGoto(val.to_string_lossy().into_owned()))?;
                opts.goto.push(parse_goto_spec(val_str)?);
            }
            "--user-data-dir" => {
                opts.user_data_dir = Some(PathBuf::from(next_non_empty_os(&mut iter, s)?));
            }
            "--remote" | "--folder-uri" => {
                let val = iter
                    .next()
                    .ok_or_else(|| CliError::MissingValue(s.to_string()))?;
                let val = val.to_string_lossy().into_owned();
                if val.is_empty() {
                    return Err(CliError::EmptyValue(s.to_string()));
                }
                if s == "--remote" {
                    opts.remote = Some(val);
                } else {
                    opts.folder_uris.push(val);
                }
            }
            _ if s.starts_with("--remote=") => {
                let val = &s["--remote=".len()..];
                if val.is_empty() {
                    return Err(CliError::EmptyValue("--remote".to_string()));
                }
                opts.remote = Some(val.to_string());
            }
            _ if s.starts_with("--folder-uri=") => {
                let val = &s["--folder-uri=".len()..];
                if val.is_empty() {
                    return Err(CliError::EmptyValue("--folder-uri".to_string()));
                }
                opts.folder_uris.push(val.to_string());
            }
            "--extensions-dir" => {
                opts.extensions_dir = Some(PathBuf::from(next_non_empty_os(&mut iter, s)?));
            }
            "--locale" => {
                let val = iter
                    .next()
                    .ok_or_else(|| CliError::MissingValue(s.to_string()))?;
                let val_str = val
                    .to_str()
                    .ok_or_else(|| CliError::EmptyValue(s.to_string()))?;
                if val_str.trim().is_empty() {
                    return Err(CliError::EmptyValue(s.to_string()));
                }
                opts.locale = Some(val_str.trim().to_string());
            }
            _ if s.starts_with("--goto=") => {
                let val = &s["--goto=".len()..];
                opts.goto.push(parse_goto_spec(val)?);
            }
            _ if s.starts_with("--user-data-dir=") => {
                let val = &s["--user-data-dir=".len()..];
                if val.is_empty() {
                    return Err(CliError::EmptyValue("--user-data-dir".to_string()));
                }
                opts.user_data_dir = Some(PathBuf::from(val));
            }
            _ if s.starts_with("--extensions-dir=") => {
                let val = &s["--extensions-dir=".len()..];
                if val.is_empty() {
                    return Err(CliError::EmptyValue("--extensions-dir".to_string()));
                }
                opts.extensions_dir = Some(PathBuf::from(val));
            }
            _ if s.starts_with("--locale=") => {
                let val = s["--locale=".len()..].trim();
                if val.is_empty() {
                    return Err(CliError::EmptyValue("--locale".to_string()));
                }
                opts.locale = Some(val.to_string());
            }
            _ if s.starts_with('-') && s.len() > 1 => {
                return Err(CliError::UnknownFlag(s.to_string()));
            }
            _ if rustcode_platform::os_ux::is_rustcode_protocol_uri(s) => {
                opts.open_urls.push(s.to_string());
            }
            _ => {
                opts.paths.push(PathBuf::from(raw));
            }
        }
    }

    Ok(CliAction::Run(opts))
}

fn has_windows_drive_prefix(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.len() < 2 || !bytes[0].is_ascii_alphabetic() || bytes[1] != b':' {
        return false;
    }
    if bytes.len() == 2 {
        return true;
    }
    if bytes[2] == b'\\' || bytes[2] == b'/' {
        return true;
    }
    // Distinguish drive-relative `C:foo.rs:10:2` from Unix `a:15` / `a:15:2` where the
    // segment immediately after `[A-Za-z]:` is purely digits.
    let first_segment = s[2..].split(':').next().unwrap_or("");
    !first_segment.is_empty() && !first_segment.chars().all(|c| c.is_ascii_digit())
}

/// Parse `<file>[:line[:col]]`, handling Windows drive-letter colons cleanly.
pub fn parse_goto_spec(spec: &str) -> Result<GotoTarget, CliError> {
    if spec.trim().is_empty() {
        return Err(CliError::InvalidGoto(spec.to_string()));
    }

    let (drive_prefix, rest) = if has_windows_drive_prefix(spec) {
        (&spec[..2], &spec[2..])
    } else {
        ("", spec)
    };

    if rest.is_empty() && !drive_prefix.is_empty() {
        return Err(CliError::InvalidGoto(spec.to_string()));
    }

    let make_path = |tail: &str| -> Result<PathBuf, CliError> {
        let mut full = String::with_capacity(drive_prefix.len() + tail.len());
        full.push_str(drive_prefix);
        full.push_str(tail);
        if full.is_empty() {
            return Err(CliError::InvalidGoto(spec.to_string()));
        }
        Ok(PathBuf::from(full))
    };

    let Some((before_last, last)) = rest.rsplit_once(':') else {
        return Ok(GotoTarget {
            path: make_path(rest)?,
            line: 1,
            column: 1,
        });
    };

    if last.is_empty() || !last.chars().all(|c| c.is_ascii_digit()) {
        return Err(CliError::InvalidGoto(spec.to_string()));
    }
    let last_num: usize = last
        .parse()
        .map_err(|_| CliError::InvalidGoto(spec.to_string()))?;

    if let Some((file_part, maybe_line)) = before_last.rsplit_once(':') {
        if !maybe_line.is_empty() && maybe_line.chars().all(|c| c.is_ascii_digit()) {
            let line_num: usize = maybe_line
                .parse()
                .map_err(|_| CliError::InvalidGoto(spec.to_string()))?;
            return Ok(GotoTarget {
                path: make_path(file_part)?,
                line: line_num.max(1),
                column: last_num.max(1),
            });
        }
    }

    Ok(GotoTarget {
        path: make_path(before_last)?,
        line: last_num.max(1),
        column: 1,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use tempfile::tempdir;

    #[test]
    fn test_cli_zero_arg_and_headless_startup_mode() {
        let empty = match parse_cli_args(Vec::<&str>::new()).unwrap() {
            CliAction::Run(opts) => opts,
            other => panic!("expected Run, got {other:?}"),
        };
        assert!(!empty.headless);
        assert_eq!(empty.startup_mode(false), StartupMode::Headless);
        assert_eq!(empty.startup_mode(true), StartupMode::Desktop);

        let headless_with_path = match parse_cli_args(["--headless", "src/main.rs"]).unwrap() {
            CliAction::Run(opts) => opts,
            other => panic!("expected Run, got {other:?}"),
        };
        assert!(headless_with_path.headless);
        assert_eq!(headless_with_path.startup_mode(true), StartupMode::Headless);

        let gui = match parse_cli_args(["--gui"]).unwrap() {
            CliAction::Run(opts) => opts,
            other => panic!("expected Run, got {other:?}"),
        };
        assert_eq!(gui.startup_mode(false), StartupMode::Headless);
        assert_eq!(gui.startup_mode(true), StartupMode::Desktop);

        let path_only = match parse_cli_args(["workspace_dir"]).unwrap() {
            CliAction::Run(opts) => opts,
            other => panic!("expected Run, got {other:?}"),
        };
        assert_eq!(path_only.startup_mode(false), StartupMode::Headless);
        assert_eq!(path_only.startup_mode(true), StartupMode::Desktop);
    }

    #[test]
    fn test_cli_version_help_and_overrides() {
        assert_eq!(parse_cli_args(["--version"]).unwrap(), CliAction::ShowVersion);
        assert_eq!(parse_cli_args(["-V"]).unwrap(), CliAction::ShowVersion);
        assert_eq!(parse_cli_args(["-v"]).unwrap(), CliAction::ShowVersion);
        assert_eq!(parse_cli_args(["--help"]).unwrap(), CliAction::ShowHelp);
        assert_eq!(parse_cli_args(["-h"]).unwrap(), CliAction::ShowHelp);
        assert!(version_text().starts_with("rustcode "));

        let help = usage_text();
        for flag in [
            "--diff",
            "--merge",
            "--add",
            "--remove",
            "--wait",
            "--profile",
            "--transient",
            "--list-extensions",
            "--show-versions",
            "--category",
            "--install-extension",
            "--pre-release",
            "--force",
            "--uninstall-extension",
            "--update-extensions",
            "--disable-extension",
            "--verbose",
            "--log",
            "--status",
            "--inspect-extensions",
            "--inspect-brk-extensions",
            "--locate-shell-integration-path",
            "serve-web",
        ] {
            assert!(help.contains(flag), "help missing {flag}");
        }

        let opts = match parse_cli_args([
            "--user-data-dir",
            "/tmp/udata",
            "--extensions-dir=/tmp/exts",
            "--disable-extensions",
            "dir_a",
            "file_b.rs",
        ])
        .unwrap()
        {
            CliAction::Run(o) => o,
            other => panic!("expected Run, got {other:?}"),
        };
        assert_eq!(opts.user_data_dir, Some(PathBuf::from("/tmp/udata")));
        assert_eq!(opts.extensions_dir, Some(PathBuf::from("/tmp/exts")));
        assert!(opts.disable_extensions);
        assert_eq!(
            opts.paths,
            vec![PathBuf::from("dir_a"), PathBuf::from("file_b.rs")]
        );
    }

    #[test]
    fn test_cli_diff_merge_folders_wait_stdin_profile_transient() {
        let CliAction::Run(opts) = parse_cli_args([
            "-d",
            "old.rs",
            "new.rs",
            "-m",
            "ours.rs",
            "theirs.rs",
            "base.rs",
            "out.rs",
            "-a",
            "folder1",
            "--add=folder2",
            "--remove",
            "folder3",
            "--remove=folder4",
            "-w",
            "-",
            "--profile",
            "RustDev",
            "--transient",
        ])
        .unwrap()
        else {
            panic!("expected Run");
        };
        assert_eq!(
            opts.diff_pair(),
            Some(&DiffTarget {
                left: PathBuf::from("old.rs"),
                right: PathBuf::from("new.rs"),
            })
        );
        assert_eq!(
            opts.merge,
            Some(MergeTarget {
                path1: PathBuf::from("ours.rs"),
                path2: PathBuf::from("theirs.rs"),
                base: PathBuf::from("base.rs"),
                result: PathBuf::from("out.rs"),
            })
        );
        assert_eq!(
            opts.add_folders,
            vec![PathBuf::from("folder1"), PathBuf::from("folder2")]
        );
        assert_eq!(
            opts.remove_folders,
            vec![PathBuf::from("folder3"), PathBuf::from("folder4")]
        );
        assert!(opts.wait);
        assert!(opts.read_stdin);
        assert_eq!(opts.profile.as_deref(), Some("RustDev"));
        assert!(opts.transient);

        // Literal `-` after `--` is a positional path, not stdin.
        let CliAction::Run(dash_path) = parse_cli_args(["--", "-"]).unwrap() else {
            panic!("expected Run");
        };
        assert!(!dash_path.read_stdin);
        assert_eq!(dash_path.paths, vec![PathBuf::from("-")]);

        // Missing second arg to --diff and fourth arg to --merge fail cleanly.
        assert_eq!(
            parse_cli_args(["--diff", "only_one.rs"]).unwrap_err(),
            CliError::MissingValue("--diff".to_string())
        );
        assert_eq!(
            parse_cli_args(["--merge", "a", "b", "c"]).unwrap_err(),
            CliError::MissingValue("--merge".to_string())
        );
    }

    #[test]
    fn test_cli_extension_management_flags_and_targets() {
        let CliAction::Run(opts) = parse_cli_args([
            "--list-extensions",
            "--show-versions",
            "--category",
            "Themes",
            "--install-extension",
            "rust-lang.rust-analyzer@0.3.2000",
            "--install-extension=./local.vsix",
            "--pre-release",
            "--force",
            "--uninstall-extension",
            "old.ext",
            "--update-extensions",
            "--disable-extension",
            "noisy.one",
            "--disable-extension=noisy.two",
        ])
        .unwrap()
        else {
            panic!("expected Run");
        };
        assert!(opts.list_extensions);
        assert!(opts.show_versions);
        assert_eq!(opts.extension_category.as_deref(), Some("Themes"));
        assert_eq!(
            opts.install_extensions,
            vec!["rust-lang.rust-analyzer@0.3.2000", "./local.vsix"]
        );
        assert!(opts.pre_release);
        assert!(opts.force);
        assert_eq!(opts.uninstall_extensions, vec!["old.ext"]);
        assert!(opts.update_extensions);
        assert!(!opts.disable_extensions);
        assert_eq!(opts.disable_extension, vec!["noisy.one", "noisy.two"]);
        assert!(opts.has_extension_management_flags());
        assert_eq!(opts.startup_mode(true), StartupMode::Headless);

        assert_eq!(
            parse_extension_install_target("Rust-Lang.rust-analyzer@0.3.1").unwrap(),
            ExtensionInstallTarget::Marketplace {
                id: "rust-lang.rust-analyzer".to_string(),
                version: Some("0.3.1".to_string()),
            }
        );
        assert_eq!(
            parse_extension_install_target("/tmp/demo.vsix").unwrap(),
            ExtensionInstallTarget::VsixPath(PathBuf::from("/tmp/demo.vsix"))
        );
        assert!(parse_extension_install_target("no_dot").is_err());
        assert!(parse_extension_install_target("pub.ext@").is_err());
    }

    #[test]
    fn test_cli_diagnostics_inspect_and_shell_integration() {
        let CliAction::Run(opts) = parse_cli_args([
            "--verbose",
            "--log",
            "debug",
            "--log=rust-lang.rust-analyzer:trace",
            "-s",
            "--inspect-extensions",
            "9229",
            "--inspect-brk-extensions=9230",
            "--locate-shell-integration-path",
            "pwsh",
        ])
        .unwrap()
        else {
            panic!("expected Run");
        };
        assert!(opts.verbose);
        assert_eq!(opts.effective_global_log_level(), LogLevel::Debug);
        assert_eq!(opts.log_specs.len(), 2);
        assert_eq!(
            opts.log_specs[1],
            LogSpec {
                target: Some("rust-lang.rust-analyzer".to_string()),
                level: LogLevel::Trace,
            }
        );
        assert!(opts.status);
        assert_eq!(opts.inspect_extensions, Some(9229));
        assert_eq!(opts.inspect_brk_extensions, Some(9230));
        assert_eq!(opts.locate_shell_integration_path.as_deref(), Some("pwsh"));
        assert_eq!(opts.startup_mode(true), StartupMode::Headless);

        // --verbose alone yields Trace.
        let CliAction::Run(v_only) = parse_cli_args(["--verbose"]).unwrap() else {
            panic!("expected Run");
        };
        assert_eq!(v_only.effective_global_log_level(), LogLevel::Trace);

        // Invalid ports, log levels, and shell names are rejected.
        assert!(matches!(
            parse_cli_args(["--inspect-extensions", "0"]),
            Err(CliError::InvalidValue { .. })
        ));
        assert!(matches!(
            parse_cli_args(["--inspect-brk-extensions=70000"]),
            Err(CliError::InvalidValue { .. })
        ));
        assert!(matches!(
            parse_cli_args(["--log", "loud"]),
            Err(CliError::InvalidValue { .. })
        ));
        assert!(matches!(
            parse_cli_args(["--log", ":info"]),
            Err(CliError::InvalidValue { .. })
        ));
        assert!(matches!(
            parse_cli_args(["--locate-shell-integration-path", "cmd"]),
            Err(CliError::InvalidValue { .. })
        ));

        // Real delegation to rustcode_terminal::locate_shell_integration_path_by_name.
        let tmp = tempdir().unwrap();
        for shell in ["bash", "pwsh", "zsh", "fish"] {
            let p = resolve_shell_integration_path(shell, Some(tmp.path())).unwrap();
            assert!(p.is_file(), "expected script for {shell} at {}", p.display());
        }
    }

    #[test]
    fn test_cli_serve_web_subcommand_and_conflicts() {
        let CliAction::Run(opts) = parse_cli_args([
            "serve-web",
            "--host",
            "0.0.0.0",
            "--port=8443",
            "--connection-token",
            "secret-tok",
            "--accept-server-license-terms",
            "--server-base-path",
            "ide/",
        ])
        .unwrap()
        else {
            panic!("expected Run");
        };
        let sw = opts.serve_web.as_ref().expect("serve_web present");
        assert_eq!(sw.host, "0.0.0.0");
        assert_eq!(sw.port, 8443);
        assert_eq!(sw.connection_token.as_deref(), Some("secret-tok"));
        assert!(!sw.without_connection_token);
        assert!(sw.accept_server_license_terms);
        assert_eq!(sw.server_base_path.as_deref(), Some("/ide"));
        assert_eq!(opts.startup_mode(true), StartupMode::Headless);

        // Connection token file & without-connection-token mutually exclusive.
        assert!(matches!(
            parse_cli_args([
                "serve-web",
                "--without-connection-token",
                "--connection-token=abc"
            ]),
            Err(CliError::ConflictingFlags(_))
        ));
        assert!(matches!(
            parse_cli_args([
                "serve-web",
                "--connection-token=abc",
                "--connection-token-file=/tmp/tok"
            ]),
            Err(CliError::ConflictingFlags(_))
        ));
        assert!(matches!(
            parse_cli_args(["serve-web", "--server-base-path", "/../etc"]),
            Err(CliError::InvalidValue { .. })
        ));
        assert_eq!(
            parse_cli_args(["serve-web", "--help"]).unwrap(),
            CliAction::ShowHelp
        );
    }

    #[test]
    fn test_cli_transient_session_and_stdin_and_status() {
        let tmp = tempdir().unwrap();
        let root_path = {
            let guard = TransientSessionGuard::create(Some(tmp.path())).unwrap();
            assert!(guard.user_data_dir().is_dir());
            assert!(guard.extensions_dir().is_dir());
            assert!(guard.tmp_dir().is_dir());
            guard.root().to_path_buf()
        };
        assert!(!root_path.exists(), "transient session cleaned up on drop");

        let (stdin_file, cap) =
            capture_stdin_to_temp_file(Cursor::new(b"hello world"), tmp.path(), 5).unwrap();
        assert_eq!(cap.text, "hello");
        assert_eq!(cap.bytes_read, 5);
        assert!(cap.truncated);
        assert_eq!(std::fs::read_to_string(&stdin_file).unwrap(), "hello");

        let paths = rustcode_platform::AppPaths::for_user_data_dir(tmp.path().join("ud"));
        std::fs::create_dir_all(paths.extensions_dir.join("pub.ext-1.0.0")).unwrap();
        std::fs::write(
            paths.extensions_dir.join("pub.ext-1.0.0").join("package.json"),
            "{}",
        )
        .unwrap();
        let diag = collect_status_diagnostics(&paths, true, &[PathBuf::from("/ws/app")]);
        assert_eq!(diag.installed_extensions_count, 1);
        let report = format_status_report(&diag);
        assert!(report.contains("Portable Mode:    yes"));
        assert!(report.contains("Extensions:       1"));
        assert!(report.contains("/ws/app"));

        // Protocol URIs are captured in open_urls (positional or via --open-url).
        let CliAction::Run(u_opts) = parse_cli_args([
            "rustcode://file/tmp/a.rs:10:2",
            "--open-url=rustcode-insiders://vscode.git/clone?url=https://example.com/r.git",
        ])
        .unwrap()
        else {
            panic!("expected Run");
        };
        assert_eq!(u_opts.open_urls.len(), 2);
        assert!(u_opts.paths.is_empty());
    }

    #[test]
    fn test_cli_goto_parsing_including_windows_drive_letters() {
        let g1 = parse_goto_spec("foo.rs:42").unwrap();
        assert_eq!(g1.path, PathBuf::from("foo.rs"));
        assert_eq!(g1.line, 42);
        assert_eq!(g1.column, 1);
        assert_eq!(g1.line_zero_based(), 41);
        assert_eq!(g1.col_zero_based(), 0);

        let g2 = parse_goto_spec("foo.rs:42:10").unwrap();
        assert_eq!(g2.path, PathBuf::from("foo.rs"));
        assert_eq!(g2.line_zero_based(), 41);
        assert_eq!(g2.col_zero_based(), 9);

        let win_full = parse_goto_spec(r"C:\dir\file.rs:15:3").unwrap();
        assert_eq!(win_full.path, PathBuf::from(r"C:\dir\file.rs"));
        assert_eq!(win_full.line, 15);
        assert_eq!(win_full.column, 3);
        assert_eq!(win_full.line_zero_based(), 14);
        assert_eq!(win_full.col_zero_based(), 2);

        let win_no_pos = parse_goto_spec(r"D:\workspace\lib.rs").unwrap();
        assert_eq!(win_no_pos.path, PathBuf::from(r"D:\workspace\lib.rs"));
        assert_eq!(win_no_pos.line, 1);
        assert_eq!(win_no_pos.column, 1);

        let win_fwd = parse_goto_spec("C:/dir/file.rs:9").unwrap();
        assert_eq!(win_fwd.path, PathBuf::from("C:/dir/file.rs"));
        assert_eq!(win_fwd.line, 9);
        assert_eq!(win_fwd.column, 1);

        let short_unix = parse_goto_spec("a:15").unwrap();
        assert_eq!(short_unix.path, PathBuf::from("a"));
        assert_eq!(short_unix.line, 15);
        assert_eq!(short_unix.column, 1);

        let short_unix_col = parse_goto_spec("a:15:2").unwrap();
        assert_eq!(short_unix_col.path, PathBuf::from("a"));
        assert_eq!(short_unix_col.line, 15);
        assert_eq!(short_unix_col.column, 2);

        let drive_rel = parse_goto_spec("C:foo.rs:10:2").unwrap();
        assert_eq!(drive_rel.path, PathBuf::from("C:foo.rs"));
        assert_eq!(drive_rel.line, 10);
        assert_eq!(drive_rel.column, 2);
    }

    #[test]
    fn test_cli_errors_on_unknown_flags_and_missing_values() {
        assert_eq!(
            parse_cli_args(["--bogus-flag"]).unwrap_err(),
            CliError::UnknownFlag("--bogus-flag".to_string())
        );
        assert_eq!(
            parse_cli_args(["--goto"]).unwrap_err(),
            CliError::MissingValue("--goto".to_string())
        );
        assert_eq!(
            parse_cli_args(["--user-data-dir"]).unwrap_err(),
            CliError::MissingValue("--user-data-dir".to_string())
        );
        assert_eq!(
            parse_cli_args(["--extensions-dir"]).unwrap_err(),
            CliError::MissingValue("--extensions-dir".to_string())
        );
        assert!(matches!(
            parse_cli_args(["--goto", "foo.rs:notnum"]).unwrap_err(),
            CliError::InvalidGoto(_)
        ));
        assert!(matches!(
            parse_cli_args(["--goto", ""]).unwrap_err(),
            CliError::InvalidGoto(_)
        ));
    }

    #[test]
    fn test_cli_new_window_and_reuse_window_startup_modes() {
        let zero = match parse_cli_args::<[&str; 0], &str>([]).unwrap() {
            CliAction::Run(o) => o,
            other => panic!("unexpected {other:?}"),
        };
        assert_eq!(zero.startup_mode(true), StartupMode::Desktop);
        assert!(!zero.new_window);
        assert!(!zero.reuse_window);

        let headless_new = match parse_cli_args(["--headless", "--new-window", "foo.rs"]).unwrap() {
            CliAction::Run(o) => o,
            other => panic!("unexpected {other:?}"),
        };
        assert!(headless_new.new_window);
        assert_eq!(headless_new.startup_mode(true), StartupMode::Headless);

        let reuse = match parse_cli_args(["-r", "bar.rs"]).unwrap() {
            CliAction::Run(o) => o,
            other => panic!("unexpected {other:?}"),
        };
        assert!(reuse.reuse_window);
        assert!(!reuse.new_window);
        assert_eq!(reuse.startup_mode(true), StartupMode::Desktop);
    }

    #[test]
    fn test_cli_remote_and_folder_uri_flags() {
        let opts = match parse_cli_args(["--remote", "ssh-remote+build-box", "/home/me/proj"])
            .unwrap()
        {
            CliAction::Run(o) => o,
            other => panic!("unexpected {other:?}"),
        };
        assert_eq!(opts.remote.as_deref(), Some("ssh-remote+build-box"));
        assert_eq!(opts.paths, vec![PathBuf::from("/home/me/proj")]);
        assert_eq!(opts.startup_mode(true), StartupMode::Desktop);

        let opts = match parse_cli_args([
            "--folder-uri=vscode-remote://ssh-remote%2Bbox/srv/app",
            "--remote=tcp+127.0.0.1:9000",
        ])
        .unwrap()
        {
            CliAction::Run(o) => o,
            other => panic!("unexpected {other:?}"),
        };
        assert_eq!(
            opts.folder_uris,
            vec!["vscode-remote://ssh-remote%2Bbox/srv/app"]
        );
        assert_eq!(opts.remote.as_deref(), Some("tcp+127.0.0.1:9000"));
        assert_eq!(opts.startup_mode(true), StartupMode::Desktop);
        assert_eq!(opts.startup_mode(false), StartupMode::Headless);

        assert!(matches!(
            parse_cli_args(["--remote"]),
            Err(CliError::MissingValue(_))
        ));
        assert!(matches!(
            parse_cli_args(["--remote="]),
            Err(CliError::EmptyValue(_))
        ));
    }

    #[test]
    fn test_cli_locale_flag_parsing_and_errors() {
        let opts = match parse_cli_args(["--locale", "de", "--headless"]).unwrap() {
            CliAction::Run(o) => o,
            other => panic!("unexpected {other:?}"),
        };
        assert_eq!(opts.locale.as_deref(), Some("de"));

        let opts_eq = match parse_cli_args(["--locale=zh-TW"]).unwrap() {
            CliAction::Run(o) => o,
            other => panic!("unexpected {other:?}"),
        };
        assert_eq!(opts_eq.locale.as_deref(), Some("zh-TW"));

        assert_eq!(
            parse_cli_args(["--locale"]).unwrap_err(),
            CliError::MissingValue("--locale".to_string())
        );
        assert_eq!(
            parse_cli_args(["--locale="]).unwrap_err(),
            CliError::EmptyValue("--locale".to_string())
        );
    }

    #[test]
    fn test_parse_smoke_screenshot_flags() {
        let args = [
            "--gui",
            "--smoke-screenshot",
            "out.png",
            "--smoke-frames",
            "3",
        ];
        let CliAction::Run(opts) = parse_cli_args(args).unwrap() else {
            panic!("expected a run action");
        };
        assert_eq!(opts.smoke_screenshot, Some(PathBuf::from("out.png")));
        assert_eq!(opts.smoke_frames, Some(3));
        assert_eq!(opts.startup_mode(true), StartupMode::Desktop);
    }
}
