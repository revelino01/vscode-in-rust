//! Headless `rustcode-server`: serves filesystem, exec, process, PTY and
//! extension-host channels over one multiplexed tunnel (stdio for SSH /
//! `docker exec`, or TCP with a connection token).

use crate::mux::{BoxFuture, ChannelReader, IncomingRequest, Mux, MuxHandler, MuxRole, Reply};
use crate::protocol::{
    ExecOutput, RemoteDirEntry, RemoteError, RemoteFileChange, RemoteFileChangeType,
    RemoteFileStat, RemoteFileType, ServerInfo, PROTOCOL_VERSION, SERVER_VERSION,
};
use parking_lot::Mutex;
use rustcode_base::Disposable;
use rustcode_platform::fs::{FileChangeType, FileSystemWatcher};
use rustcode_terminal::{PortablePtyBackend, PtyBackend, PtySpawnConfig, TerminalSignal};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::process::Command;
use tokio::sync::{oneshot, watch};

/// Server configuration (from `rustcode-server` CLI flags).
#[derive(Debug, Clone, Default)]
pub struct ServerConfig {
    /// When set, `server.hello` must present this token (required for TCP mode).
    pub connection_token: Option<String>,
    /// Override for the Node.js binary used by `extHost.spawn`.
    pub node_binary: Option<PathBuf>,
    /// Override for `ext-host-js/rpc-bridge.js` used by `extHost.spawn`.
    pub ext_host_entry: Option<PathBuf>,
    /// Optional allowed filesystem roots for `fs.*` RPCs. When empty, normal authenticated
    /// remote filesystem access is allowed; when non-empty, all `fs.*` operations canonicalize
    /// paths and reject traversal or symlinks escaping these roots.
    pub fs_roots: Vec<PathBuf>,
    /// Override directory for remote extension installation (`extensions.{install,uninstall,list}`).
    /// Defaults to `~/.rustcode-server/extensions`.
    pub extensions_dir: Option<PathBuf>,
}

struct ProcessHandle {
    kill_tx: Option<oneshot::Sender<()>>,
}

struct WatchHandle {
    watcher: FileSystemWatcher,
    subscription: Box<dyn Disposable>,
}

struct ServerHandler {
    config: ServerConfig,
    authenticated: AtomicBool,
    processes: Mutex<HashMap<u32, ProcessHandle>>,
    ptys: Mutex<HashMap<u32, Arc<Mutex<PortablePtyBackend>>>>,
    watchers: Mutex<HashMap<u64, WatchHandle>>,
    shutdown_tx: watch::Sender<bool>,
}

fn is_remote_symlink(path: &Path) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
            && std::fs::read_link(path).is_ok()
    }
    #[cfg(not(windows))]
    {
        let _ = meta;
        false
    }
}

/// Whether a link's own metadata (`symlink_metadata`) describes a directory link (Windows
/// directory symlink or junction), which must be removed with `remove_dir`. Unix symlinks are
/// always removed with `remove_file`.
fn is_directory_link(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x0010;
        (meta.file_attributes() & FILE_ATTRIBUTE_DIRECTORY) != 0
    }
    #[cfg(not(windows))]
    {
        let _ = meta;
        false
    }
}

fn lexical_normalize_remote(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => out.push(Component::RootDir.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(out.components().next_back(), Some(Component::Normal(_))) {
                    out.pop();
                } else if !out.has_root() {
                    out.push(Component::ParentDir.as_os_str());
                }
            }
            Component::Normal(s) => out.push(s),
        }
    }
    out
}

fn canonicalize_remote_prefix(path: &Path) -> Result<PathBuf, RemoteError> {
    let normalized = lexical_normalize_remote(path);
    let mut suffix = Vec::new();
    let mut cur = normalized.as_path();
    loop {
        match std::fs::symlink_metadata(cur) {
            Ok(_) => {
                let canon = std::fs::canonicalize(cur).map_err(|e| {
                    RemoteError::new(
                        RemoteError::NO_PERMISSIONS,
                        format!("cannot resolve path '{}': {e}", cur.display()),
                    )
                })?;
                let mut resolved = rustcode_platform::fs::strip_windows_verbatim_prefix(canon);
                for seg in suffix.into_iter().rev() {
                    resolved.push(seg);
                }
                return Ok(resolved);
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                match (cur.file_name(), cur.parent()) {
                    (Some(name), Some(parent)) => {
                        suffix.push(name.to_os_string());
                        cur = parent;
                    }
                    _ => return Ok(normalized),
                }
            }
            Err(e) => return Err(RemoteError::from_io(&e, "resolve path")),
        }
    }
}

fn canonical_remote_roots(roots: &[PathBuf]) -> Vec<PathBuf> {
    roots
        .iter()
        .map(|root| {
            let abs = if root.is_absolute() {
                root.clone()
            } else {
                std::env::current_dir()
                    .map(|cwd| cwd.join(root))
                    .unwrap_or_else(|_| root.clone())
            };
            std::fs::canonicalize(&abs)
                .map(rustcode_platform::fs::strip_windows_verbatim_prefix)
                .unwrap_or_else(|_| {
                    rustcode_platform::fs::strip_windows_verbatim_prefix(lexical_normalize_remote(&abs))
                })
        })
        .collect()
}

