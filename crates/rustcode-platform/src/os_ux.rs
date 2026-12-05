//! Native OS UX abstractions: `AppPaths` (`dirs`) + portable mode (`RUSTCODE_PORTABLE` /
//! sibling `data/`), `rustcode://` OS URL scheme parsing & dispatch, macOS PATH CLI installation,
//! `ClipboardBackend` (`arboard` + in-memory), `FileDialogBackend`, and hardened native OS
//! `SecretStorageBackend` (Windows DPAPI with SHA-256 hashed filenames, macOS Security.framework
//! Keychain C API with zero `argv` exposure, Linux Secret Service / KWallet over stdin pipes, and
//! zero XOR obfuscation fallback).

use crate::fs::strip_windows_verbatim_prefix;
use parking_lot::{Mutex, RwLock};
use std::collections::VecDeque;
use std::fmt;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

/// Environment variable overriding portable mode root directory.
pub const ENV_RUSTCODE_PORTABLE: &str = "RUSTCODE_PORTABLE";

/// Portable data directory layout derived from `RUSTCODE_PORTABLE` or a sibling `data/`
/// directory beside the executable (`rustcode-portable-data` sibling to `.app` on macOS).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortablePaths {
    pub root: PathBuf,
    pub user_data_dir: PathBuf,
    pub extensions_dir: PathBuf,
    pub tmp_dir: PathBuf,
}

impl PortablePaths {
    /// Construct and validate a [`PortablePaths`] rooted at `root`.
    pub fn from_root(root: PathBuf) -> Result<Self, String> {
        let raw = root.to_string_lossy();
        if raw.trim().is_empty() || raw.contains('\0') {
            return Err("Portable data root cannot be empty or contain NUL bytes".to_string());
        }
        let cleaned = strip_windows_verbatim_prefix(root);
        if cleaned.is_file() {
            return Err(format!(
                "Portable data root '{}' is a regular file, expected a directory",
                cleaned.display()
            ));
        }
        Ok(Self {
            user_data_dir: cleaned.join("user-data"),
            extensions_dir: cleaned.join("extensions"),
            tmp_dir: cleaned.join("tmp"),
            root: cleaned,
        })
    }

    /// Create `user-data/`, `extensions/`, and `tmp/` inside the portable root.
    pub fn ensure_dirs(&self) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.user_data_dir)?;
        std::fs::create_dir_all(&self.extensions_dir)?;
        std::fs::create_dir_all(&self.tmp_dir)?;
        Ok(())
    }
}

/// Detect portable mode for the running process using `RUSTCODE_PORTABLE` and
/// `std::env::current_exe()`.
pub fn detect_portable_mode() -> Option<PortablePaths> {
    let env_portable = std::env::var_os(ENV_RUSTCODE_PORTABLE)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let exe = std::env::current_exe().ok();
    detect_portable_mode_for(
        exe.as_deref(),
        env_portable.as_deref(),
        std::env::consts::OS,
    )
}

/// Pure, testable portable mode detector parameterized by executable path,
/// `RUSTCODE_PORTABLE` value, and target OS (`"macos"`, `"windows"`, `"linux"`).
pub fn detect_portable_mode_for(
    exe: Option<&Path>,
    env_portable: Option<&Path>,
    target_os: &str,
) -> Option<PortablePaths> {
    if let Some(env_root) = env_portable {
        if let Ok(paths) = PortablePaths::from_root(env_root.to_path_buf()) {
            return Some(paths);
        }
    }

    let exe = exe?;
    let exe_dir = exe.parent()?;

    if target_os == "macos" {
        if let Some(app_bundle) = find_enclosing_macos_app_bundle(exe) {
            if let Some(parent) = app_bundle.parent() {
                let candidate = parent.join("rustcode-portable-data");
                if candidate.is_dir() {
                    return PortablePaths::from_root(candidate).ok();
                }
            }
        }
    }

    let direct_sibling = exe_dir.join("data");
    if direct_sibling.is_dir() {
        return PortablePaths::from_root(direct_sibling).ok();
    }

    if exe_dir
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case("bin"))
    {
        if let Some(install_root) = exe_dir.parent() {
            let root_sibling = install_root.join("data");
            if root_sibling.is_dir() {
                return PortablePaths::from_root(root_sibling).ok();
            }
        }
    }

    None
}

fn find_enclosing_macos_app_bundle(path: &Path) -> Option<PathBuf> {
    for ancestor in path.ancestors() {
        if ancestor
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("app"))
        {
            return Some(ancestor.to_path_buf());
        }
    }
    None
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppPaths {
    pub user_data_dir: PathBuf,
    pub settings_file: PathBuf,
    pub keybindings_file: PathBuf,
    pub extensions_dir: PathBuf,
    pub state_db_file: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspacePaths {
    pub root: PathBuf,
    pub vscode_dir: PathBuf,
    pub settings_file: PathBuf,
    pub extensions_dir: PathBuf,
    pub launch_file: PathBuf,
}

impl AppPaths {
    /// Resolve platform user-data/config paths using `dirs` with optional CLI overrides
    /// (`--user-data-dir`, `--extensions-dir`) and automatic portable mode detection.
    pub fn resolve(
        user_data_dir_override: Option<&Path>,
        extensions_dir_override: Option<&Path>,
    ) -> Self {
        let portable = if user_data_dir_override.is_none() || extensions_dir_override.is_none() {
            detect_portable_mode()
        } else {
            None
        };
        Self::resolve_with_portable(
            user_data_dir_override,
            extensions_dir_override,
            portable.as_ref(),
        )
    }

    /// Resolve paths with an explicit [`PortablePaths`] snapshot (deterministic for tests).
    pub fn resolve_with_portable(
        user_data_dir_override: Option<&Path>,
        extensions_dir_override: Option<&Path>,
        portable: Option<&PortablePaths>,
    ) -> Self {
        let user_data_dir = match user_data_dir_override {
            Some(dir) if !dir.as_os_str().is_empty() => {
                strip_windows_verbatim_prefix(dir.to_path_buf())
            }
            _ => portable
                .map(|p| p.user_data_dir.clone())
                .unwrap_or_else(Self::default_user_data_dir),
        };

        let extensions_dir = match extensions_dir_override {
            Some(dir) if !dir.as_os_str().is_empty() => {
                strip_windows_verbatim_prefix(dir.to_path_buf())
            }
            _ => match (user_data_dir_override, portable) {
                (None, Some(p)) => p.extensions_dir.clone(),
                _ => user_data_dir.join("extensions"),
            },
        };

        Self {
            settings_file: user_data_dir.join("settings.json"),
            keybindings_file: user_data_dir.join("keybindings.json"),
            state_db_file: user_data_dir.join("state.db"),
            user_data_dir,
            extensions_dir,
        }
    }

    pub fn for_user_data_dir(dir: impl AsRef<Path>) -> Self {
        Self::resolve_with_portable(Some(dir.as_ref()), None, None)
    }

    pub fn with_extensions_dir(mut self, dir: impl AsRef<Path>) -> Self {
        if !dir.as_ref().as_os_str().is_empty() {
            self.extensions_dir = strip_windows_verbatim_prefix(dir.as_ref().to_path_buf());
        }
        self
    }

    pub fn default_user_data_dir() -> PathBuf {
        let base = dirs::config_dir()
            .map(|dir| dir.join("rustcode"))
            .or_else(|| dirs::home_dir().map(|home| home.join(".rustcode")))
            .unwrap_or_else(|| PathBuf::from(".rustcode"));
        strip_windows_verbatim_prefix(base)
    }

    pub fn workspace_paths(workspace_root: impl AsRef<Path>) -> WorkspacePaths {
        let root = strip_windows_verbatim_prefix(workspace_root.as_ref().to_path_buf());
        let vscode_dir = root.join(".vscode");
        WorkspacePaths {
            settings_file: vscode_dir.join("settings.json"),
            extensions_dir: vscode_dir.join("extensions"),
            launch_file: vscode_dir.join("launch.json"),
            vscode_dir,
            root,
        }
    }

    pub fn profiles_dir(&self) -> PathBuf {
        self.user_data_dir.join("profiles")
    }

    pub fn secrets_dir(&self) -> PathBuf {
        self.user_data_dir.join("secrets")
    }

    pub fn trusted_folders_file(&self) -> PathBuf {
        self.user_data_dir.join("trusted-folders.json")
    }

    pub fn backups_dir(&self) -> PathBuf {
        self.user_data_dir.join("Backups")
    }

    pub fn crashes_dir(&self) -> PathBuf {
        self.user_data_dir.join("crashes")
    }

    pub fn argv_file(&self) -> PathBuf {
        self.user_data_dir.join("argv.json")
    }

    pub fn tmp_dir(&self) -> PathBuf {
        self.user_data_dir.join("tmp")
    }

    pub fn ensure_user_dirs(&self) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.user_data_dir)?;
        std::fs::create_dir_all(&self.extensions_dir)?;
        Ok(())
    }
}

impl WorkspacePaths {
    pub fn extensions_recommendations_file(&self) -> PathBuf {
        self.vscode_dir.join("extensions.json")
    }
}

impl Default for AppPaths {
    fn default() -> Self {
        Self::resolve(None, None)
    }
}

// ============================================================================
// OS URL Protocol Handlers (`rustcode://` & `rustcode-insiders://`)
// ============================================================================

/// Supported RustCode OS URL scheme variants.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProtocolScheme {
    Stable,
    Insiders,
}

impl ProtocolScheme {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stable => "rustcode",
            Self::Insiders => "rustcode-insiders",
        }
    }
}

/// Decoded action from a `rustcode://` or `rustcode-insiders://` URI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProtocolAction {
    /// `rustcode://file/<path>[:line[:col]][?windowId=_blank]`
    OpenFile {
        scheme: ProtocolScheme,
        path: PathBuf,
        line: Option<usize>,
        column: Option<usize>,
        query: Vec<(String, String)>,
    },
    /// `rustcode://settings[/<settingKey>]`
    OpenSettings {
        scheme: ProtocolScheme,
        setting_key: Option<String>,
    },
    /// `rustcode://<publisher>.<ext>[/<path>][?<query>][#<fragment>]` (including `vscode.git/...`).
    ExtensionUri {
        scheme: ProtocolScheme,
        extension_id: String,
        path: String,
        query: Vec<(String, String)>,
        fragment: Option<String>,
        raw_uri: String,
    },
}

/// Validation failure returned by [`parse_rustcode_uri`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProtocolUriError {
    ControlCharacters,
    InvalidScheme(String),
    EmptyAuthority,
    PathTraversal(String),
    InvalidEncoding(String),
    InvalidExtensionId(String),
    MalformedFilePath(String),
}

impl fmt::Display for ProtocolUriError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ControlCharacters => write!(f, "URI contains forbidden control characters"),
            Self::InvalidScheme(s) => write!(
                f,
                "unsupported URI scheme '{s}' (expected rustcode:// or rustcode-insiders://)"
            ),
            Self::EmptyAuthority => write!(f, "URI authority cannot be empty"),
            Self::PathTraversal(p) => write!(f, "URI path contains forbidden traversal '{p}'"),
            Self::InvalidEncoding(s) => write!(f, "invalid percent-encoding in URI: {s}"),
            Self::InvalidExtensionId(id) => {
                write!(f, "invalid extension authority '{id}' (expected publisher.name)")
            }
            Self::MalformedFilePath(p) => write!(f, "malformed file URI path '{p}'"),
        }
    }
}

impl std::error::Error for ProtocolUriError {}