/// Validate and optionally sandbox a `fs.*` path against configured `fs_roots`.
pub fn resolve_remote_fs_path(
    raw: &str,
    fs_roots: &[PathBuf],
    follow_leaf_symlink: bool,
) -> Result<PathBuf, RemoteError> {
    if raw.trim().is_empty() || raw.contains('\0') {
        return Err(RemoteError::invalid_params("invalid empty or NUL path"));
    }
    let path = rustcode_platform::fs::strip_windows_verbatim_prefix(PathBuf::from(raw));
    if fs_roots.is_empty() {
        return Ok(lexical_normalize_remote(&path));
    }
    let roots = canonical_remote_roots(fs_roots);
    let candidate = if path.is_absolute() {
        path
    } else if roots.len() == 1 {
        roots[0].join(&path)
    } else {
        return Err(RemoteError::invalid_params(format!(
            "relative path '{raw}' requires an absolute path when multiple fs_roots are configured"
        )));
    };
    let normalized = lexical_normalize_remote(&candidate);
    let check_path = if follow_leaf_symlink {
        canonicalize_remote_prefix(&normalized)?
    } else if let (Some(parent), Some(name)) = (normalized.parent(), normalized.file_name()) {
        canonicalize_remote_prefix(parent)?.join(name)
    } else {
        canonicalize_remote_prefix(&normalized)?
    };
    if roots
        .iter()
        .any(|root| rustcode_platform::path_starts_with(&check_path, root))
    {
        Ok(check_path)
    } else {
        Err(RemoteError::new(
            RemoteError::NO_PERMISSIONS,
            format!("path '{raw}' escapes configured remote fs_roots"),
        ))
    }
}

fn param_str(params: &Value, key: &str) -> Result<String, RemoteError> {
    params
        .get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| RemoteError::invalid_params(format!("missing string parameter '{key}'")))
}

fn param_bool(params: &Value, key: &str, default: bool) -> bool {
    params.get(key).and_then(Value::as_bool).unwrap_or(default)
}

fn param_u32(params: &Value, key: &str) -> Result<u32, RemoteError> {
    params
        .get(key)
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .ok_or_else(|| RemoteError::invalid_params(format!("missing integer parameter '{key}'")))
}

fn system_time_ms(t: std::io::Result<std::time::SystemTime>) -> u64 {
    t.ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Build the `fs.stat` payload for a path (follows symlinks, reports `isSymlink`).
pub fn stat_path(path: &Path) -> Result<RemoteFileStat, RemoteError> {
    let link_meta = std::fs::symlink_metadata(path).map_err(|e| RemoteError::from_io(&e, "stat"))?;
    let is_symlink = link_meta.file_type().is_symlink();
    let meta = if is_symlink {
        std::fs::metadata(path).unwrap_or(link_meta)
    } else {
        link_meta
    };
    Ok(RemoteFileStat {
        file_type: RemoteFileType::from_metadata(&meta),
        is_symlink,
        size: meta.len(),
        mtime: system_time_ms(meta.modified()),
        ctime: system_time_ms(meta.created()),
        readonly: meta.permissions().readonly(),
    })
}

fn read_dir_entries(path: &Path) -> Result<Vec<RemoteDirEntry>, RemoteError> {
    let mut entries = Vec::new();
    for entry in std::fs::read_dir(path).map_err(|e| RemoteError::from_io(&e, "readDir"))? {
        let entry = entry.map_err(|e| RemoteError::from_io(&e, "readDir"))?;
        let file_type = match entry.file_type() {
            Ok(ft) if ft.is_symlink() => match std::fs::metadata(entry.path()) {
                Ok(m) if m.is_dir() => RemoteFileType::Directory,
                Ok(_) => RemoteFileType::File,
                Err(_) => RemoteFileType::SymbolicLink,
            },
            Ok(ft) if ft.is_dir() => RemoteFileType::Directory,
            Ok(ft) if ft.is_file() => RemoteFileType::File,
            _ => RemoteFileType::Unknown,
        };
        entries.push(RemoteDirEntry {
            name: entry.file_name().to_string_lossy().to_string(),
            file_type,
        });
    }
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(entries)
}

fn copy_recursive_with_roots(
    from: &Path,
    to: &Path,
    canon_roots: &[PathBuf],
) -> std::io::Result<()> {
    let link_meta = std::fs::symlink_metadata(from)?;
    if link_meta.file_type().is_symlink() || is_remote_symlink(from) {
        if canon_roots.is_empty() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                format!("refusing to copy symlink '{}'", from.display()),
            ));
        }
        let target = std::fs::canonicalize(from).map(rustcode_platform::fs::strip_windows_verbatim_prefix)?;
        if !canon_roots
            .iter()
            .any(|root| rustcode_platform::path_starts_with(&target, root))
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                format!("symlink '{}' target escapes fs_roots", from.display()),
            ));
        }
    }
    let meta = std::fs::metadata(from)?;
    if meta.is_dir() {
        std::fs::create_dir_all(to)?;
        for entry in std::fs::read_dir(from)? {
            let entry = entry?;
            copy_recursive_with_roots(&entry.path(), &to.join(entry.file_name()), canon_roots)?;
        }
        Ok(())
    } else {
        std::fs::copy(from, to).map(|_| ())
    }
}

#[cfg(test)]
fn copy_recursive(from: &Path, to: &Path) -> std::io::Result<()> {
    copy_recursive_with_roots(from, to, &[])
}

fn hostname() -> String {
    for key in ["HOSTNAME", "COMPUTERNAME"] {
        if let Ok(v) = std::env::var(key) {
            if !v.trim().is_empty() {
                return v.trim().to_string();
            }
        }
    }
    std::fs::read_to_string("/etc/hostname")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "localhost".to_string())
}

fn home_dir() -> Option<String> {
    std::env::var("HOME")
        .ok()
        .or_else(|| std::env::var("USERPROFILE").ok())
        .filter(|s| !s.is_empty())
}

fn configure_no_window(cmd: &mut Command) {
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    {
        let _ = cmd;
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SpawnParams {
    channel: u32,
    #[serde(default)]
    stderr_channel: Option<u32>,
    #[serde(default)]
    command: String,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
}

impl ServerHandler {
    fn server_info(&self) -> ServerInfo {
        let node = rustcode_ext_host::rpc::resolve_node_binary(self.config.node_binary.as_deref())
            .ok()
            .map(|p| p.display().to_string());
        let entry =
            rustcode_ext_host::rpc::resolve_ext_host_entry(self.config.ext_host_entry.as_deref())
                .ok()
                .map(|p| p.display().to_string());
        ServerInfo {
            protocol_version: PROTOCOL_VERSION,
            server_version: SERVER_VERSION.to_string(),
            os: std::env::consts::OS.to_string(),
            arch: std::env::consts::ARCH.to_string(),
            hostname: hostname(),
            home_dir: home_dir(),
            cwd: std::env::current_dir()
                .map(|p| p.display().to_string())
                .unwrap_or_default(),
            path_separator: std::path::MAIN_SEPARATOR.to_string(),
            default_shell: rustcode_terminal::resolve_shell_program(""),
            node_binary: node,
            ext_host_entry: entry,
        }
    }

    fn kill_all(&self) {
        for (_, mut handle) in self.processes.lock().drain() {
            if let Some(tx) = handle.kill_tx.take() {
                let _ = tx.send(());
            }
        }
        for (_, pty) in self.ptys.lock().drain() {
            let _ = pty.lock().send_signal(TerminalSignal::Kill);
        }
        for (_, mut handle) in self.watchers.lock().drain() {
            handle.subscription.dispose();
            handle.watcher.dispose();
        }
    }

    async fn dispatch(
        self: Arc<Self>,
        mux: Mux,
        request: IncomingRequest,
    ) -> Result<Reply, RemoteError> {
        let params = request.params;
        if request.method == "server.hello" {
            let offered = params.get("connectionToken").and_then(Value::as_str);
            if let Some(expected) = &self.config.connection_token {
                let authorized = offered
                    .is_some_and(|candidate| crate::tls::constant_time_token_eq(candidate, expected));
                if !authorized {
                    return Err(RemoteError::new(
                        RemoteError::UNAUTHORIZED,
                        "invalid or missing connection token",
                    ));
                }
            }
            let client_version = params
                .get("protocolVersion")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            if client_version != u64::from(PROTOCOL_VERSION) {
                return Err(RemoteError::new(
                    RemoteError::PROTOCOL,
                    format!(
                        "protocol mismatch: client {client_version}, server {PROTOCOL_VERSION}"
                    ),
                ));
            }
            self.authenticated.store(true, Ordering::Release);
            let info = serde_json::to_value(self.server_info())
                .map_err(|e| RemoteError::internal(e.to_string()))?;
            return Ok(Reply::value(info));
        }
        if !self.authenticated.load(Ordering::Acquire) {
            return Err(RemoteError::new(
                RemoteError::UNAUTHORIZED,
                "server.hello handshake required",
            ));
        }

        match request.method.as_str() {
            "server.ping" => Ok(Reply::value(json!({"pong": true}))),
            "server.shutdown" => {
                let tx = self.shutdown_tx.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    let _ = tx.send(true);
                });
                Ok(Reply::value(json!({})))
            }
            "fs.stat" => {
                let raw = param_str(&params, "path")?;
                let path = resolve_remote_fs_path(&raw, &self.config.fs_roots, true)?;
                let stat = tokio::task::spawn_blocking(move || stat_path(&path))
                    .await
                    .map_err(|e| RemoteError::internal(e.to_string()))??;
                Ok(Reply::value(serde_json::to_value(stat).unwrap_or(Value::Null)))
            }
            "fs.readFile" => {
                let raw = param_str(&params, "path")?;
                let path = resolve_remote_fs_path(&raw, &self.config.fs_roots, true)?;
                let bytes = tokio::fs::read(&path)
                    .await
                    .map_err(|e| RemoteError::from_io(&e, &format!("readFile {raw}")))?;
                Ok(Reply::with_bytes(json!({"size": bytes.len()}), bytes))
            }
            "fs.writeFile" => {
                let raw = param_str(&params, "path")?;
                let path = resolve_remote_fs_path(&raw, &self.config.fs_roots, true)?;
                let create = param_bool(&params, "create", true);
                let overwrite = param_bool(&params, "overwrite", true);
                let mkdirp = param_bool(&params, "mkdirp", false);
                let bytes = request.bytes.unwrap_or_default();
                let exists = tokio::fs::metadata(&path).await.ok();
                match exists {
                    Some(meta) if meta.is_dir() => {
                        return Err(RemoteError::new(
                            RemoteError::IS_DIRECTORY,
                            format!("{} is a directory", path.display()),
                        ))
                    }
                    Some(_) if !overwrite => {
                        return Err(RemoteError::new(
                            RemoteError::EXISTS,
                            format!("{} already exists", path.display()),
                        ))
                    }
                    None if !create => {
                        return Err(RemoteError::new(
                            RemoteError::NOT_FOUND,
                            format!("{} does not exist", path.display()),
                        ))
                    }
                    _ => {}
                }
                if mkdirp {
                    if let Some(parent) = path.parent() {
                        tokio::fs::create_dir_all(parent)
                            .await
                            .map_err(|e| RemoteError::from_io(&e, "mkdir"))?;
                    }
                }
                tokio::fs::write(&path, &bytes)
                    .await
                    .map_err(|e| RemoteError::from_io(&e, &format!("writeFile {}", path.display())))?;
                Ok(Reply::value(json!({"size": bytes.len()})))
            }
            "fs.readDir" => {
                let raw = param_str(&params, "path")?;
                let path = resolve_remote_fs_path(&raw, &self.config.fs_roots, true)?;
                let entries = tokio::task::spawn_blocking(move || read_dir_entries(&path))
                    .await
                    .map_err(|e| RemoteError::internal(e.to_string()))??;
                Ok(Reply::value(serde_json::to_value(entries).unwrap_or(Value::Null)))
            }
            "fs.mkdir" => {
                let raw = param_str(&params, "path")?;
                let path = resolve_remote_fs_path(&raw, &self.config.fs_roots, false)?;
                let result = if param_bool(&params, "recursive", true) {
                    tokio::fs::create_dir_all(&path).await
                } else {
                    tokio::fs::create_dir(&path).await
                };
                result.map_err(|e| RemoteError::from_io(&e, &format!("mkdir {raw}")))?;
                Ok(Reply::value(json!({})))
            }
            "fs.delete" => {
                let raw = param_str(&params, "path")?;
                let path = resolve_remote_fs_path(&raw, &self.config.fs_roots, false)?;
                let recursive = param_bool(&params, "recursive", false);
                let meta = tokio::fs::symlink_metadata(&path)
                    .await
                    .map_err(|e| RemoteError::from_io(&e, "delete"))?;
                let result = if meta.file_type().is_symlink() || is_remote_symlink(&path) {
                    // Remove the link itself, never the target it points at.
                    if is_directory_link(&meta) {
                        tokio::fs::remove_dir(&path).await
                    } else {
                        tokio::fs::remove_file(&path).await
                    }
                } else if meta.is_dir() {
                    if recursive {
                        tokio::fs::remove_dir_all(&path).await
                    } else {
                        tokio::fs::remove_dir(&path).await
                    }
                } else {
                    tokio::fs::remove_file(&path).await
                };
                result.map_err(|e| RemoteError::from_io(&e, &format!("delete {}", path.display())))?;
                Ok(Reply::value(json!({})))
            }
            "fs.rename" => {
                let from_raw = param_str(&params, "from")?;
                let to_raw = param_str(&params, "to")?;
                let from = resolve_remote_fs_path(&from_raw, &self.config.fs_roots, false)?;
                let to = resolve_remote_fs_path(&to_raw, &self.config.fs_roots, false)?;
                if !param_bool(&params, "overwrite", false) && tokio::fs::metadata(&to).await.is_ok()
                {
                    return Err(RemoteError::new(
                        RemoteError::EXISTS,
                        format!("{to_raw} already exists"),
                    ));
                }
                tokio::fs::rename(&from, &to)
                    .await
                    .map_err(|e| RemoteError::from_io(&e, &format!("rename {from_raw} -> {to_raw}")))?;
                Ok(Reply::value(json!({})))
            }
            "fs.copy" => {
                let from_raw = param_str(&params, "from")?;
                let to_raw = param_str(&params, "to")?;
                let from = resolve_remote_fs_path(&from_raw, &self.config.fs_roots, true)?;
                let to = resolve_remote_fs_path(&to_raw, &self.config.fs_roots, false)?;
                let canon_roots = canonical_remote_roots(&self.config.fs_roots);
                if !param_bool(&params, "overwrite", false) && to.exists() {
                    return Err(RemoteError::new(
                        RemoteError::EXISTS,
                        format!("{} already exists", to.display()),
                    ));
                }
                tokio::task::spawn_blocking(move || copy_recursive_with_roots(&from, &to, &canon_roots))
                    .await
                    .map_err(|e| RemoteError::internal(e.to_string()))?
                    .map_err(|e| RemoteError::from_io(&e, "copy"))?;
                Ok(Reply::value(json!({})))
            }
            "fs.realpath" => {
                let raw = param_str(&params, "path")?;
                let candidate = resolve_remote_fs_path(&raw, &self.config.fs_roots, true)?;
                let real = tokio::fs::canonicalize(&candidate)
                    .await
                    .map_err(|e| RemoteError::from_io(&e, "realpath"))?;
                let real = rustcode_platform::fs::strip_windows_verbatim_prefix(real);
                if !self.config.fs_roots.is_empty() {
                    let roots = canonical_remote_roots(&self.config.fs_roots);
                    if !roots
                        .iter()
                        .any(|r| rustcode_platform::path_starts_with(&real, r))
                    {
                        return Err(RemoteError::new(
                            RemoteError::NO_PERMISSIONS,
                            format!("realpath '{}' escapes configured fs_roots", real.display()),
                        ));
                    }
                }
                Ok(Reply::value(json!({"path": real.display().to_string()})))
            }
            "fs.watch" => {
                let id = params
                    .get("id")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| RemoteError::invalid_params("missing watch id"))?;
                let raw = param_str(&params, "path")?;
                let path = resolve_remote_fs_path(&raw, &self.config.fs_roots, true)?;
                let recursive = param_bool(&params, "recursive", true);
                let mut watcher =
                    FileSystemWatcher::new().map_err(|e| RemoteError::internal(e.to_string()))?;
                watcher
                    .watch(&path, recursive)
                    .map_err(|e| RemoteError::new(RemoteError::NOT_FOUND, e.to_string()))?;
                let notify_mux = mux.clone();
                let subscription = watcher.on_any_event.event().attach(move |event| {
                    let change_type = match event.change_type {
                        FileChangeType::Created => RemoteFileChangeType::Created,
                        FileChangeType::Changed => RemoteFileChangeType::Changed,
                        FileChangeType::Deleted => RemoteFileChangeType::Deleted,
                    };
                    let change = RemoteFileChange {
                        change_type,
                        path: event.path.display().to_string(),
                    };
                    let _ = notify_mux.notify(
                        "fs.didChange",
                        json!({"id": id, "changes": [change]}),
                    );
                });
                self.watchers.lock().insert(
                    id,
                    WatchHandle {
                        watcher,
                        subscription,
                    },
                );
                Ok(Reply::value(json!({})))
            }
            "fs.unwatch" => {
                let id = params.get("id").and_then(Value::as_u64).unwrap_or(0);
                if let Some(mut handle) = self.watchers.lock().remove(&id) {
                    handle.subscription.dispose();
                    handle.watcher.dispose();
                }
                Ok(Reply::value(json!({})))
            }
            "process.exec" => self.exec(params, request.bytes).await,
            "process.spawn" => {
                let spawn: SpawnParams = serde_json::from_value(params)
                    .map_err(|e| RemoteError::invalid_params(e.to_string()))?;
                if spawn.command.is_empty() {
                    return Err(RemoteError::invalid_params("missing command"));
                }
                self.spawn_process(mux, spawn, Vec::new())
            }
            "extHost.spawn" => self.spawn_ext_host(mux, params),
            "process.kill" => {
                let ch = param_u32(&params, "channel")?;
                self.kill_process(ch);
                Ok(Reply::value(json!({})))
            }
            "pty.spawn" => self.spawn_pty(mux, params).await,
            "tcp.listening" => Ok(Reply::value(
                json!({ "ports": crate::forward::listening_ports() }),
            )),
            // Port forwarding reaches services on the remote host's loopback only.
            "tcp.connect" => {
                let channel = param_u32(&params, "channel")?;
                let port = params
                    .get("port")
                    .and_then(Value::as_u64)
                    .and_then(|port| u16::try_from(port).ok())
                    .filter(|port| *port != 0)
                    .ok_or_else(|| RemoteError::invalid_params("missing port"))?;
                let stream = tokio::net::TcpStream::connect(("localhost", port))
                    .await
                    .map_err(|e| RemoteError::from_io(&e, &format!("connect to port {port}")))?;
                let inbound = mux.register_channel(channel);
                tokio::spawn(crate::forward::pipe_tcp(mux, channel, inbound, stream));
                Ok(Reply::value(json!({})))
            }
            "pty.resize" | "pty.signal" | "pty.kill" => {
                self.pty_control(&request.method, &params)?;
                Ok(Reply::value(json!({})))
            }
            crate::extensions::METHOD_INSTALL_EXTENSION | "InstallExtension" => {
                let ext_dir = self
                    .config
                    .extensions_dir
                    .clone()
                    .unwrap_or_else(crate::extensions::default_extensions_dir);
                let force = param_bool(&params, "force", false);
                let expected_sha256 = params
                    .get("expectedSha256")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let bytes = request.bytes.ok_or_else(|| {
                    RemoteError::invalid_params("extensions.install requires binary VSIX payload")
                })?;
                let info = tokio::task::spawn_blocking(move || {
                    crate::extensions::install_vsix_bytes(
                        &ext_dir,
                        &bytes,
                        force,
                        expected_sha256.as_deref(),
                    )
                })
                .await
                .map_err(|e| RemoteError::internal(e.to_string()))??;
                Ok(Reply::value(
                    serde_json::to_value(info).unwrap_or(Value::Null),
                ))
            }
            crate::extensions::METHOD_UNINSTALL_EXTENSION | "UninstallExtension" => {
                let ext_dir = self
                    .config
                    .extensions_dir
                    .clone()
                    .unwrap_or_else(crate::extensions::default_extensions_dir);
                let id = param_str(&params, "id")?;
                let removed = tokio::task::spawn_blocking(move || {
                    crate::extensions::uninstall_extension(&ext_dir, &id)
                })
                .await
                .map_err(|e| RemoteError::internal(e.to_string()))??;
                Ok(Reply::value(json!({ "removed": removed })))
            }
            crate::extensions::METHOD_LIST_EXTENSIONS | "ListExtensions" => {
                let ext_dir = self
                    .config
                    .extensions_dir
                    .clone()
                    .unwrap_or_else(crate::extensions::default_extensions_dir);
                let list = tokio::task::spawn_blocking(move || {
                    crate::extensions::list_installed_extensions(&ext_dir)
                })
                .await
                .map_err(|e| RemoteError::internal(e.to_string()))??;
                Ok(Reply::value(json!({ "extensions": list })))
            }
            other => Err(RemoteError::new(
                RemoteError::METHOD_NOT_FOUND,
                format!("unknown method '{other}'"),
            )),
        }
    }

    async fn exec(&self, params: Value, stdin: Option<Vec<u8>>) -> Result<Reply, RemoteError> {
        let command = param_str(&params, "command")?;
        let args: Vec<String> = params
            .get("args")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default();
        let env: BTreeMap<String, String> = params
            .get("env")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default();
        let timeout_ms = params.get("timeoutMs").and_then(Value::as_u64).unwrap_or(60_000);
        let mut cmd = Command::new(&command);
        cmd.args(&args)
            .envs(&env)
            .stdin(if stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if let Some(cwd) = params.get("cwd").and_then(Value::as_str) {
            cmd.current_dir(cwd);
        }
        configure_no_window(&mut cmd);
        let mut child = cmd
            .spawn()
            .map_err(|e| RemoteError::from_io(&e, &format!("exec {command}")))?;
        if let Some(input) = stdin {
            if let Some(mut pipe) = child.stdin.take() {
                tokio::spawn(async move {
                    let _ = pipe.write_all(&input).await;
                });
            }
        }
        match tokio::time::timeout(Duration::from_millis(timeout_ms), child.wait_with_output())
            .await
        {
            Ok(Ok(output)) => {
                let out = ExecOutput {
                    exit_code: output.status.code(),
                    stdout: String::from_utf8_lossy(&output.stdout).to_string(),
                    stderr: String::from_utf8_lossy(&output.stderr).to_string(),
                    timed_out: false,
                };
                Ok(Reply::value(serde_json::to_value(out).unwrap_or(Value::Null)))
            }
            Ok(Err(e)) => Err(RemoteError::from_io(&e, "exec wait")),
            Err(_) => {
                let out = ExecOutput {
                    exit_code: None,
                    stdout: String::new(),
                    stderr: format!("timed out after {timeout_ms} ms"),
                    timed_out: true,
                };
                Ok(Reply::value(serde_json::to_value(out).unwrap_or(Value::Null)))
            }
        }
    }

    fn spawn_ext_host(&self, mux: Mux, params: Value) -> Result<Reply, RemoteError> {
        let channel = param_u32(&params, "channel")?;
        let node_override = params
            .get("nodeBinary")
            .and_then(Value::as_str)
            .map(PathBuf::from)
            .or_else(|| self.config.node_binary.clone());
        let entry_override = params
            .get("entry")
            .and_then(Value::as_str)
            .map(PathBuf::from)
            .or_else(|| self.config.ext_host_entry.clone());
        let node = rustcode_ext_host::rpc::resolve_node_binary(node_override.as_deref())
            .map_err(|e| RemoteError::new(RemoteError::UNAVAILABLE, e))?;
        let entry = rustcode_ext_host::rpc::resolve_ext_host_entry(entry_override.as_deref())
            .map_err(|e| RemoteError::new(RemoteError::UNAVAILABLE, e))?;
        let mut args = vec![entry.display().to_string()];
        if let Some(extra) = params.get("args").and_then(Value::as_array) {
            args.extend(extra.iter().filter_map(|v| v.as_str().map(str::to_string)));
        }
        let mut env: BTreeMap<String, String> = params
            .get("env")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default();
        let format = params
            .get("wireFormat")
            .and_then(Value::as_str)
            .unwrap_or("content-length");
        env.entry("RUSTCODE_RPC_FORMAT".to_string())
            .or_insert_with(|| format.to_string());
        env.insert("RUSTCODE_REMOTE".to_string(), "1".to_string());
        let spawn = SpawnParams {
            channel,
            stderr_channel: params
                .get("stderrChannel")
                .and_then(Value::as_u64)
                .map(|v| v as u32),
            command: node.display().to_string(),
            args,
            cwd: params.get("cwd").and_then(Value::as_str).map(str::to_string),
            env,
        };
        let mut reply = self.spawn_process(mux, spawn, Vec::new())?;
        if let Value::Object(map) = &mut reply.result {
            map.insert("nodeBinary".into(), json!(node.display().to_string()));
            map.insert("entry".into(), json!(entry.display().to_string()));
        }
        Ok(reply)
    }

    fn spawn_process(
        &self,
        mux: Mux,
        spawn: SpawnParams,
        _reserved: Vec<u8>,
    ) -> Result<Reply, RemoteError> {
        let mut cmd = Command::new(&spawn.command);
        cmd.args(&spawn.args)
            .envs(&spawn.env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(if spawn.stderr_channel.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .kill_on_drop(true);
        if let Some(cwd) = &spawn.cwd {
            cmd.current_dir(cwd);
        }
        configure_no_window(&mut cmd);
        let mut child = cmd
            .spawn()
            .map_err(|e| RemoteError::from_io(&e, &format!("spawn {}", spawn.command)))?;
        let pid = child.id();
        let channel = spawn.channel;
        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let inbound = mux.register_channel(channel);

        // stdin pump: channel -> child stdin; EOF closes stdin.
        if let Some(mut stdin) = stdin {
            let mut inbound: ChannelReader = inbound;
            tokio::spawn(async move {
                while let Some(chunk) = inbound.read_chunk().await {
                    if stdin.write_all(&chunk).await.is_err() {
                        break;
                    }
                    let _ = stdin.flush().await;
                }
                drop(stdin);
            });
        }

        let stdout_task = stdout.map(|out| tokio::spawn(pump_reader(mux.clone(), channel, out)));
        let stderr_task = match (spawn.stderr_channel, stderr) {
            (Some(err_ch), Some(err)) => Some(tokio::spawn(pump_reader(mux.clone(), err_ch, err))),
            _ => None,
        };

        let (kill_tx, kill_rx) = oneshot::channel::<()>();
        self.processes.lock().insert(
            channel,
            ProcessHandle {
                kill_tx: Some(kill_tx),
            },
        );
        let stderr_channel = spawn.stderr_channel;
        let waiter_mux = mux.clone();
        tokio::spawn(async move {
            let status = tokio::select! {
                status = child.wait() => status.ok(),
                _ = kill_rx => {
                    let _ = child.start_kill();
                    child.wait().await.ok()
                }
                _ = waiter_mux.closed() => {
                    let _ = child.start_kill();
                    child.wait().await.ok()
                }
            };
            if let Some(task) = stdout_task {
                let _ = tokio::time::timeout(Duration::from_secs(5), task).await;
            }
            if let Some(task) = stderr_task {
                let _ = tokio::time::timeout(Duration::from_secs(5), task).await;
            }
            let code = status.and_then(|s| s.code());
            let _ = waiter_mux.notify("process.exit", json!({"channel": channel, "code": code}));
            waiter_mux.close_channel(channel);
            if let Some(err_ch) = stderr_channel {
                waiter_mux.close_channel(err_ch);
            }
        });
        Ok(Reply::value(json!({"pid": pid, "channel": channel})))
    }

    fn kill_process(&self, channel: u32) {
        if let Some(mut handle) = self.processes.lock().remove(&channel) {
            if let Some(tx) = handle.kill_tx.take() {
                let _ = tx.send(());
            }
        }
    }

    async fn spawn_pty(&self, mux: Mux, params: Value) -> Result<Reply, RemoteError> {
        let channel = param_u32(&params, "channel")?;
        let program = params
            .get("program")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_default();
        let program = rustcode_terminal::resolve_shell_program(&program);
        let args: Vec<String> = params
            .get("args")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default();
        let env: BTreeMap<String, String> = params
            .get("env")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default();
        let rows = params.get("rows").and_then(Value::as_u64).unwrap_or(24) as u16;
        let cols = params.get("cols").and_then(Value::as_u64).unwrap_or(80) as u16;
        let mut config = PtySpawnConfig::new(program.clone())
            .with_args(args)
            .with_env(env)
            .with_size(rows, cols);
        if let Some(cwd) = params.get("cwd").and_then(Value::as_str) {
            config = config.with_cwd(cwd);
        }
        let backend = tokio::task::spawn_blocking(move || PortablePtyBackend::spawn_command(config))
            .await
            .map_err(|e| RemoteError::internal(e.to_string()))?
            .map_err(|e| RemoteError::new(RemoteError::UNAVAILABLE, e))?;
        let backend = Arc::new(Mutex::new(backend));
        self.ptys.lock().insert(channel, Arc::clone(&backend));

        let mut inbound = mux.register_channel(channel);
        let input_backend = Arc::clone(&backend);
        tokio::spawn(async move {
            while let Some(chunk) = inbound.read_chunk().await {
                if input_backend.lock().write_input(&chunk).is_err() {
                    break;
                }
            }
        });

        let output_mux = mux.clone();
        tokio::spawn(async move {
            let mut exited_at: Option<(std::time::Instant, i32)> = None;
            loop {
                let (output, exit, eof) = {
                    let mut b = backend.lock();
                    (b.read_output(), b.try_wait(), b.reader_at_eof())
                };
                if !output.is_empty() && output_mux.send_data(channel, &output).is_err() {
                    let _ = backend.lock().send_signal(TerminalSignal::Kill);
                    break;
                }
                if output_mux.is_closed() {
                    let _ = backend.lock().send_signal(TerminalSignal::Kill);
                    break;
                }
                if let Some(code) = exit {
                    let started = exited_at.get_or_insert((std::time::Instant::now(), code));
                    if eof || started.0.elapsed() > Duration::from_millis(250) {
                        let _ = output_mux.notify("pty.exit", json!({"channel": channel, "code": code}));
                        output_mux.close_channel(channel);
                        break;
                    }
                }
                tokio::time::sleep(Duration::from_millis(8)).await;
            }
        });
        Ok(Reply::value(json!({"channel": channel, "program": program})))
    }

    fn pty_control(&self, method: &str, params: &Value) -> Result<(), RemoteError> {
        let ch = param_u32(params, "channel")?;
        let pty = self
            .ptys
            .lock()
            .get(&ch)
            .cloned()
            .ok_or_else(|| RemoteError::new(RemoteError::NOT_FOUND, format!("no pty {ch}")))?;
        let mut pty = pty.lock();
        match method {
            "pty.resize" => {
                let rows = params.get("rows").and_then(Value::as_u64).unwrap_or(24) as u16;
                let cols = params.get("cols").and_then(Value::as_u64).unwrap_or(80) as u16;
                pty.resize(rows, cols).map_err(RemoteError::internal)
            }
            "pty.signal" => {
                let sig = match params.get("signal").and_then(Value::as_str) {
                    Some("kill") => TerminalSignal::Kill,
                    _ => TerminalSignal::Interrupt,
                };
                pty.send_signal(sig).map_err(RemoteError::internal)
            }
            _ => pty
                .send_signal(TerminalSignal::Kill)
                .map_err(RemoteError::internal),
        }
    }
}

async fn pump_reader<R: AsyncRead + Unpin>(mux: Mux, channel: u32, mut reader: R) {
    let mut buf = vec![0u8; 32 * 1024];
    loop {
        match reader.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if mux.send_data(channel, &buf[..n]).is_err() {
                    break;
                }
            }
        }
    }
    let _ = mux.send_eof(channel);
}