/// Returns `true` when `raw` starts with `rustcode://` or `rustcode-insiders://` (ASCII case-insensitive).
pub fn is_rustcode_protocol_uri(raw: &str) -> bool {
    let trimmed = raw.trim();
    trimmed
        .get(..11)
        .is_some_and(|p| p.eq_ignore_ascii_case("rustcode://"))
        || trimmed
            .get(..20)
            .is_some_and(|p| p.eq_ignore_ascii_case("rustcode-insiders://"))
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn percent_decode_strict(raw: &str) -> Result<String, ProtocolUriError> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err(ProtocolUriError::InvalidEncoding(raw.to_string()));
            }
            let hi = hex_nibble(bytes[i + 1])
                .ok_or_else(|| ProtocolUriError::InvalidEncoding(raw.to_string()))?;
            let lo = hex_nibble(bytes[i + 2])
                .ok_or_else(|| ProtocolUriError::InvalidEncoding(raw.to_string()))?;
            let decoded = (hi << 4) | lo;
            if decoded < 0x20 || decoded == 0x7f {
                return Err(ProtocolUriError::ControlCharacters);
            }
            out.push(decoded);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| ProtocolUriError::InvalidEncoding(raw.to_string()))
}

fn has_traversal_segment(raw_or_decoded: &str) -> bool {
    raw_or_decoded
        .split(['/', '\\'])
        .any(|seg| seg == "..")
}

fn parse_query_pairs(query: &str) -> Result<Vec<(String, String)>, ProtocolUriError> {
    if query.is_empty() {
        return Ok(Vec::new());
    }
    let mut pairs = Vec::new();
    for part in query.split('&') {
        if part.is_empty() {
            continue;
        }
        let (k, v) = part.split_once('=').unwrap_or((part, ""));
        pairs.push((
            percent_decode_strict(&k.replace('+', " "))?,
            percent_decode_strict(&v.replace('+', " "))?,
        ));
    }
    Ok(pairs)
}

fn is_valid_extension_authority(authority: &str) -> bool {
    let Some((publisher, name)) = authority.split_once('.') else {
        return false;
    };
    if publisher.is_empty() || name.is_empty() || name.contains('.') {
        return false;
    }
    let valid_part = |s: &str| {
        s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
            && s.bytes().next().is_some_and(|b| b.is_ascii_alphanumeric())
    };
    valid_part(publisher) && valid_part(name)
}

fn split_file_line_col(path_str: &str) -> Result<(String, Option<usize>, Option<usize>), ProtocolUriError> {
    let is_win_drive = |s: &str| {
        let b = s.as_bytes();
        b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
    };
    let (prefix, rest) = if is_win_drive(path_str) {
        (&path_str[..2], &path_str[2..])
    } else {
        ("", path_str)
    };
    let Some((before_last, last)) = rest.rsplit_once(':') else {
        return Ok((path_str.to_string(), None, None));
    };
    if last.is_empty() || !last.bytes().all(|b| b.is_ascii_digit()) {
        return Ok((path_str.to_string(), None, None));
    }
    let last_num = last
        .parse::<usize>()
        .map_err(|_| ProtocolUriError::MalformedFilePath(path_str.to_string()))?;
    if let Some((file_part, maybe_line)) = before_last.rsplit_once(':') {
        if !maybe_line.is_empty() && maybe_line.bytes().all(|b| b.is_ascii_digit()) {
            let line_num = maybe_line
                .parse::<usize>()
                .map_err(|_| ProtocolUriError::MalformedFilePath(path_str.to_string()))?;
            let combined = format!("{prefix}{file_part}");
            if combined.is_empty() {
                return Err(ProtocolUriError::MalformedFilePath(path_str.to_string()));
            }
            return Ok((combined, Some(line_num.max(1)), Some(last_num.max(1))));
        }
    }
    let combined = format!("{prefix}{before_last}");
    if combined.is_empty() {
        return Err(ProtocolUriError::MalformedFilePath(path_str.to_string()));
    }
    Ok((combined, Some(last_num.max(1)), None))
}

/// Parse and validate a `rustcode://` or `rustcode-insiders://` URI, rejecting malformed
/// schemes, control characters, invalid percent-encoding, and path traversal (`..`).
pub fn parse_rustcode_uri(raw: &str) -> Result<ProtocolAction, ProtocolUriError> {
    let trimmed = raw.trim();
    if trimmed.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(ProtocolUriError::ControlCharacters);
    }

    let (scheme, after_scheme) = if trimmed
        .get(..11)
        .is_some_and(|p| p.eq_ignore_ascii_case("rustcode://"))
    {
        (ProtocolScheme::Stable, &trimmed[11..])
    } else if trimmed
        .get(..20)
        .is_some_and(|p| p.eq_ignore_ascii_case("rustcode-insiders://"))
    {
        (ProtocolScheme::Insiders, &trimmed[20..])
    } else {
        let bad = trimmed.split("://").next().unwrap_or(trimmed);
        return Err(ProtocolUriError::InvalidScheme(bad.to_string()));
    };

    let (before_frag, raw_fragment) = match after_scheme.split_once('#') {
        Some((l, r)) => (l, Some(percent_decode_strict(r)?)),
        None => (after_scheme, None),
    };
    let (before_query, raw_query) = match before_frag.split_once('?') {
        Some((l, r)) => (l, r),
        None => (before_frag, ""),
    };
    let (raw_authority, raw_path) = match before_query.find('/') {
        Some(idx) => (&before_query[..idx], &before_query[idx..]),
        None => (before_query, ""),
    };

    if raw_authority.is_empty() {
        return Err(ProtocolUriError::EmptyAuthority);
    }
    if has_traversal_segment(raw_path) {
        return Err(ProtocolUriError::PathTraversal(raw_path.to_string()));
    }
    let decoded_path = percent_decode_strict(raw_path)?;
    if has_traversal_segment(&decoded_path) {
        return Err(ProtocolUriError::PathTraversal(decoded_path));
    }
    let query = parse_query_pairs(raw_query)?;
    let authority_lower = raw_authority.to_ascii_lowercase();

    match authority_lower.as_str() {
        "file" => {
            if decoded_path.is_empty() || decoded_path == "/" {
                return Err(ProtocolUriError::MalformedFilePath(decoded_path));
            }
            // Reject UNC-like double slashes trying to escape to remote shares via `rustcode://file//host/share`.
            if decoded_path.starts_with("//") || decoded_path.starts_with("/\\") {
                return Err(ProtocolUriError::PathTraversal(decoded_path));
            }
            // Strip leading '/' before a Windows drive letter (`rustcode://file/c:/foo.rs` -> `c:/foo.rs`).
            let fs_str = if decoded_path.len() >= 3
                && decoded_path.as_bytes()[0] == b'/'
                && decoded_path.as_bytes()[1].is_ascii_alphabetic()
                && decoded_path.as_bytes()[2] == b':'
            {
                &decoded_path[1..]
            } else {
                decoded_path.as_str()
            };
            let (file_path, line, column) = split_file_line_col(fs_str)?;
            let candidate = PathBuf::from(&file_path);
            if candidate
                .components()
                .any(|c| matches!(c, Component::ParentDir))
            {
                return Err(ProtocolUriError::PathTraversal(file_path));
            }
            Ok(ProtocolAction::OpenFile {
                scheme,
                path: candidate,
                line,
                column,
                query,
            })
        }
        "settings" => {
            let key = decoded_path.trim_matches('/').trim();
            Ok(ProtocolAction::OpenSettings {
                scheme,
                setting_key: (!key.is_empty()).then(|| key.to_string()),
            })
        }
        _ => {
            if !is_valid_extension_authority(&authority_lower) {
                return Err(ProtocolUriError::InvalidExtensionId(
                    raw_authority.to_string(),
                ));
            }
            let normalized_path = if decoded_path.is_empty() {
                "/".to_string()
            } else {
                decoded_path
            };
            Ok(ProtocolAction::ExtensionUri {
                scheme,
                extension_id: authority_lower,
                path: normalized_path,
                query,
                fragment: raw_fragment,
                raw_uri: trimmed.to_string(),
            })
        }
    }
}

/// Sink implemented by desktop/window dispatchers to handle incoming `rustcode://` URIs.
pub trait ProtocolUriDispatcher {
    fn dispatch(&mut self, action: ProtocolAction) -> Result<(), String>;
}

/// Parse `raw` and forward the validated [`ProtocolAction`] to `dispatcher`.
pub fn dispatch_rustcode_uri(
    raw: &str,
    dispatcher: &mut dyn ProtocolUriDispatcher,
) -> Result<ProtocolAction, String> {
    let action = parse_rustcode_uri(raw).map_err(|e| e.to_string())?;
    dispatcher.dispatch(action.clone())?;
    Ok(action)
}

// ============================================================================
// macOS "Install 'rustcode' in PATH" / Uninstall Helper
// ============================================================================

/// Default system PATH symlink location on macOS (matching VS Code's `code` launcher).
pub const MACOS_DEFAULT_CLI_SYMLINK: &str = "/usr/local/bin/rustcode";

/// Configuration for installing/uninstalling the `rustcode` CLI symlink on macOS
/// (parameterized with mockable paths for cross-platform unit testing).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacOsPathInstallConfig {
    /// Path to `RustCode.app` bundle or an executable inside it.
    pub app_bundle_or_exe: PathBuf,
    /// Destination symlink path (defaults to `/usr/local/bin/rustcode`).
    pub target_link: PathBuf,
    /// When `true` on macOS, falls back to AppleScript `with administrator privileges` if
    /// creating/removing the symlink fails with `PermissionDenied`.
    pub allow_privilege_escalation: bool,
}

impl MacOsPathInstallConfig {
    pub fn new(app_bundle_or_exe: PathBuf) -> Self {
        Self {
            app_bundle_or_exe,
            target_link: PathBuf::from(MACOS_DEFAULT_CLI_SYMLINK),
            allow_privilege_escalation: true,
        }
    }

    pub fn with_target_link(mut self, target_link: PathBuf) -> Self {
        self.target_link = target_link;
        self
    }

    pub fn with_privilege_escalation(mut self, allow: bool) -> Self {
        self.allow_privilege_escalation = allow;
        self
    }
}

/// Current installation status of the `rustcode` PATH symlink.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MacOsPathStatus {
    Installed { link: PathBuf, target: PathBuf },
    InstalledOther { link: PathBuf, target: PathBuf },
    OccupiedNonSymlink { link: PathBuf },
    NotInstalled { link: PathBuf },
}

/// Resolve the launcher script/binary inside `RustCode.app` (`Contents/Resources/app/bin/rustcode`,
/// `Contents/Resources/bin/rustcode`, `Contents/MacOS/rustcode`) or a direct executable file.
pub fn resolve_macos_cli_source(app_bundle_or_exe: &Path) -> Result<PathBuf, String> {
    if let Some(bundle) = find_enclosing_macos_app_bundle(app_bundle_or_exe) {
        let candidates = [
            bundle
                .join("Contents")
                .join("Resources")
                .join("app")
                .join("bin")
                .join("rustcode"),
            bundle
                .join("Contents")
                .join("Resources")
                .join("bin")
                .join("rustcode"),
            bundle.join("Contents").join("MacOS").join("rustcode"),
        ];
        for cand in candidates {
            if cand.is_file() {
                return Ok(cand);
            }
        }
        return Err(format!(
            "Could not find rustcode CLI launcher inside bundle '{}'",
            bundle.display()
        ));
    }
    if app_bundle_or_exe.is_file() {
        return Ok(app_bundle_or_exe.to_path_buf());
    }
    Err(format!(
        "RustCode CLI launcher '{}' does not exist",
        app_bundle_or_exe.display()
    ))
}