struct HandlerAdapter(Arc<ServerHandler>);

impl MuxHandler for HandlerAdapter {
    fn handle_request(&self, mux: Mux, request: IncomingRequest) -> BoxFuture<Result<Reply, RemoteError>> {
        let handler = Arc::clone(&self.0);
        Box::pin(handler.dispatch(mux, request))
    }

    fn handle_notification(&self, _mux: &Mux, method: &str, params: &Value) {
        if !self.0.authenticated.load(Ordering::Acquire) {
            return;
        }
        match method {
            "pty.resize" | "pty.signal" | "pty.kill" => {
                let _ = self.0.pty_control(method, params);
            }
            "process.kill" => {
                if let Ok(ch) = param_u32(params, "channel") {
                    self.0.kill_process(ch);
                }
            }
            _ => {}
        }
    }

    fn connection_closed(&self) {
        self.0.kill_all();
    }
}

/// The headless remote server.
#[derive(Debug, Clone, Default)]
pub struct RemoteServer {
    config: ServerConfig,
}

/// A running server session for one connection.
pub struct ServerSession {
    mux: Mux,
    shutdown_rx: watch::Receiver<bool>,
}

impl ServerSession {
    pub fn mux(&self) -> &Mux {
        &self.mux
    }

    /// Wait until the client disconnects or requests `server.shutdown`.
    /// Returns `true` when shutdown was requested explicitly.
    pub async fn wait(mut self) -> bool {
        let requested = tokio::select! {
            _ = self.mux.closed() => {
                // A client typically disconnects as soon as `server.shutdown` is acknowledged,
                // which can beat the (deliberately delayed) shutdown signal; give it a moment.
                let _ = tokio::time::timeout(
                    Duration::from_millis(500),
                    self.shutdown_rx.wait_for(|requested| *requested),
                )
                .await;
                *self.shutdown_rx.borrow()
            }
            changed = self.shutdown_rx.changed() => changed.is_ok() && *self.shutdown_rx.borrow(),
        };
        self.mux.shutdown();
        requested
    }
}