/// Single-quote a POSIX path strictly for AppleScript `do shell script`, rejecting NUL/CR/LF.
fn quote_posix_for_osascript(path: &Path) -> Result<String, String> {
    let s = path
        .to_str()
        .ok_or_else(|| "Path must be valid UTF-8 for privilege escalation".to_string())?;
    if s.is_empty() || s.bytes().any(|b| b == 0 || b == b'\n' || b == b'\r') {
        return Err("Path contains forbidden control characters".to_string());
    }
    let posix_quoted = format!("'{}'", s.replace('\'', "'\\''"));
    // Escape backslashes and double quotes for embedding inside an AppleScript `"..."` literal.
    Ok(posix_quoted.replace('\\', "\\\\").replace('"', "\\\""))
}

/// Build the AppleScript `do shell script` snippet for privileged macOS PATH symlink install.
pub fn build_osascript_install_command(source: &Path, target_link: &Path) -> Result<String, String> {
    let parent = target_link
        .parent()
        .ok_or_else(|| "Target symlink must have a parent directory".to_string())?;
    let q_parent = quote_posix_for_osascript(parent)?;
    let q_src = quote_posix_for_osascript(source)?;
    let q_dst = quote_posix_for_osascript(target_link)?;
    Ok(format!(
        "do shell script \"mkdir -p -- {q_parent} && ln -sfn -- {q_src} {q_dst}\" with administrator privileges"
    ))
}

/// Build the AppleScript `do shell script` snippet for privileged macOS PATH symlink uninstall.
pub fn build_osascript_uninstall_command(target_link: &Path) -> Result<String, String> {
    let q_dst = quote_posix_for_osascript(target_link)?;
    Ok(format!(
        "do shell script \"rm -f -- {q_dst}\" with administrator privileges"
    ))
}

/// Inspect whether `config.target_link` points at this app's CLI source.
pub fn check_macos_path_status(config: &MacOsPathInstallConfig) -> MacOsPathStatus {
    let Ok(meta) = std::fs::symlink_metadata(&config.target_link) else {
        return MacOsPathStatus::NotInstalled {
            link: config.target_link.clone(),
        };
    };
    if !meta.file_type().is_symlink() {
        return MacOsPathStatus::OccupiedNonSymlink {
            link: config.target_link.clone(),
        };
    }
    let Ok(existing_target) = std::fs::read_link(&config.target_link) else {
        return MacOsPathStatus::NotInstalled {
            link: config.target_link.clone(),
        };
    };
    match resolve_macos_cli_source(&config.app_bundle_or_exe) {
        Ok(expected) if existing_target == expected => MacOsPathStatus::Installed {
            link: config.target_link.clone(),
            target: existing_target,
        },
        _ => MacOsPathStatus::InstalledOther {
            link: config.target_link.clone(),
            target: existing_target,
        },
    }
}

/// Install the `rustcode` CLI symlink (Shell Command: Install 'rustcode' command in PATH).
pub fn install_macos_cli_in_path(config: &MacOsPathInstallConfig) -> Result<PathBuf, String> {
    let source = resolve_macos_cli_source(&config.app_bundle_or_exe)?;
    let parent = config
        .target_link
        .parent()
        .ok_or_else(|| "Target symlink path has no parent directory".to_string())?;

    if let Ok(meta) = std::fs::symlink_metadata(&config.target_link) {
        if !meta.file_type().is_symlink() {
            return Err(format!(
                "Refusing to overwrite non-symlink file at '{}'",
                config.target_link.display()
            ));
        }
    }

    let direct_res = (|| -> std::io::Result<()> {
        std::fs::create_dir_all(parent)?;
        if std::fs::symlink_metadata(&config.target_link).is_ok() {
            std::fs::remove_file(&config.target_link)?;
        }
        create_file_symlink(&source, &config.target_link)
    })();

    match direct_res {
        Ok(()) => Ok(config.target_link.clone()),
        Err(err)
            if cfg!(target_os = "macos")
                && config.allow_privilege_escalation
                && err.kind() == std::io::ErrorKind::PermissionDenied =>
        {
            let script = build_osascript_install_command(&source, &config.target_link)?;
            run_osascript(&script)?;
            Ok(config.target_link.clone())
        }
        Err(err) => Err(format!(
            "Failed to install symlink '{}' -> '{}': {err}",
            config.target_link.display(),
            source.display()
        )),
    }
}

/// Uninstall the `rustcode` CLI symlink if (and only if) it is a symlink pointing to our launcher.
/// Returns `Ok(true)` if removed, `Ok(false)` if not installed.
pub fn uninstall_macos_cli_from_path(config: &MacOsPathInstallConfig) -> Result<bool, String> {
    match check_macos_path_status(config) {
        MacOsPathStatus::NotInstalled { .. } => Ok(false),
        MacOsPathStatus::OccupiedNonSymlink { link } => Err(format!(
            "Refusing to remove non-symlink file at '{}'",
            link.display()
        )),
        MacOsPathStatus::InstalledOther { link, target } => Err(format!(
            "Refusing to remove symlink '{}' pointing to unrelated target '{}'",
            link.display(),
            target.display()
        )),
        MacOsPathStatus::Installed { link, .. } => match std::fs::remove_file(&link) {
            Ok(()) => Ok(true),
            Err(err)
                if cfg!(target_os = "macos")
                    && config.allow_privilege_escalation
                    && err.kind() == std::io::ErrorKind::PermissionDenied =>
            {
                let script = build_osascript_uninstall_command(&link)?;
                run_osascript(&script)?;
                Ok(true)
            }
            Err(err) => Err(format!(
                "Failed to remove symlink '{}': {err}",
                link.display()
            )),
        },
    }
}

#[cfg(unix)]
fn create_file_symlink(source: &Path, link: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(source, link)
}

#[cfg(windows)]
fn create_file_symlink(source: &Path, link: &Path) -> std::io::Result<()> {
    std::os::windows::fs::symlink_file(source, link)
}

fn run_osascript(script: &str) -> Result<(), String> {
    let output = std::process::Command::new("/usr/bin/osascript")
        .args(["-e", script])
        .output()
        .map_err(|e| format!("Failed to invoke osascript: {e}"))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(format!(
            "osascript failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    }
}

// ============================================================================
// Clipboard & File Dialog Backends
// ============================================================================

pub trait ClipboardBackend: Send + Sync {
    fn read_text(&self) -> Result<String, String>;
    fn write_text(&self, text: &str) -> Result<(), String>;
}

#[derive(Debug, Clone, Default)]
pub struct InMemoryClipboardBackend {
    text: Arc<RwLock<String>>,
}

impl InMemoryClipboardBackend {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_initial(text: impl Into<String>) -> Self {
        Self {
            text: Arc::new(RwLock::new(text.into())),
        }
    }
}

impl ClipboardBackend for InMemoryClipboardBackend {
    fn read_text(&self) -> Result<String, String> {
        Ok(self.text.read().clone())
    }

    fn write_text(&self, text: &str) -> Result<(), String> {
        *self.text.write() = text.to_string();
        Ok(())
    }
}

#[derive(Default)]
pub struct ArboardClipboardBackend {
    clipboard: Mutex<Option<arboard::Clipboard>>,
}

impl fmt::Debug for ArboardClipboardBackend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ArboardClipboardBackend").finish()
    }
}

impl ArboardClipboardBackend {
    pub fn new() -> Self {
        Self {
            clipboard: Mutex::new(None),
        }
    }

    fn with_clipboard<T, F>(&self, op: F) -> Result<T, String>
    where
        F: FnOnce(&mut arboard::Clipboard) -> Result<T, arboard::Error>,
    {
        let mut guard = self.clipboard.lock();
        if guard.is_none() {
            let created = arboard::Clipboard::new()
                .map_err(|err| format!("OS clipboard unavailable: {}", err))?;
            *guard = Some(created);
        }

        let clipboard = guard.as_mut().expect("clipboard initialized above");
        match op(clipboard) {
            Ok(val) => Ok(val),
            Err(err) => {
                *guard = None;
                Err(format!("OS clipboard error: {}", err))
            }
        }
    }
}

impl ClipboardBackend for ArboardClipboardBackend {
    fn read_text(&self) -> Result<String, String> {
        self.with_clipboard(|cb| cb.get_text())
    }

    fn write_text(&self, text: &str) -> Result<(), String> {
        self.with_clipboard(|cb| cb.set_text(text))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FileDialogOptions {
    pub title: Option<String>,
    pub default_directory: Option<PathBuf>,
    pub default_file_name: Option<String>,
    pub filters: Vec<(String, Vec<String>)>,
}

pub trait FileDialogBackend: Send + Sync {
    fn pick_open_file(&self, options: &FileDialogOptions) -> Option<PathBuf>;
    fn pick_open_folder(&self, options: &FileDialogOptions) -> Option<PathBuf>;
    fn pick_save_file(&self, options: &FileDialogOptions) -> Option<PathBuf>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileDialogRequestKind {
    OpenFile,
    OpenFolder,
    SaveFile,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedDialogRequest {
    pub kind: FileDialogRequestKind,
    pub options: FileDialogOptions,
}

pub type FileDialogCallback = Arc<dyn Fn(&FileDialogOptions) -> Option<PathBuf> + Send + Sync>;

#[derive(Default)]
struct MockFileDialogState {
    open_file_queue: VecDeque<Option<PathBuf>>,
    open_folder_queue: VecDeque<Option<PathBuf>>,
    save_file_queue: VecDeque<Option<PathBuf>>,
    open_file_callback: Option<FileDialogCallback>,
    open_folder_callback: Option<FileDialogCallback>,
    save_file_callback: Option<FileDialogCallback>,
    recorded: Vec<RecordedDialogRequest>,
}

#[derive(Clone, Default)]
pub struct MockFileDialogBackend {
    state: Arc<Mutex<MockFileDialogState>>,
}

impl fmt::Debug for MockFileDialogBackend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MockFileDialogBackend").finish()
    }
}

impl MockFileDialogBackend {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push_open_file(&self, result: Option<PathBuf>) {
        self.state.lock().open_file_queue.push_back(result);
    }

    pub fn push_open_folder(&self, result: Option<PathBuf>) {
        self.state.lock().open_folder_queue.push_back(result);
    }

    pub fn push_save_file(&self, result: Option<PathBuf>) {
        self.state.lock().save_file_queue.push_back(result);
    }

    pub fn set_open_file_callback<F>(&self, cb: F)
    where
        F: Fn(&FileDialogOptions) -> Option<PathBuf> + Send + Sync + 'static,
    {
        self.state.lock().open_file_callback = Some(Arc::new(cb));
    }

    pub fn set_open_folder_callback<F>(&self, cb: F)
    where
        F: Fn(&FileDialogOptions) -> Option<PathBuf> + Send + Sync + 'static,
    {
        self.state.lock().open_folder_callback = Some(Arc::new(cb));
    }

    pub fn set_save_file_callback<F>(&self, cb: F)
    where
        F: Fn(&FileDialogOptions) -> Option<PathBuf> + Send + Sync + 'static,
    {
        self.state.lock().save_file_callback = Some(Arc::new(cb));
    }

    pub fn recorded_requests(&self) -> Vec<RecordedDialogRequest> {
        self.state.lock().recorded.clone()
    }

    pub fn clear_recorded_requests(&self) {
        self.state.lock().recorded.clear();
    }
}

impl FileDialogBackend for MockFileDialogBackend {
    fn pick_open_file(&self, options: &FileDialogOptions) -> Option<PathBuf> {
        let cb = {
            let mut guard = self.state.lock();
            guard.recorded.push(RecordedDialogRequest {
                kind: FileDialogRequestKind::OpenFile,
                options: options.clone(),
            });
            if let Some(queued) = guard.open_file_queue.pop_front() {
                return queued;
            }
            guard.open_file_callback.clone()
        };
        cb.and_then(|f| f(options))
    }

    fn pick_open_folder(&self, options: &FileDialogOptions) -> Option<PathBuf> {
        let cb = {
            let mut guard = self.state.lock();
            guard.recorded.push(RecordedDialogRequest {
                kind: FileDialogRequestKind::OpenFolder,
                options: options.clone(),
            });
            if let Some(queued) = guard.open_folder_queue.pop_front() {
                return queued;
            }
            guard.open_folder_callback.clone()
        };
        cb.and_then(|f| f(options))
    }

    fn pick_save_file(&self, options: &FileDialogOptions) -> Option<PathBuf> {
        let cb = {
            let mut guard = self.state.lock();
            guard.recorded.push(RecordedDialogRequest {
                kind: FileDialogRequestKind::SaveFile,
                options: options.clone(),
            });
            if let Some(queued) = guard.save_file_queue.pop_front() {
                return queued;
            }
            guard.save_file_callback.clone()
        };
        cb.and_then(|f| f(options))
    }
}

#[cfg(feature = "desktop")]
#[derive(Debug, Default, Clone, Copy)]
pub struct RfdFileDialogBackend;

#[cfg(feature = "desktop")]
impl RfdFileDialogBackend {
    pub fn new() -> Self {
        Self
    }

    fn build_dialog(options: &FileDialogOptions) -> rfd::FileDialog {
        let mut dialog = rfd::FileDialog::new();
        if let Some(title) = &options.title {
            dialog = dialog.set_title(title);
        }
        if let Some(dir) = &options.default_directory {
            dialog = dialog.set_directory(dir);
        }
        if let Some(file_name) = &options.default_file_name {
            dialog = dialog.set_file_name(file_name);
        }
        for (name, exts) in &options.filters {
            let ext_refs: Vec<&str> = exts.iter().map(String::as_str).collect();
            dialog = dialog.add_filter(name, &ext_refs);
        }
        dialog
    }
}

#[cfg(feature = "desktop")]
impl FileDialogBackend for RfdFileDialogBackend {
    fn pick_open_file(&self, options: &FileDialogOptions) -> Option<PathBuf> {
        Self::build_dialog(options).pick_file()
    }

    fn pick_open_folder(&self, options: &FileDialogOptions) -> Option<PathBuf> {
        Self::build_dialog(options).pick_folder()
    }

    fn pick_save_file(&self, options: &FileDialogOptions) -> Option<PathBuf> {
        Self::build_dialog(options).save_file()
    }
}

// ============================================================================
// Hardened Native Secret Storage (Zero XOR / RCSEC0 Fallback)
// ============================================================================

/// Abstract secret storage backend for VS Code `ExtensionContext.secrets`.
pub trait SecretStorageBackend: Send + Sync {
    fn get_secret(&self, account: &str) -> Result<Option<String>, String>;
    fn set_secret(&self, account: &str, value: &str) -> Result<(), String>;
    fn delete_secret(&self, account: &str) -> Result<(), String>;
}

/// Deterministic in-memory secret storage backend solely for headless execution and unit tests.
#[derive(Clone, Default)]
pub struct InMemorySecretStorageBackend {
    entries: Arc<RwLock<std::collections::BTreeMap<String, String>>>,
}

impl fmt::Debug for InMemorySecretStorageBackend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InMemorySecretStorageBackend")
            .field("count", &self.entries.read().len())
            .finish()
    }
}

/// Alias matching M8.3 secret storage terminology (`MemorySecretBackend`).
pub type MemorySecretBackend = InMemorySecretStorageBackend;

impl InMemorySecretStorageBackend {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn list_accounts(&self) -> Vec<String> {
        self.entries.read().keys().cloned().collect()
    }

    pub fn len(&self) -> usize {
        self.entries.read().len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.read().is_empty()
    }
}

impl SecretStorageBackend for InMemorySecretStorageBackend {
    fn get_secret(&self, account: &str) -> Result<Option<String>, String> {
        validate_secret_account(account)?;
        Ok(self.entries.read().get(account).cloned())
    }

    fn set_secret(&self, account: &str, value: &str) -> Result<(), String> {
        validate_secret_account(account)?;
        self.entries
            .write()
            .insert(account.to_string(), value.to_string());
        Ok(())
    }

    fn delete_secret(&self, account: &str) -> Result<(), String> {
        validate_secret_account(account)?;
        self.entries.write().remove(account);
        Ok(())
    }
}

fn validate_secret_account(account: &str) -> Result<(), String> {
    if account.trim().is_empty() {
        return Err("Secret account identifier cannot be empty".to_string());
    }
    if account.contains('\0') {
        return Err("Secret account identifier cannot contain NUL bytes".to_string());
    }
    Ok(())
}

/// Pure-Rust FIPS 180-4 SHA-256 digest (used to hash secret filenames without adding
/// crate dependencies to `rustcode-platform`).
pub fn sha256_bytes(input: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (input.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity((input.len() + 9).div_ceil(64) * 64);
    padded.extend_from_slice(input);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    let mut w = [0u32; 64];
    for chunk in padded.as_chunks::<64>().0 {
        for (i, word) in chunk.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(*word);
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
        for (&k, &wi) in K.iter().zip(w.iter()) {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(k)
                .wrapping_add(wi);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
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

/// Lowercase hex-encoded SHA-256 digest of `input`.
pub fn sha256_hex(input: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let digest = sha256_bytes(input);
    let mut out = String::with_capacity(64);
    for b in digest {
        out.push(DIGITS[(b >> 4) as usize] as char);
        out.push(DIGITS[(b & 0x0f) as usize] as char);
    }
    out
}

/// Fixed-length SHA-256 hashed filename (`<64-hex>.sec`) preventing path traversal,
/// OS-illegal filename characters, path length overflow, and secret key name leakage on disk.
pub fn encode_secret_filename(account: &str) -> String {
    format!("{}.sec", sha256_hex(account.as_bytes()))
}

#[cfg(windows)]
fn legacy_hex_secret_filename(account: &str) -> String {
    let mut out = String::with_capacity(account.len() * 2 + 4);
    for b in account.as_bytes() {
        out.push_str(&format!("{b:02x}"));
    }
    out.push_str(".sec");
    out
}

#[cfg(windows)]
const SECRET_ENVELOPE_DPAPI_PREFIX: &str = "RCSEC1:";

#[cfg(any(windows, test))]
fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0];
        let b1 = chunk.get(1).copied().unwrap_or(0);
        let b2 = chunk.get(2).copied().unwrap_or(0);
        out.push(TABLE[(b0 >> 2) as usize] as char);
        out.push(TABLE[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[(((b1 & 0x0f) << 2) | (b2 >> 6)) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(b2 & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

#[cfg(any(windows, test))]
fn decode_base64_char(b: u8) -> Result<u8, String> {
    match b {
        b'A'..=b'Z' => Ok(b - b'A'),
        b'a'..=b'z' => Ok(b - b'a' + 26),
        b'0'..=b'9' => Ok(b - b'0' + 52),
        b'+' => Ok(62),
        b'/' => Ok(63),
        _ => Err(format!("Invalid base64 character '{}'", b as char)),
    }
}

#[cfg(any(windows, test))]
fn decode_base64(input: &str) -> Result<Vec<u8>, String> {
    let filtered: Vec<u8> = input
        .bytes()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    if !filtered.len().is_multiple_of(4) {
        return Err("Invalid base64 length".to_string());
    }
    let mut out = Vec::with_capacity((filtered.len() / 4) * 3);
    let total_chunks = filtered.len() / 4;
    for (idx, chunk) in filtered.as_chunks::<4>().0.iter().enumerate() {
        let is_last = idx + 1 == total_chunks;
        if chunk[0] == b'=' || chunk[1] == b'=' {
            return Err("Invalid base64 padding".to_string());
        }
        let v0 = decode_base64_char(chunk[0])?;
        let v1 = decode_base64_char(chunk[1])?;
        out.push((v0 << 2) | (v1 >> 4));
        if chunk[2] == b'=' {
            if chunk[3] != b'=' || !is_last {
                return Err("Invalid base64 padding".to_string());
            }
            continue;
        }
        let v2 = decode_base64_char(chunk[2])?;
        out.push(((v1 & 0x0f) << 4) | (v2 >> 2));
        if chunk[3] == b'=' {
            if !is_last {
                return Err("Invalid base64 padding".to_string());
            }
            continue;
        }
        let v3 = decode_base64_char(chunk[3])?;
        out.push(((v2 & 0x03) << 6) | v3);
    }
    Ok(out)
}

#[cfg(windows)]
fn dpapi_encrypt(plaintext: &[u8]) -> Result<Vec<u8>, String> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CryptProtectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };

    let mut empty_sentinel = [0u8; 1];
    let data_in = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(plaintext.len())
            .map_err(|_| "Secret exceeds maximum DPAPI payload size".to_string())?,
        pbData: if plaintext.is_empty() {
            empty_sentinel.as_mut_ptr()
        } else {
            plaintext.as_ptr().cast_mut()
        },
    };
    let mut data_out = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };
    // SAFETY: `data_in` references `plaintext` (or `empty_sentinel` with `cbData == 0`) for the
    // duration of the call; DPAPI allocates `data_out.pbData`, which we copy out and free via
    // `LocalFree`.
    let ok = unsafe {
        CryptProtectData(
            &data_in,
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut data_out,
        )
    };
    if ok == 0 {
        return Err("Windows DPAPI CryptProtectData failed".to_string());
    }
    if data_out.pbData.is_null() {
        return Ok(Vec::new());
    }
    let len = data_out.cbData as usize;
    // SAFETY: `CryptProtectData` succeeded and returned `cbData` bytes at `pbData`.
    let out = if len > 0 {
        unsafe { std::slice::from_raw_parts(data_out.pbData, len) }.to_vec()
    } else {
        Vec::new()
    };
    // SAFETY: Buffer was allocated by `CryptProtectData` and must be freed with `LocalFree`.
    let _ = unsafe { LocalFree(data_out.pbData.cast()) };
    Ok(out)
}

#[cfg(windows)]
fn dpapi_decrypt(ciphertext: &[u8]) -> Result<Vec<u8>, String> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };

    let data_in = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(ciphertext.len())
            .map_err(|_| "Encrypted secret exceeds maximum DPAPI payload size".to_string())?,
        pbData: if ciphertext.is_empty() {
            std::ptr::null_mut()
        } else {
            ciphertext.as_ptr().cast_mut()
        },
    };
    let mut data_out = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };
    // SAFETY: `data_in` references `ciphertext` (or null with `cbData == 0`) for the duration of
    // the call; DPAPI allocates `data_out.pbData`, which we copy out and free via `LocalFree`.
    let ok = unsafe {
        CryptUnprotectData(
            &data_in,
            std::ptr::null_mut(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut data_out,
        )
    };
    if ok == 0 {
        return Err("Windows DPAPI CryptUnprotectData failed".to_string());
    }
    if data_out.pbData.is_null() {
        return Ok(Vec::new());
    }
    let len = data_out.cbData as usize;
    // SAFETY: `CryptUnprotectData` succeeded and returned `cbData` bytes at `pbData`.
    let out = if len > 0 {
        unsafe { std::slice::from_raw_parts(data_out.pbData, len) }.to_vec()
    } else {
        Vec::new()
    };
    // SAFETY: Buffer was allocated by `CryptUnprotectData` and must be freed with `LocalFree`.
    let _ = unsafe { LocalFree(data_out.pbData.cast()) };
    Ok(out)
}