impl RemoteServer {
    pub fn new(config: ServerConfig) -> Self {
        Self { config }
    }

    pub fn config(&self) -> &ServerConfig {
        &self.config
    }

    /// Serve one connection over the given streams.
    pub fn serve<R, W>(&self, reader: R, writer: W) -> ServerSession
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let handler = Arc::new(ServerHandler {
            config: self.config.clone(),
            authenticated: AtomicBool::new(false),
            processes: Mutex::new(HashMap::new()),
            ptys: Mutex::new(HashMap::new()),
            watchers: Mutex::new(HashMap::new()),
            shutdown_tx,
        });
        let mux = Mux::start(
            reader,
            writer,
            MuxRole::Server,
            Some(Arc::new(HandlerAdapter(handler))),
        );
        ServerSession { mux, shutdown_rx }
    }

    /// Serve a single connection over this process's stdin/stdout (SSH / `docker exec` mode).
    pub async fn serve_stdio(&self) {
        let session = self.serve(tokio::io::stdin(), tokio::io::stdout());
        session.wait().await;
    }

    /// Accept TCP connections until a client requests `server.shutdown`.
    pub async fn serve_tcp(&self, listener: TcpListener) -> std::io::Result<()> {
        let (stop_tx, mut stop_rx) = watch::channel(false);
        loop {
            tokio::select! {
                accepted = listener.accept() => {
                    let (stream, _addr) = accepted?;
                    let _ = stream.set_nodelay(true);
                    let (r, w) = stream.into_split();
                    let session = self.serve(r, w);
                    let stop_tx = stop_tx.clone();
                    tokio::spawn(async move {
                        if session.wait().await {
                            let _ = stop_tx.send(true);
                        }
                    });
                }
                changed = stop_rx.changed() => {
                    if changed.is_err() || *stop_rx.borrow() {
                        return Ok(());
                    }
                }
            }
        }
    }

    /// Accept TLS-encrypted TCP connections (`tokio-rustls`) until a client requests
    /// `server.shutdown`. TLS handshakes execute in per-connection tasks with a bounded timeout
    /// so slow or hostile peers cannot stall the accept loop.
    pub async fn serve_tcp_tls(
        &self,
        listener: TcpListener,
        acceptor: tokio_rustls::TlsAcceptor,
    ) -> std::io::Result<()> {
        let (stop_tx, mut stop_rx) = watch::channel(false);
        loop {
            tokio::select! {
                accepted = listener.accept() => {
                    let (stream, _addr) = accepted?;
                    let _ = stream.set_nodelay(true);
                    let acceptor = acceptor.clone();
                    let server = self.clone();
                    let stop_tx = stop_tx.clone();
                    tokio::spawn(async move {
                        let Ok(Ok(tls_stream)) = tokio::time::timeout(
                            Duration::from_secs(15),
                            acceptor.accept(stream),
                        )
                        .await
                        else {
                            return;
                        };
                        let (r, w) = tokio::io::split(tls_stream);
                        let session = server.serve(r, w);
                        if session.wait().await {
                            let _ = stop_tx.send(true);
                        }
                    });
                }
                changed = stop_rx.changed() => {
                    if changed.is_err() || *stop_rx.borrow() {
                        return Ok(());
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stat_and_read_dir_report_types() {
        let dir = std::env::temp_dir().join(format!("rustcode-remote-stat-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("a.txt"), "abc").unwrap();
        let stat = stat_path(&dir.join("a.txt")).unwrap();
        assert_eq!(stat.file_type, RemoteFileType::File);
        assert_eq!(stat.size, 3);
        assert!(stat.mtime > 0);
        let entries = read_dir_entries(&dir).unwrap();
        assert_eq!(
            entries,
            vec![
                RemoteDirEntry {
                    name: "a.txt".into(),
                    file_type: RemoteFileType::File
                },
                RemoteDirEntry {
                    name: "sub".into(),
                    file_type: RemoteFileType::Directory
                },
            ]
        );
        assert!(stat_path(&dir.join("missing")).unwrap_err().is_not_found());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn copy_recursive_copies_trees() {
        let dir = std::env::temp_dir().join(format!("rustcode-remote-copy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src/nested")).unwrap();
        std::fs::write(dir.join("src/nested/f.txt"), "x").unwrap();
        copy_recursive(&dir.join("src"), &dir.join("dst")).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("dst/nested/f.txt")).unwrap(), "x");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_remote_fs_path_enforces_roots_and_nul() {
        let base = std::env::temp_dir().join(format!("rustcode-remote-sec-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let root = base.join("ws");
        let outside = base.join("outside");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(root.join("ok.txt"), "ok").unwrap();
        std::fs::write(outside.join("secret.txt"), "secret").unwrap();

        let roots = vec![root.clone()];
        assert!(resolve_remote_fs_path("", &roots, true).is_err());
        assert!(resolve_remote_fs_path("a\0b", &roots, true).is_err());
        assert!(resolve_remote_fs_path("ok.txt", &roots, true).is_ok());
        let trav = format!("{}/../outside/secret.txt", root.display());
        assert_eq!(
            resolve_remote_fs_path(&trav, &roots, true).unwrap_err().code,
            RemoteError::NO_PERMISSIONS
        );
        assert_eq!(
            resolve_remote_fs_path(&outside.join("secret.txt").to_string_lossy(), &roots, true)
                .unwrap_err()
                .code,
            RemoteError::NO_PERMISSIONS
        );

        // Without roots configured, legitimate absolute paths still resolve while NUL/empty fail
        assert!(resolve_remote_fs_path(&outside.join("secret.txt").to_string_lossy(), &[], true).is_ok());
        assert!(resolve_remote_fs_path("bad\0path", &[], true).is_err());

        let _ = std::fs::remove_dir_all(&base);
    }
}