#[cfg(windows)]
fn encode_dpapi_envelope(value: &str) -> Result<String, String> {
    let encrypted = dpapi_encrypt(value.as_bytes())?;
    Ok(format!(
        "{SECRET_ENVELOPE_DPAPI_PREFIX}{}",
        encode_base64(&encrypted)
    ))
}

#[cfg(windows)]
fn decode_dpapi_envelope(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim_end_matches(&['\r', '\n'][..]);
    let payload = trimmed.strip_prefix(SECRET_ENVELOPE_DPAPI_PREFIX).ok_or_else(|| {
        "Secret file is not a valid Windows DPAPI (RCSEC1) envelope; insecure legacy obfuscation is no longer supported".to_string()
    })?;
    let encrypted = decode_base64(payload)?;
    let plain_bytes = dpapi_decrypt(&encrypted)?;
    String::from_utf8(plain_bytes)
        .map_err(|e| format!("Decrypted DPAPI secret is not UTF-8: {e}"))
}

#[cfg(target_os = "macos")]
mod macos_keychain {
    use std::ffi::c_void;

    type OSStatus = i32;
    type SecKeychainRef = *const c_void;
    type SecKeychainItemRef = *mut c_void;

    const ERR_SEC_SUCCESS: OSStatus = 0;
    const ERR_SEC_DUPLICATE_ITEM: OSStatus = -25299;
    const ERR_SEC_ITEM_NOT_FOUND: OSStatus = -25300;

    #[link(name = "Security", kind = "framework")]
    extern "C" {
        fn SecKeychainFindGenericPassword(
            keychain_or_array: SecKeychainRef,
            service_name_length: u32,
            service_name: *const u8,
            account_name_length: u32,
            account_name: *const u8,
            password_length: *mut u32,
            password_data: *mut *mut c_void,
            item_ref: *mut SecKeychainItemRef,
        ) -> OSStatus;

        fn SecKeychainAddGenericPassword(
            keychain: SecKeychainRef,
            service_name_length: u32,
            service_name: *const u8,
            account_name_length: u32,
            account_name: *const u8,
            password_length: u32,
            password_data: *const c_void,
            item_ref: *mut SecKeychainItemRef,
        ) -> OSStatus;

        fn SecKeychainItemModifyAttributesAndData(
            item_ref: SecKeychainItemRef,
            attr_list: *const c_void,
            length: u32,
            data: *const c_void,
        ) -> OSStatus;

        fn SecKeychainItemDelete(item_ref: SecKeychainItemRef) -> OSStatus;

        fn SecKeychainItemFreeContent(attr_list: *mut c_void, data: *mut c_void) -> OSStatus;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFRelease(cf: *const c_void);
    }

    pub fn get(service: &str, account: &str) -> Result<Option<String>, String> {
        let svc_len = u32::try_from(service.len())
            .map_err(|_| "Keychain service name exceeds u32::MAX bytes".to_string())?;
        let acct_len = u32::try_from(account.len())
            .map_err(|_| "Keychain account name exceeds u32::MAX bytes".to_string())?;
        let mut pw_len: u32 = 0;
        let mut pw_ptr: *mut c_void = std::ptr::null_mut();

        // SAFETY: `service` and `account` byte slices remain valid for the duration of the call
        // with exact byte lengths (`svc_len`, `acct_len`). On `ERR_SEC_SUCCESS`, `pw_ptr` points
        // to `pw_len` bytes allocated by Security.framework, freed via `SecKeychainItemFreeContent`.
        let status = unsafe {
            SecKeychainFindGenericPassword(
                std::ptr::null(),
                svc_len,
                service.as_ptr(),
                acct_len,
                account.as_ptr(),
                &mut pw_len,
                &mut pw_ptr,
                std::ptr::null_mut(),
            )
        };
        if status == ERR_SEC_ITEM_NOT_FOUND {
            return Ok(None);
        }
        if status != ERR_SEC_SUCCESS {
            return Err(format!("macOS Keychain lookup failed (OSStatus {status})"));
        }
        let bytes = if pw_ptr.is_null() || pw_len == 0 {
            Vec::new()
        } else {
            // SAFETY: Security.framework guarantees `pw_ptr` holds `pw_len` readable bytes.
            unsafe { std::slice::from_raw_parts(pw_ptr.cast::<u8>(), pw_len as usize) }.to_vec()
        };
        if !pw_ptr.is_null() {
            // SAFETY: `pw_ptr` was allocated by `SecKeychainFindGenericPassword`.
            let _ = unsafe { SecKeychainItemFreeContent(std::ptr::null_mut(), pw_ptr) };
        }
        String::from_utf8(bytes)
            .map(Some)
            .map_err(|e| format!("macOS Keychain secret is not valid UTF-8: {e}"))
    }

    pub fn set(service: &str, account: &str, value: &str) -> Result<(), String> {
        let svc_len = u32::try_from(service.len())
            .map_err(|_| "Keychain service name exceeds u32::MAX bytes".to_string())?;
        let acct_len = u32::try_from(account.len())
            .map_err(|_| "Keychain account name exceeds u32::MAX bytes".to_string())?;
        let val_len = u32::try_from(value.len())
            .map_err(|_| "Secret value exceeds u32::MAX bytes".to_string())?;

        // SAFETY: All slices and lengths point to valid immutable UTF-8 buffers for this call.
        // Secret bytes are passed directly in-process (never via subprocess argv).
        let status = unsafe {
            SecKeychainAddGenericPassword(
                std::ptr::null(),
                svc_len,
                service.as_ptr(),
                acct_len,
                account.as_ptr(),
                val_len,
                value.as_ptr().cast::<c_void>(),
                std::ptr::null_mut(),
            )
        };
        if status == ERR_SEC_SUCCESS {
            return Ok(());
        }
        if status != ERR_SEC_DUPLICATE_ITEM {
            return Err(format!("macOS Keychain store failed (OSStatus {status})"));
        }

        let mut item_ref: SecKeychainItemRef = std::ptr::null_mut();
        // SAFETY: Passing null for password outputs fetches only the existing `item_ref`,
        // which we always release with `CFRelease` when non-null.
        let find_status = unsafe {
            SecKeychainFindGenericPassword(
                std::ptr::null(),
                svc_len,
                service.as_ptr(),
                acct_len,
                account.as_ptr(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut item_ref,
            )
        };
        if find_status != ERR_SEC_SUCCESS || item_ref.is_null() {
            return Err(format!(
                "macOS Keychain locate-for-update failed (OSStatus {find_status})"
            ));
        }
        // SAFETY: `item_ref` is a valid retained `SecKeychainItemRef` and `value` is valid for `val_len` bytes.
        let mod_status = unsafe {
            SecKeychainItemModifyAttributesAndData(
                item_ref,
                std::ptr::null(),
                val_len,
                value.as_ptr().cast::<c_void>(),
            )
        };
        // SAFETY: Balance the retain acquired from `SecKeychainFindGenericPassword`.
        unsafe { CFRelease(item_ref.cast()) };
        if mod_status == ERR_SEC_SUCCESS {
            Ok(())
        } else {
            Err(format!(
                "macOS Keychain update failed (OSStatus {mod_status})"
            ))
        }
    }

    pub fn delete(service: &str, account: &str) -> Result<(), String> {
        let svc_len = u32::try_from(service.len())
            .map_err(|_| "Keychain service name exceeds u32::MAX bytes".to_string())?;
        let acct_len = u32::try_from(account.len())
            .map_err(|_| "Keychain account name exceeds u32::MAX bytes".to_string())?;
        let mut item_ref: SecKeychainItemRef = std::ptr::null_mut();

        // SAFETY: Passing null for password outputs fetches only `item_ref`, released below.
        let find_status = unsafe {
            SecKeychainFindGenericPassword(
                std::ptr::null(),
                svc_len,
                service.as_ptr(),
                acct_len,
                account.as_ptr(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut item_ref,
            )
        };
        if find_status == ERR_SEC_ITEM_NOT_FOUND {
            return Ok(());
        }
        if find_status != ERR_SEC_SUCCESS || item_ref.is_null() {
            return Err(format!(
                "macOS Keychain locate-for-delete failed (OSStatus {find_status})"
            ));
        }
        // SAFETY: `item_ref` is valid; deleted then released.
        let del_status = unsafe { SecKeychainItemDelete(item_ref) };
        // SAFETY: Balance the retain acquired from `SecKeychainFindGenericPassword`.
        unsafe { CFRelease(item_ref.cast()) };
        if del_status == ERR_SEC_SUCCESS || del_status == ERR_SEC_ITEM_NOT_FOUND {
            Ok(())
        } else {
            Err(format!(
                "macOS Keychain delete failed (OSStatus {del_status})"
            ))
        }
    }
}

#[cfg(target_os = "linux")]
mod linux_keyring {
    use std::io::Write;
    use std::process::{Command, Stdio};

    const NO_KEYRING_MSG: &str = "No Linux OS keyring daemon available (tried org.freedesktop.secrets via secret-tool and KDE KWallet via kwallet-query); insecure XOR file fallback has been removed";

    enum ProbeOutcome<T> {
        Ok(T),
        Unavailable(String),
        Failed(String),
    }

    fn has_session_dbus() -> bool {
        std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_some_and(|v| !v.is_empty())
    }

    fn secret_tool_get(service: &str, account: &str) -> ProbeOutcome<Option<String>> {
        let out = match Command::new("secret-tool")
            .args(["lookup", "service", service, "account", account])
            .output()
        {
            Ok(o) => o,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return ProbeOutcome::Unavailable("secret-tool not found".to_string());
            }
            Err(e) => return ProbeOutcome::Unavailable(format!("secret-tool spawn error: {e}")),
        };
        if out.status.success() {
            match String::from_utf8(out.stdout) {
                Ok(s) => ProbeOutcome::Ok(Some(s)),
                Err(e) => ProbeOutcome::Failed(format!("Secret Service returned non-UTF-8: {e}")),
            }
        } else {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            // `secret-tool lookup` exits with code 1 and empty stderr when the entry does not exist.
            if stderr.is_empty() && out.status.code() == Some(1) {
                ProbeOutcome::Ok(None)
            } else {
                ProbeOutcome::Unavailable(format!("secret-tool lookup error: {stderr}"))
            }
        }
    }

    fn secret_tool_set(service: &str, account: &str, value: &str) -> ProbeOutcome<()> {
        // Secret value is piped strictly over stdin — NEVER passed on argv.
        let mut child = match Command::new("secret-tool")
            .args([
                "store",
                "--label",
                &format!("{service}: {account}"),
                "service",
                service,
                "account",
                account,
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
        {
            Ok(c) => c,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return ProbeOutcome::Unavailable("secret-tool not found".to_string());
            }
            Err(e) => return ProbeOutcome::Unavailable(format!("secret-tool spawn error: {e}")),
        };
        if let Some(mut stdin) = child.stdin.take() {
            if let Err(e) = stdin.write_all(value.as_bytes()) {
                let _ = child.wait();
                return ProbeOutcome::Failed(format!("secret-tool stdin write failed: {e}"));
            }
        }
        match child.wait_with_output() {
            Ok(out) if out.status.success() => ProbeOutcome::Ok(()),
            Ok(out) => ProbeOutcome::Unavailable(format!(
                "secret-tool store error: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            )),
            Err(e) => ProbeOutcome::Failed(format!("secret-tool wait error: {e}")),
        }
    }

    fn secret_tool_delete(service: &str, account: &str) -> ProbeOutcome<()> {
        match Command::new("secret-tool")
            .args(["clear", "service", service, "account", account])
            .output()
        {
            Ok(out) if out.status.success() => ProbeOutcome::Ok(()),
            Ok(out) => {
                let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
                if stderr.is_empty() && out.status.code() == Some(1) {
                    ProbeOutcome::Ok(())
                } else {
                    ProbeOutcome::Unavailable(format!("secret-tool clear error: {stderr}"))
                }
            }
            Err(e) => ProbeOutcome::Unavailable(format!("secret-tool spawn error: {e}")),
        }
    }

    fn kwallet_get(service: &str, account: &str) -> ProbeOutcome<Option<String>> {
        let out = match Command::new("kwallet-query")
            .args(["-f", service, "-r", account, "kdewallet"])
            .output()
        {
            Ok(o) => o,
            Err(e) => return ProbeOutcome::Unavailable(format!("kwallet-query error: {e}")),
        };
        if out.status.success() {
            let text = String::from_utf8_lossy(&out.stdout);
            let stripped = text.strip_suffix('\n').unwrap_or(&text);
            ProbeOutcome::Ok(Some(stripped.to_string()))
        } else {
            let stderr = String::from_utf8_lossy(&out.stderr).to_ascii_lowercase();
            if stderr.contains("failed to read entry") || stderr.contains("does not exist") {
                ProbeOutcome::Ok(None)
            } else {
                ProbeOutcome::Unavailable(format!("kwallet-query lookup failed: {stderr}"))
            }
        }
    }

    fn kwallet_set(service: &str, account: &str, value: &str) -> ProbeOutcome<()> {
        // `kwallet-query -w` reads the secret strictly from stdin — NEVER argv.
        let mut child = match Command::new("kwallet-query")
            .args(["-f", service, "-w", account, "kdewallet"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
        {
            Ok(c) => c,
            Err(e) => return ProbeOutcome::Unavailable(format!("kwallet-query error: {e}")),
        };
        if let Some(mut stdin) = child.stdin.take() {
            if let Err(e) = stdin.write_all(value.as_bytes()) {
                let _ = child.wait();
                return ProbeOutcome::Failed(format!("kwallet-query stdin write failed: {e}"));
            }
        }
        match child.wait_with_output() {
            Ok(out) if out.status.success() => ProbeOutcome::Ok(()),
            Ok(out) => ProbeOutcome::Unavailable(format!(
                "kwallet-query store failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            )),
            Err(e) => ProbeOutcome::Failed(format!("kwallet-query wait failed: {e}")),
        }
    }

    fn quote_gvariant_string(raw: &str) -> Result<String, String> {
        if raw.contains('\0') {
            return Err("D-Bus string argument contains NUL byte".to_string());
        }
        let mut out = String::with_capacity(raw.len() + 2);
        out.push('\'');
        for ch in raw.chars() {
            match ch {
                '\\' => out.push_str("\\\\"),
                '\'' => out.push_str("\\'"),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\t' => out.push_str("\\t"),
                c if (c as u32) < 0x20 || c == '\x7f' => {
                    out.push_str(&format!("\\u{:04x}", c as u32));
                }
                c => out.push(c),
            }
        }
        out.push('\'');
        Ok(out)
    }

    fn kwallet_delete_dbus(service: &str, account: &str) -> ProbeOutcome<()> {
        // Only folder/key identifiers are passed — NO secret values appear on argv.
        let q_wallet = "'kdewallet'";
        let q_service = match quote_gvariant_string(service) {
            Ok(v) => v,
            Err(e) => return ProbeOutcome::Failed(e),
        };
        let q_account = match quote_gvariant_string(account) {
            Ok(v) => v,
            Err(e) => return ProbeOutcome::Failed(e),
        };
        for (bus, path) in [
            ("org.kde.kwalletd6", "/modules/kwalletd6"),
            ("org.kde.kwalletd5", "/modules/kwalletd5"),
        ] {
            let open = Command::new("gdbus")
                .args([
                    "call",
                    "--session",
                    "--dest",
                    bus,
                    "--object-path",
                    path,
                    "--method",
                    "org.kde.KWallet.open",
                    q_wallet,
                    "0",
                    &q_service,
                ])
                .output();
            let Ok(open_out) = open else {
                continue;
            };
            if !open_out.status.success() {
                continue;
            }
            let stdout = String::from_utf8_lossy(&open_out.stdout);
            let digits: String = stdout
                .chars()
                .skip_while(|c| !c.is_ascii_digit() && *c != '-')
                .take_while(|c| c.is_ascii_digit() || *c == '-')
                .collect();
            let Ok(handle) = digits.parse::<i32>() else {
                continue;
            };
            if handle < 0 {
                continue;
            }
            let rm = Command::new("gdbus")
                .args([
                    "call",
                    "--session",
                    "--dest",
                    bus,
                    "--object-path",
                    path,
                    "--method",
                    "org.kde.KWallet.removeEntry",
                    &handle.to_string(),
                    &q_service,
                    &q_account,
                    &q_service,
                ])
                .output();
            if let Ok(rm_out) = rm {
                if rm_out.status.success() {
                    return ProbeOutcome::Ok(());
                }
            }
        }
        ProbeOutcome::Unavailable("KWallet D-Bus service unavailable".to_string())
    }

    pub fn get(service: &str, account: &str) -> Result<Option<String>, String> {
        if !has_session_dbus() {
            return Err(format!("{NO_KEYRING_MSG} (DBUS_SESSION_BUS_ADDRESS unset)"));
        }
        match secret_tool_get(service, account) {
            ProbeOutcome::Ok(v) => return Ok(v),
            ProbeOutcome::Failed(e) => return Err(e),
            ProbeOutcome::Unavailable(r1) => match kwallet_get(service, account) {
                ProbeOutcome::Ok(v) => Ok(v),
                ProbeOutcome::Failed(e) => Err(e),
                ProbeOutcome::Unavailable(r2) => Err(format!("{NO_KEYRING_MSG} ({r1}; {r2})")),
            },
        }
    }

    pub fn set(service: &str, account: &str, value: &str) -> Result<(), String> {
        if !has_session_dbus() {
            return Err(format!("{NO_KEYRING_MSG} (DBUS_SESSION_BUS_ADDRESS unset)"));
        }
        match secret_tool_set(service, account, value) {
            ProbeOutcome::Ok(()) => return Ok(()),
            ProbeOutcome::Failed(e) => return Err(e),
            ProbeOutcome::Unavailable(r1) => match kwallet_set(service, account, value) {
                ProbeOutcome::Ok(()) => Ok(()),
                ProbeOutcome::Failed(e) => Err(e),
                ProbeOutcome::Unavailable(r2) => Err(format!("{NO_KEYRING_MSG} ({r1}; {r2})")),
            },
        }
    }

    pub fn delete(service: &str, account: &str) -> Result<(), String> {
        if !has_session_dbus() {
            return Err(format!("{NO_KEYRING_MSG} (DBUS_SESSION_BUS_ADDRESS unset)"));
        }
        match secret_tool_delete(service, account) {
            ProbeOutcome::Ok(()) => return Ok(()),
            ProbeOutcome::Failed(e) => return Err(e),
            ProbeOutcome::Unavailable(r1) => match kwallet_delete_dbus(service, account) {
                ProbeOutcome::Ok(()) => Ok(()),
                ProbeOutcome::Failed(e) => Err(e),
                ProbeOutcome::Unavailable(r2) => Err(format!("{NO_KEYRING_MSG} ({r1}; {r2})")),
            },
        }
    }
}

/// Hardened OS secret storage backend:
/// - **Windows**: User-scoped DPAPI (`CryptProtectData` / `CryptUnprotectData`, envelope `RCSEC1:`)
///   stored under `secrets_dir/<sha256(account)>.sec` with atomic writes.
/// - **macOS**: Native `Security.framework` Keychain C API (`SecKeychain*GenericPassword`) with
///   zero subprocess spawning and zero `argv` secret exposure.
/// - **Linux**: Native freedesktop Secret Service (`org.freedesktop.secrets`) and KDE KWallet
///   (`org.kde.kwalletd6` / `kwalletd5`) passing secret payloads strictly over `stdin` pipes.
///
/// There is **no** insecure XOR obfuscation fallback. If no native OS keyring daemon is reachable
/// on Unix, operations return an explicit `Err(...)`. For headless execution or unit tests, use
/// [`InMemorySecretStorageBackend`] / [`MemorySecretBackend`] explicitly.
#[derive(Clone)]
pub struct OsKeyringSecretStorageBackend {
    service_name: String,
    secrets_dir: PathBuf,
    use_native_keyring: bool,
    cache: Arc<RwLock<std::collections::BTreeMap<String, String>>>,
}

impl fmt::Debug for OsKeyringSecretStorageBackend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OsKeyringSecretStorageBackend")
            .field("service_name", &self.service_name)
            .field("secrets_dir", &self.secrets_dir)
            .field("use_native_keyring", &self.use_native_keyring)
            .field("cached_count", &self.cache.read().len())
            .finish()
    }
}

impl OsKeyringSecretStorageBackend {
    pub fn new(service_name: impl Into<String>, secrets_dir: impl AsRef<Path>) -> Self {
        Self {
            service_name: service_name.into(),
            secrets_dir: strip_windows_verbatim_prefix(secrets_dir.as_ref().to_path_buf()),
            use_native_keyring: true,
            cache: Arc::new(RwLock::new(std::collections::BTreeMap::new())),
        }
    }

    /// Create a Windows DPAPI file-vault secret store without querying external Unix keyring
    /// helpers. On Unix platforms, calling `get_secret` / `set_secret` / `delete_secret` on a
    /// `file_backed_only` instance returns an explicit error because insecure XOR obfuscation has
    /// been removed.
    pub fn file_backed_only(service_name: impl Into<String>, secrets_dir: impl AsRef<Path>) -> Self {
        Self {
            service_name: service_name.into(),
            secrets_dir: strip_windows_verbatim_prefix(secrets_dir.as_ref().to_path_buf()),
            use_native_keyring: false,
            cache: Arc::new(RwLock::new(std::collections::BTreeMap::new())),
        }
    }

    pub fn service_name(&self) -> &str {
        &self.service_name
    }

    pub fn secrets_dir(&self) -> &Path {
        &self.secrets_dir
    }

    /// SHA-256 hashed path for `account` inside `secrets_dir` (used by Windows DPAPI storage).
    pub fn secret_file_path(&self, account: &str) -> PathBuf {
        self.secrets_dir.join(encode_secret_filename(account))
    }

    #[cfg(windows)]
    fn write_dpapi_file_atomic(&self, path: &Path, value: &str) -> Result<(), String> {
        use std::io::Write;
        let encoded = encode_dpapi_envelope(value)?;
        std::fs::create_dir_all(&self.secrets_dir).map_err(|e| e.to_string())?;
        let tmp_name = format!(
            ".{}.tmp.{}",
            path.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("secret"),
            std::process::id()
        );
        let tmp = self.secrets_dir.join(tmp_name);
        {
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .open(&tmp)
                .map_err(|e| format!("Failed to create temp secret file: {e}"))?;
            f.write_all(encoded.as_bytes())
                .map_err(|e| format!("Failed to write temp secret file: {e}"))?;
            f.sync_all()
                .map_err(|e| format!("Failed to sync temp secret file: {e}"))?;
        }
        match std::fs::rename(&tmp, path) {
            Ok(()) => Ok(()),
            Err(err) => {
                if path.exists() {
                    let _ = std::fs::remove_file(path);
                    if std::fs::rename(&tmp, path).is_ok() {
                        return Ok(());
                    }
                }
                let _ = std::fs::remove_file(&tmp);
                Err(format!("Failed to install secret file: {err}"))
            }
        }
    }
}

impl SecretStorageBackend for OsKeyringSecretStorageBackend {
    fn get_secret(&self, account: &str) -> Result<Option<String>, String> {
        validate_secret_account(account)?;
        if let Some(val) = self.cache.read().get(account) {
            return Ok(Some(val.clone()));
        }

        #[cfg(windows)]
        {
            let _ = self.use_native_keyring;
            let hashed_path = self.secret_file_path(account);
            match std::fs::read_to_string(&hashed_path) {
                Ok(raw) => {
                    let val = decode_dpapi_envelope(&raw)?;
                    self.cache.write().insert(account.to_string(), val.clone());
                    return Ok(Some(val));
                }
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => {
                    return Err(format!(
                        "Failed to read secret file '{}': {err}",
                        hashed_path.display()
                    ));
                }
            }
            // Transparent one-way migration from legacy hex-encoded DPAPI/plaintext filenames to
            // SHA-256 hashed DPAPI filenames (insecure RCSEC0 envelopes are explicitly rejected).
            let legacy_path = self.secrets_dir.join(legacy_hex_secret_filename(account));
            match std::fs::read_to_string(&legacy_path) {
                Ok(raw) => {
                    let trimmed = raw.trim_end_matches(&['\r', '\n'][..]);
                    if trimmed.starts_with("RCSEC0:") {
                        return Err("Refusing to read deprecated insecure RCSEC0 secret envelope; please re-authenticate".to_string());
                    }
                    let plain = if trimmed.starts_with(SECRET_ENVELOPE_DPAPI_PREFIX) {
                        decode_dpapi_envelope(&raw)?
                    } else {
                        raw
                    };
                    self.write_dpapi_file_atomic(&hashed_path, &plain)?;
                    let _ = std::fs::remove_file(&legacy_path);
                    self.cache
                        .write()
                        .insert(account.to_string(), plain.clone());
                    Ok(Some(plain))
                }
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(err) => Err(format!(
                    "Failed to read legacy secret file '{}': {err}",
                    legacy_path.display()
                )),
            }
        }

        #[cfg(target_os = "macos")]
        {
            if !self.use_native_keyring {
                return Err("macOS Keychain backend is disabled; insecure file-based secret fallback has been removed".to_string());
            }
            let val = macos_keychain::get(&self.service_name, account)?;
            if let Some(ref s) = val {
                self.cache.write().insert(account.to_string(), s.clone());
            }
            Ok(val)
        }

        #[cfg(target_os = "linux")]
        {
            if !self.use_native_keyring {
                return Err("Linux OS keyring backend is disabled; insecure file-based secret fallback has been removed".to_string());
            }
            let val = linux_keyring::get(&self.service_name, account)?;
            if let Some(ref s) = val {
                self.cache.write().insert(account.to_string(), s.clone());
            }
            Ok(val)
        }

        #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
        {
            let _ = self.use_native_keyring;
            Err("No native OS keyring backend is available on this platform; insecure file fallback has been removed".to_string())
        }
    }

    fn set_secret(&self, account: &str, value: &str) -> Result<(), String> {
        validate_secret_account(account)?;

        #[cfg(windows)]
        {
            let _ = self.use_native_keyring;
            let path = self.secret_file_path(account);
            self.write_dpapi_file_atomic(&path, value)?;
            // Clean up any stale legacy hex-encoded file for the same account.
            let legacy = self.secrets_dir.join(legacy_hex_secret_filename(account));
            if legacy.exists() {
                let _ = std::fs::remove_file(&legacy);
            }
        }

        #[cfg(target_os = "macos")]
        {
            if !self.use_native_keyring {
                return Err("macOS Keychain backend is disabled; insecure file-based secret fallback has been removed".to_string());
            }
            macos_keychain::set(&self.service_name, account, value)?;
        }

        #[cfg(target_os = "linux")]
        {
            if !self.use_native_keyring {
                return Err("Linux OS keyring backend is disabled; insecure file-based secret fallback has been removed".to_string());
            }
            linux_keyring::set(&self.service_name, account, value)?;
        }

        #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
        {
            let _ = (self.use_native_keyring, value);
            return Err("No native OS keyring backend is available on this platform; insecure file fallback has been removed".to_string());
        }

        // Only update the in-memory cache AFTER the persistent backend succeeded.
        self.cache
            .write()
            .insert(account.to_string(), value.to_string());
        Ok(())
    }

    fn delete_secret(&self, account: &str) -> Result<(), String> {
        validate_secret_account(account)?;

        #[cfg(windows)]
        {
            let _ = self.use_native_keyring;
            let path = self.secret_file_path(account);
            if path.exists() {
                std::fs::remove_file(&path).map_err(|e| e.to_string())?;
            }
            let legacy = self.secrets_dir.join(legacy_hex_secret_filename(account));
            if legacy.exists() {
                let _ = std::fs::remove_file(&legacy);
            }
        }

        #[cfg(target_os = "macos")]
        {
            if !self.use_native_keyring {
                return Err("macOS Keychain backend is disabled; insecure file-based secret fallback has been removed".to_string());
            }
            macos_keychain::delete(&self.service_name, account)?;
        }

        #[cfg(target_os = "linux")]
        {
            if !self.use_native_keyring {
                return Err("Linux OS keyring backend is disabled; insecure file-based secret fallback has been removed".to_string());
            }
            linux_keyring::delete(&self.service_name, account)?;
        }

        #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
        {
            let _ = self.use_native_keyring;
            return Err("No native OS keyring backend is available on this platform; insecure file fallback has been removed".to_string());
        }

        self.cache.write().remove(account);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn test_app_paths_resolution_and_overrides() {
        let defaults = AppPaths::resolve_with_portable(None, None, None);
        assert!(defaults.settings_file.ends_with("settings.json"));
        assert!(defaults.keybindings_file.ends_with("keybindings.json"));
        assert!(defaults.extensions_dir.ends_with("extensions"));
        assert!(defaults.state_db_file.ends_with("state.db"));
        assert_eq!(
            defaults.settings_file.parent(),
            Some(defaults.user_data_dir.as_path())
        );

        let custom_data = PathBuf::from("/tmp/custom-rustcode-data");
        let custom_ext = PathBuf::from("/tmp/custom-rustcode-exts");
        let overridden = AppPaths::resolve(Some(&custom_data), Some(&custom_ext));
        assert_eq!(overridden.user_data_dir, custom_data);
        assert_eq!(overridden.settings_file, custom_data.join("settings.json"));
        assert_eq!(
            overridden.keybindings_file,
            custom_data.join("keybindings.json")
        );
        assert_eq!(overridden.state_db_file, custom_data.join("state.db"));
        assert_eq!(overridden.extensions_dir, custom_ext);

        let ws = AppPaths::workspace_paths(Path::new("/projects/demo"));
        assert_eq!(ws.vscode_dir, PathBuf::from("/projects/demo/.vscode"));
        assert_eq!(
            ws.settings_file,
            PathBuf::from("/projects/demo/.vscode/settings.json")
        );
        assert_eq!(
            ws.extensions_dir,
            PathBuf::from("/projects/demo/.vscode/extensions")
        );
        assert_eq!(
            ws.launch_file,
            PathBuf::from("/projects/demo/.vscode/launch.json")
        );
    }

    #[test]
    fn test_portable_mode_detection_env_sibling_and_macos_bundle() {
        let tmp = tempdir().unwrap();

        // 1. Sibling `data/` next to `<root>/bin/rustcode`.
        let install = tmp.path().join("install");
        let exe = install.join("bin").join("rustcode");
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::write(&exe, b"").unwrap();
        assert!(detect_portable_mode_for(Some(&exe), None, "linux").is_none());
        let data_dir = install.join("data");
        std::fs::create_dir_all(&data_dir).unwrap();
        let detected = detect_portable_mode_for(Some(&exe), None, "linux").unwrap();
        assert_eq!(detected.root, data_dir);
        assert_eq!(detected.user_data_dir, data_dir.join("user-data"));
        assert_eq!(detected.extensions_dir, data_dir.join("extensions"));
        assert_eq!(detected.tmp_dir, data_dir.join("tmp"));
        detected.ensure_dirs().unwrap();
        assert!(detected.tmp_dir.is_dir());

        let app_paths = AppPaths::resolve_with_portable(None, None, Some(&detected));
        assert_eq!(app_paths.user_data_dir, detected.user_data_dir);
        assert_eq!(app_paths.extensions_dir, detected.extensions_dir);

        // 2. Explicit `RUSTCODE_PORTABLE` overrides sibling `data/`.
        let env_root = tmp.path().join("env-portable");
        std::fs::create_dir_all(&env_root).unwrap();
        let env_detected =
            detect_portable_mode_for(Some(&exe), Some(&env_root), "windows").unwrap();
        assert_eq!(env_detected.root, env_root);

        // Regular file cannot be a portable root.
        let bad_file = tmp.path().join("not-a-dir");
        std::fs::write(&bad_file, b"x").unwrap();
        assert!(PortablePaths::from_root(bad_file).is_err());

        // 3. macOS `.app` bundle uses sibling `rustcode-portable-data`.
        let apps = tmp.path().join("Applications");
        let mac_exe = apps
            .join("RustCode.app")
            .join("Contents")
            .join("MacOS")
            .join("rustcode");
        std::fs::create_dir_all(mac_exe.parent().unwrap()).unwrap();
        std::fs::write(&mac_exe, b"").unwrap();
        let mac_data = apps.join("rustcode-portable-data");
        std::fs::create_dir_all(&mac_data).unwrap();
        let mac_detected = detect_portable_mode_for(Some(&mac_exe), None, "macos").unwrap();
        assert_eq!(mac_detected.root, mac_data);
    }

    #[test]
    fn test_rustcode_protocol_uri_parsing_and_security() {
        assert!(is_rustcode_protocol_uri("rustcode://file/tmp/a.rs"));
        assert!(is_rustcode_protocol_uri("RUSTCODE-INSIDERS://vscode.git/clone"));
        assert!(!is_rustcode_protocol_uri("https://example.com"));
        assert!(!is_rustcode_protocol_uri("rustcode-evil://file/tmp/a.rs"));

        // File URI with line and col (Unix).
        assert_eq!(
            parse_rustcode_uri("rustcode://file/home/alice/my%20app/main.rs:42:7?windowId=_blank")
                .unwrap(),
            ProtocolAction::OpenFile {
                scheme: ProtocolScheme::Stable,
                path: PathBuf::from("/home/alice/my app/main.rs"),
                line: Some(42),
                column: Some(7),
                query: vec![("windowId".to_string(), "_blank".to_string())],
            }
        );

        // Windows drive file URI.
        assert_eq!(
            parse_rustcode_uri("rustcode://file/C%3A/dev/lib.rs:10:2").unwrap(),
            ProtocolAction::OpenFile {
                scheme: ProtocolScheme::Stable,
                path: PathBuf::from("C:/dev/lib.rs"),
                line: Some(10),
                column: Some(2),
                query: Vec::new(),
            }
        );

        // Extension URI (`vscode.git/clone`).
        let ext = parse_rustcode_uri(
            "rustcode-insiders://VSCode.Git/clone?url=https%3A%2F%2Fgithub.com%2Fa%2Fb.git#main",
        )
        .unwrap();
        assert_eq!(
            ext,
            ProtocolAction::ExtensionUri {
                scheme: ProtocolScheme::Insiders,
                extension_id: "vscode.git".to_string(),
                path: "/clone".to_string(),
                query: vec![("url".to_string(), "https://github.com/a/b.git".to_string())],
                fragment: Some("main".to_string()),
                raw_uri: "rustcode-insiders://VSCode.Git/clone?url=https%3A%2F%2Fgithub.com%2Fa%2Fb.git#main"
                    .to_string(),
            }
        );

        // Settings URI.
        assert_eq!(
            parse_rustcode_uri("rustcode://settings/editor.fontSize").unwrap(),
            ProtocolAction::OpenSettings {
                scheme: ProtocolScheme::Stable,
                setting_key: Some("editor.fontSize".to_string()),
            }
        );

        // Security rejections: traversal (raw & encoded), UNC share, bad scheme, NUL/control, bad ext ID.
        assert!(matches!(
            parse_rustcode_uri("rustcode://file/home/alice/../../etc/passwd"),
            Err(ProtocolUriError::PathTraversal(_))
        ));
        assert!(matches!(
            parse_rustcode_uri("rustcode://file/home/%2e%2e/secret"),
            Err(ProtocolUriError::PathTraversal(_))
        ));
        assert!(matches!(
            parse_rustcode_uri("rustcode://file//evil-host/share/file.rs"),
            Err(ProtocolUriError::PathTraversal(_))
        ));
        assert!(matches!(
            parse_rustcode_uri("javascript://alert(1)"),
            Err(ProtocolUriError::InvalidScheme(_))
        ));
        assert!(matches!(
            parse_rustcode_uri("rustcode://file/tmp/a%00b.rs"),
            Err(ProtocolUriError::ControlCharacters)
        ));
        assert!(matches!(
            parse_rustcode_uri("rustcode://notanext/open"),
            Err(ProtocolUriError::InvalidExtensionId(_))
        ));

        struct Recorder(Vec<ProtocolAction>);
        impl ProtocolUriDispatcher for Recorder {
            fn dispatch(&mut self, action: ProtocolAction) -> Result<(), String> {
                self.0.push(action);
                Ok(())
            }
        }
        let mut rec = Recorder(Vec::new());
        dispatch_rustcode_uri("rustcode://settings/files.autoSave", &mut rec).unwrap();
        assert_eq!(rec.0.len(), 1);
    }

    #[test]
    fn test_macos_path_source_resolution_and_osascript_quoting() {
        let tmp = tempdir().unwrap();
        let app = tmp.path().join("RustCode.app");
        let launcher = app
            .join("Contents")
            .join("Resources")
            .join("app")
            .join("bin")
            .join("rustcode");
        std::fs::create_dir_all(launcher.parent().unwrap()).unwrap();
        std::fs::write(&launcher, "#!/bin/sh\n").unwrap();

        assert_eq!(resolve_macos_cli_source(&app).unwrap(), launcher);
        // Also resolves when passed the inner MacOS binary path.
        let inner = app.join("Contents").join("MacOS").join("rustcode");
        assert_eq!(resolve_macos_cli_source(&inner).unwrap(), launcher);

        // Escapes single quotes and double quotes safely for osascript.
        let tricky = Path::new("/Applications/Bob's \"RustCode\".app/Contents/Resources/bin/rustcode");
        let script =
            build_osascript_install_command(tricky, Path::new("/usr/local/bin/rustcode")).unwrap();
        assert!(script.contains("with administrator privileges"));
        assert!(script.contains("ln -sfn"));
        assert!(script.contains("\\\"RustCode\\\""));

        // Rejects newline injection in paths.
        assert!(build_osascript_install_command(
            Path::new("/tmp/bad\nrm -rf /"),
            Path::new("/usr/local/bin/rustcode")
        )
        .is_err());

        // Refuses to overwrite a non-symlink regular file.
        let occupied = tmp.path().join("bin").join("rustcode");
        std::fs::create_dir_all(occupied.parent().unwrap()).unwrap();
        std::fs::write(&occupied, "existing binary").unwrap();
        let cfg = MacOsPathInstallConfig::new(app.clone())
            .with_target_link(occupied.clone())
            .with_privilege_escalation(false);
        assert_eq!(
            check_macos_path_status(&cfg),
            MacOsPathStatus::OccupiedNonSymlink {
                link: occupied.clone()
            }
        );
        assert!(install_macos_cli_in_path(&cfg).is_err());
        assert!(uninstall_macos_cli_from_path(&cfg).is_err());
    }

    #[test]
    fn test_sha256_known_vectors_and_hashed_secret_filename() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let name = encode_secret_filename("github.copilot/token:user/../../../escape");
        assert_eq!(name.len(), 64 + 4);
        assert!(name.ends_with(".sec"));
        assert!(!name.contains("github"));
        assert!(!name.contains(".."));
        assert!(!name.contains('/'));
        assert!(!name.contains(':'));
    }

    #[test]
    fn test_in_memory_clipboard_backend() {
        let cb = InMemoryClipboardBackend::new();
        assert_eq!(cb.read_text().unwrap(), "");
        cb.write_text("hello rustcode").unwrap();
        assert_eq!(cb.read_text().unwrap(), "hello rustcode");

        let seeded = InMemoryClipboardBackend::with_initial("seed");
        assert_eq!(seeded.read_text().unwrap(), "seed");
    }

    #[test]
    fn test_mock_file_dialog_backend_queue_and_callbacks() {
        let dialog = MockFileDialogBackend::new();
        dialog.push_open_file(Some(PathBuf::from("/ws/main.rs")));
        dialog.push_open_file(None);
        dialog.push_open_folder(Some(PathBuf::from("/ws")));
        dialog.set_save_file_callback(|opts| {
            opts.default_file_name
                .as_ref()
                .map(|name| PathBuf::from("/saved").join(name))
        });

        let open_opts = FileDialogOptions {
            title: Some("Open File".to_string()),
            ..Default::default()
        };
        assert_eq!(
            dialog.pick_open_file(&open_opts),
            Some(PathBuf::from("/ws/main.rs"))
        );
        assert_eq!(dialog.pick_open_file(&open_opts), None);
        assert_eq!(
            dialog.pick_open_folder(&FileDialogOptions::default()),
            Some(PathBuf::from("/ws"))
        );
        assert_eq!(
            dialog.pick_save_file(&FileDialogOptions {
                default_file_name: Some("notes.md".to_string()),
                ..Default::default()
            }),
            Some(PathBuf::from("/saved/notes.md"))
        );

        let reqs = dialog.recorded_requests();
        assert_eq!(reqs.len(), 4);
        assert_eq!(reqs[0].kind, FileDialogRequestKind::OpenFile);
        assert_eq!(reqs[2].kind, FileDialogRequestKind::OpenFolder);
        assert_eq!(reqs[3].kind, FileDialogRequestKind::SaveFile);
    }

    #[test]
    fn test_memory_and_os_secret_storage_backends() {
        let tmp = tempdir().unwrap();
        let app_paths = AppPaths::for_user_data_dir(tmp.path());
        assert!(app_paths.profiles_dir().ends_with("profiles"));
        assert!(app_paths.secrets_dir().ends_with("secrets"));
        let ws = AppPaths::workspace_paths(Path::new("/demo"));
        assert!(ws.extensions_recommendations_file().ends_with("extensions.json"));

        let mem = MemorySecretBackend::new();
        assert!(mem.get_secret("ext:token").unwrap().is_none());
        mem.set_secret("ext:token", "secret-123").unwrap();
        assert_eq!(
            mem.get_secret("ext:token").unwrap().as_deref(),
            Some("secret-123")
        );
        assert!(!format!("{mem:?}").contains("secret-123"));
        assert_eq!(mem.len(), 1);
        mem.delete_secret("ext:token").unwrap();
        assert!(mem.get_secret("ext:token").unwrap().is_none());
        assert!(mem.set_secret("", "bad").is_err());
        assert!(mem.set_secret("bad\0key", "bad").is_err());
        assert_eq!(
            decode_base64(&encode_base64(b"hello-world")).unwrap(),
            b"hello-world"
        );
        assert!(decode_base64("not!valid").is_err());

        let os_vault =
            OsKeyringSecretStorageBackend::file_backed_only("rustcode", app_paths.secrets_dir());
        let traversal_account = "github.copilot/token:user/../../../escape";

        #[cfg(windows)]
        {
            os_vault.set_secret(traversal_account, "tok_xyz").unwrap();
            let secret_file = app_paths
                .secrets_dir()
                .join(encode_secret_filename(traversal_account));
            assert!(secret_file.is_file());
            let on_disk = std::fs::read_to_string(&secret_file).unwrap();
            assert!(!on_disk.contains("tok_xyz"));
            assert!(on_disk.starts_with(SECRET_ENVELOPE_DPAPI_PREFIX));
            assert!(!format!("{os_vault:?}").contains("tok_xyz"));

            let reloaded = OsKeyringSecretStorageBackend::file_backed_only(
                "rustcode",
                app_paths.secrets_dir(),
            );
            assert_eq!(
                reloaded.get_secret(traversal_account).unwrap().as_deref(),
                Some("tok_xyz")
            );
            reloaded.delete_secret(traversal_account).unwrap();
            assert!(reloaded.get_secret(traversal_account).unwrap().is_none());

            // Legacy hex-encoded plaintext migrates to SHA-256 DPAPI file and removes legacy file.
            let legacy_file = app_paths
                .secrets_dir()
                .join(legacy_hex_secret_filename("legacy.account"));
            std::fs::write(&legacy_file, "plaintext-legacy-secret").unwrap();
            assert_eq!(
                reloaded.get_secret("legacy.account").unwrap().as_deref(),
                Some("plaintext-legacy-secret")
            );
            assert!(!legacy_file.exists(), "legacy hex file should be removed");
            let hashed_file = reloaded.secret_file_path("legacy.account");
            let migrated_disk = std::fs::read_to_string(&hashed_file).unwrap();
            assert!(migrated_disk.starts_with(SECRET_ENVELOPE_DPAPI_PREFIX));
            assert!(!migrated_disk.contains("plaintext-legacy-secret"));

            // Deprecated RCSEC0 XOR envelopes are explicitly rejected.
            let bad_rcsec0 = app_paths
                .secrets_dir()
                .join(legacy_hex_secret_filename("xor.account"));
            std::fs::write(&bad_rcsec0, "RCSEC0:AAAA").unwrap();
            assert!(reloaded.get_secret("xor.account").is_err());
        }

        #[cfg(not(windows))]
        {
            // No insecure RCSEC0 fallback on Unix when native keyring is disabled.
            assert!(os_vault.set_secret(traversal_account, "tok_xyz").is_err());
            assert!(os_vault.get_secret(traversal_account).is_err());
            assert!(os_vault.delete_secret(traversal_account).is_err());
        }
    }

    #[cfg(windows)]
    #[test]
    fn test_windows_dpapi_secret_round_trip() {
        let encrypted = dpapi_encrypt(b"super-secret-dpapi-payload-123").unwrap();
        assert_ne!(encrypted.as_slice(), b"super-secret-dpapi-payload-123");
        let decrypted = dpapi_decrypt(&encrypted).unwrap();
        assert_eq!(decrypted, b"super-secret-dpapi-payload-123");

        let empty_enc = dpapi_encrypt(b"").unwrap();
        assert_eq!(dpapi_decrypt(&empty_enc).unwrap(), b"");

        assert!(dpapi_decrypt(b"corrupt-dpapi-blob").is_err());
    }
}
