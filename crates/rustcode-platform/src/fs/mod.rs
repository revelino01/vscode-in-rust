//! File system abstraction, atomic file persistence (preserving symlinks & Unix permissions),
//! conflict detection, RFC 8089 `file://` URI encoding/decoding, OS Trash / Recycle Bin support,
//! and filtered/debounced file watching with polling fallback.

pub mod glob;
pub mod trash;

pub use glob::{extract_enabled_globs, glob_matches, normalize_glob_path, path_matches_any_glob};
pub use trash::{
    format_freedesktop_trashinfo, permanent_delete, MockTrashBackend, OsTrashBackend, TrashBackend,
};

use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use parking_lot::{Mutex, RwLock};
use rustcode_base::disposable::Disposable;
use rustcode_base::event::Emitter;
use std::collections::hash_map::DefaultHasher;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant, SystemTime};

use thiserror::Error;
use tokio::io::AsyncWriteExt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileChangeType {
    Created,
    Changed,
    Deleted,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileChangeEvent {
    pub path: PathBuf,
    pub change_type: FileChangeType,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileMetadata {
    pub path: PathBuf,
    pub mtime: SystemTime,
    pub size: u64,
    pub hash: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileConflict {
    ModifiedOnDisk {
        expected_mtime: SystemTime,
        disk_mtime: SystemTime,
        expected_hash: u64,
        disk_hash: u64,
    },
    DeletedOnDisk,
}

#[derive(Debug, Error)]
pub enum FileSystemError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("File not found: {0}")]
    NotFound(PathBuf),

    #[error("Disk conflict: {0:?}")]
    Conflict(FileConflict),

    #[error("Watcher error: {0}")]
    WatcherError(String),
}

/// Compute a 64-bit content hash.
pub fn hash_content(content: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    content.hash(&mut hasher);
    hasher.finish()
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let h1 = (bytes[i + 1] as char).to_digit(16);
            let h2 = (bytes[i + 2] as char).to_digit(16);
            if let (Some(d1), Some(d2)) = (h1, h2) {
                out.push(((d1 << 4) | d2) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// RFC 3986 / RFC 8089 percent-encoding for URI path segments.
/// Preserves unreserved (`A-Za-z0-9-._~`), sub-delims (`!$&'()*+,;=`), `pchar` (`:@`), and `/`,
/// and percent-encodes spaces (`%20`), `#` (`%23`), `?` (`%3F`), `%` (`%25`), brackets,
/// control characters, and all non-ASCII UTF-8 bytes as uppercase `%XX`.
pub(crate) fn percent_encode_uri_path(input: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(input.len());
    for &b in input.as_bytes() {
        let keep = b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'-' | b'.'
                    | b'_'
                    | b'~'
                    | b'!'
                    | b'$'
                    | b'&'
                    | b'\''
                    | b'('
                    | b')'
                    | b'*'
                    | b'+'
                    | b','
                    | b';'
                    | b'='
                    | b':'
                    | b'@'
                    | b'/'
            );
        if keep {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0F) as usize] as char);
        }
    }
    out
}

/// Returns `true` if `uri` begins with the `file://` scheme (case-insensitive).
pub fn is_file_uri(uri: &str) -> bool {
    uri.len() >= 7 && uri[..7].eq_ignore_ascii_case("file://")
}

/// Strip Windows extended-length verbatim prefixes (`\\?\C:\...` -> `C:\...`,
/// `\\?\UNC\server\share\...` -> `\\server\share\...`). No-op on non-Windows.
#[cfg(windows)]
pub fn strip_windows_verbatim_prefix(path: PathBuf) -> PathBuf {
    use std::path::{Component, Prefix};
    let mut comps = path.components();
    let Some(Component::Prefix(prefix_comp)) = comps.next() else {
        return path;
    };
    let rest: PathBuf = comps.collect();
    match prefix_comp.kind() {
        Prefix::VerbatimDisk(drive) => {
            let mut out =
                std::ffi::OsString::from(format!("{}:", (drive as char).to_ascii_uppercase()));
            out.push(rest.as_os_str());
            PathBuf::from(out)
        }
        Prefix::VerbatimUNC(server, share) => {
            let mut out = std::ffi::OsString::from(r"\\");
            out.push(server);
            out.push(r"\");
            out.push(share);
            out.push(rest.as_os_str());
            PathBuf::from(out)
        }
        _ => path,
    }
}

/// No-op on non-Windows platforms.
#[cfg(not(windows))]
pub fn strip_windows_verbatim_prefix(path: PathBuf) -> PathBuf {
    path
}

#[cfg(windows)]
fn os_str_eq_ignore_ascii_case(a: &std::ffi::OsStr, b: &std::ffi::OsStr) -> bool {
    match (a.to_str(), b.to_str()) {
        (Some(sa), Some(sb)) => sa.eq_ignore_ascii_case(sb),
        _ => a == b,
    }
}

#[cfg(windows)]
fn components_equal_windows(a: &std::path::Component<'_>, b: &std::path::Component<'_>) -> bool {
    use std::path::{Component, Prefix};
    match (a, b) {
        (Component::Prefix(pa), Component::Prefix(pb)) => match (pa.kind(), pb.kind()) {
            (Prefix::Disk(da), Prefix::Disk(db)) => da.eq_ignore_ascii_case(&db),
            (Prefix::UNC(sa, sha), Prefix::UNC(sb, shb)) => {
                os_str_eq_ignore_ascii_case(sa, sb) && os_str_eq_ignore_ascii_case(sha, shb)
            }
            _ => os_str_eq_ignore_ascii_case(pa.as_os_str(), pb.as_os_str()),
        },
        (Component::RootDir, Component::RootDir)
        | (Component::CurDir, Component::CurDir)
        | (Component::ParentDir, Component::ParentDir) => true,
        (Component::Normal(na), Component::Normal(nb)) => os_str_eq_ignore_ascii_case(na, nb),
        _ => false,
    }
}

#[cfg(target_os = "macos")]
fn macos_private_alias_parts(path: &Path) -> Option<(&'static str, &Path)> {
    for (root, private_root) in [
        ("/var", "/private/var"),
        ("/tmp", "/private/tmp"),
        ("/etc", "/private/etc"),
    ] {
        if let Ok(rest) = path.strip_prefix(private_root) {
            return Some((root, rest));
        }
        if let Ok(rest) = path.strip_prefix(root) {
            return Some((root, rest));
        }
    }
    None
}

/// Strip `base` prefix from `path`, matching components case-insensitively and ignoring
/// `\\?\` verbatim prefixes on Windows, equating macOS system root symlinks (`/var`, `/tmp`,
/// `/etc` with `/private/...`), and performing exact prefix stripping on other Unix targets.
pub fn path_strip_prefix(path: &Path, base: &Path) -> Option<PathBuf> {
    #[cfg(windows)]
    {
        let norm_path = strip_windows_verbatim_prefix(path.to_path_buf());
        let norm_base = strip_windows_verbatim_prefix(base.to_path_buf());
        let p_comps: Vec<_> = norm_path.components().collect();
        let b_comps: Vec<_> = norm_base.components().collect();
        if b_comps.len() > p_comps.len() {
            return None;
        }
        if !b_comps
            .iter()
            .zip(p_comps.iter())
            .all(|(bc, pc)| components_equal_windows(bc, pc))
        {
            return None;
        }
        let mut rel = PathBuf::new();
        for c in &p_comps[b_comps.len()..] {
            rel.push(c.as_os_str());
        }
        Some(rel)
    }
    #[cfg(target_os = "macos")]
    {
        if let Ok(rel) = path.strip_prefix(base) {
            return Some(rel.to_path_buf());
        }
        match (
            macos_private_alias_parts(path),
            macos_private_alias_parts(base),
        ) {
            (Some((pr, p_rest)), Some((br, b_rest))) if pr == br => {
                p_rest.strip_prefix(b_rest).ok().map(Path::to_path_buf)
            }
            _ => None,
        }
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        path.strip_prefix(base).ok().map(Path::to_path_buf)
    }
}

/// Check whether `path` starts with `base` (case-insensitive & verbatim-normalized on Windows,
/// normalizing `/private/{var,tmp,etc}` aliases on macOS, exact on other Unix targets).
pub fn path_starts_with(path: &Path, base: &Path) -> bool {
    path_strip_prefix(path, base).is_some()
}

/// Check whether two paths refer to the same location (case-insensitive & verbatim-normalized
/// on Windows, equating macOS `/private/{var,tmp,etc}` root symlink aliases without filesystem
/// I/O so deleted-file paths still match, and exact component equality on other Unix targets).
pub fn paths_equivalent(a: &Path, b: &Path) -> bool {
    #[cfg(windows)]
    {
        let norm_a = strip_windows_verbatim_prefix(a.to_path_buf());
        let norm_b = strip_windows_verbatim_prefix(b.to_path_buf());
        let a_comps: Vec<_> = norm_a.components().collect();
        let b_comps: Vec<_> = norm_b.components().collect();
        a_comps.len() == b_comps.len()
            && a_comps
                .iter()
                .zip(b_comps.iter())
                .all(|(ac, bc)| components_equal_windows(ac, bc))
    }
    #[cfg(target_os = "macos")]
    {
        a == b
            || matches!(
                (macos_private_alias_parts(a), macos_private_alias_parts(b)),
                (Some((ar, a_rest)), Some((br, b_rest))) if ar == br && a_rest == b_rest
            )
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        a == b
    }
}

#[cfg(windows)]
fn normalize_windows_drive_str(raw: &str) -> PathBuf {
    let converted = raw.replace('/', "\\");
    if converted.len() == 2 {
        PathBuf::from(format!("{}\\", converted))
    } else {
        PathBuf::from(converted)
    }
}

#[cfg(windows)]
fn is_windows_drive_prefix(bytes: &[u8]) -> bool {
    bytes.len() >= 2
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes.len() == 2 || bytes[2] == b'/' || bytes[2] == b'\\')
}

/// Convert a `file://` URI (including RFC 8089 `file:///C:/...`, `file:///c%3A/...`,
/// `file://localhost/...`, Windows UNC `file://server/share/...`, and percent-encoded paths)
/// or a plain filesystem path into a `PathBuf`.
pub fn file_uri_to_path(uri_or_path: &str) -> PathBuf {
    if !is_file_uri(uri_or_path) {
        return PathBuf::from(uri_or_path);
    }
    let after_scheme = &uri_or_path[7..];

    // Check for empty authority (`file:///...`) or explicit `localhost` authority
    // (`file://localhost/...`), taking care NOT to strip hostnames like `localhostname`.
    let local_path_raw = if after_scheme.starts_with('/') {
        Some(after_scheme)
    } else if after_scheme.len() >= 9
        && after_scheme[..9].eq_ignore_ascii_case("localhost")
        && (after_scheme.len() == 9 || after_scheme.as_bytes()[9] == b'/')
    {
        let tail = &after_scheme[9..];
        Some(if tail.is_empty() { "/" } else { tail })
    } else {
        None
    };

    if let Some(raw) = local_path_raw {
        let decoded = percent_decode(raw);
        #[cfg(windows)]
        {
            let bytes = decoded.as_bytes();
            if bytes.len() >= 3 && bytes[0] == b'/' && is_windows_drive_prefix(&bytes[1..]) {
                return normalize_windows_drive_str(&decoded[1..]);
            }
            if decoded.starts_with("//") {
                return PathBuf::from(decoded.replace('/', "\\"));
            }
        }
        return PathBuf::from(decoded);
    }

    // Non-empty authority (e.g. UNC `file://server/share/...`) or legacy `file://C:\...`
    let decoded = percent_decode(after_scheme);
    #[cfg(windows)]
    {
        if is_windows_drive_prefix(decoded.as_bytes()) {
            return normalize_windows_drive_str(&decoded);
        }
        if decoded.contains('/') {
            return PathBuf::from(format!(r"\\{}", decoded.replace('/', "\\")));
        }
    }
    PathBuf::from(decoded)
}

/// Convert a filesystem `Path` into an RFC 8089 `file://` URI string with full percent-encoding.
pub fn path_to_file_uri(path: &Path) -> String {
    if let Some(s) = path.to_str() {
        if is_file_uri(s) {
            return s.to_string();
        }
        // Remote workspace paths already are `vscode-remote://` URIs.
        if s.starts_with("vscode-remote://") {
            return crate::workspace_fs::normalize_remote(path);
        }
    }
    let cleaned = strip_windows_verbatim_prefix(path.to_path_buf());
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        let raw = cleaned.to_string_lossy();
        if let Some(Component::Prefix(p)) = cleaned.components().next() {
            match p.kind() {
                Prefix::Disk(_) | Prefix::VerbatimDisk(_) => {
                    let slash = raw.replace('\\', "/");
                    return format!("file:///{}", percent_encode_uri_path(&slash));
                }
                Prefix::UNC(_, _) | Prefix::VerbatimUNC(_, _) => {
                    let trimmed = raw.trim_start_matches('\\').replace('\\', "/");
                    return format!("file://{}", percent_encode_uri_path(&trimmed));
                }
                _ => {}
            }
        }
        let slash = raw.replace('\\', "/");
        format!("file://{}", percent_encode_uri_path(&slash))
    }
    #[cfg(not(windows))]
    {
        format!(
            "file://{}",
            percent_encode_uri_path(&cleaned.to_string_lossy())
        )
    }
}

/// Follow symlink chains (up to 40 hops, guarding against cycles) so atomic saves write
/// through a symlink to its destination target rather than replacing the symlink itself
/// with a regular file. Works for both existing targets and dangling symlinks.
pub(crate) fn resolve_atomic_write_target(target: &Path) -> Result<PathBuf, std::io::Error> {
    const MAX_SYMLINK_HOPS: usize = 40;
    let mut current = target.to_path_buf();
    for _ in 0..MAX_SYMLINK_HOPS {
        match std::fs::symlink_metadata(&current) {
            Ok(meta) if meta.file_type().is_symlink() => {
                let link_target = std::fs::read_link(&current)?;
                current = if link_target.is_absolute() {
                    link_target
                } else {
                    current
                        .parent()
                        .filter(|p| !p.as_os_str().is_empty())
                        .unwrap_or_else(|| Path::new("."))
                        .join(link_target)
                };
            }
            Ok(_) => return Ok(current),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(current),
            Err(err) => return Err(err),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::InvalidInput,
        format!(
            "Too many levels of symbolic links while resolving '{}'",
            target.display()
        ),
    ))
}

/// Preserve existing file permissions/mode from `existing` onto `temp_path` before atomic rename.
#[cfg(unix)]
pub(crate) fn preserve_file_permissions(existing: &Path, temp_path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    if let Ok(meta) = std::fs::metadata(existing) {
        let mode = meta.permissions().mode();
        let _ = std::fs::set_permissions(temp_path, std::fs::Permissions::from_mode(mode));
    }
}

/// Preserve existing file permissions from `existing` onto `temp_path` on non-Unix platforms.
#[cfg(not(unix))]
pub(crate) fn preserve_file_permissions(_existing: &Path, _temp_path: &Path) {}

/// File system service offering async and sync file operations,
/// symlink- & permission-preserving atomic disk writes, conflict checks,
/// and OS Trash / Recycle Bin deletion (`files.enableTrash`).
#[derive(Clone)]
pub struct FileSystemService {
    pub on_did_change: Emitter<FileChangeEvent>,
    trash_backend: Arc<dyn TrashBackend>,
}

impl Default for FileSystemService {
    fn default() -> Self {
        Self::new()
    }
}

impl FileSystemService {
    pub fn new() -> Self {
        Self {
            on_did_change: Emitter::new(),
            trash_backend: Arc::new(OsTrashBackend),
        }
    }

    /// Construct a [`FileSystemService`] with a custom [`TrashBackend`] (e.g. [`MockTrashBackend`]
    /// for deterministic headless testing).
    pub fn with_trash_backend(trash_backend: Arc<dyn TrashBackend>) -> Self {
        Self {
            on_did_change: Emitter::new(),
            trash_backend,
        }
    }

    /// Read file content asynchronously as a UTF-8 String.
    pub async fn read_to_string<P: AsRef<Path>>(path: P) -> Result<String, FileSystemError> {
        let p = path.as_ref();
        if crate::workspace_fs::is_mounted_path(p) {
            return Self::read_to_string_sync(p);
        }
        if !p.exists() {
            return Err(FileSystemError::NotFound(p.to_path_buf()));
        }
        let content = tokio::fs::read_to_string(p).await?;
        Ok(content)
    }

    /// Read file content synchronously as a UTF-8 String.
    pub fn read_to_string_sync<P: AsRef<Path>>(path: P) -> Result<String, FileSystemError> {
        let p = path.as_ref();
        if crate::workspace_fs::is_mounted_path(p) {
            return crate::workspace_fs::read_to_string(p).map_err(|e| {
                if e.kind() == std::io::ErrorKind::NotFound {
                    FileSystemError::NotFound(p.to_path_buf())
                } else {
                    FileSystemError::Io(e)
                }
            });
        }
        if !p.exists() {
            return Err(FileSystemError::NotFound(p.to_path_buf()));
        }
        let content = std::fs::read_to_string(p)?;
        Ok(content)
    }

    /// Save content atomically using async `tokio::fs`, preserving symlinks (writing through
    /// to the resolved symlink target) and Unix file permissions/mode.
    pub async fn write_atomic<P: AsRef<Path>>(
        &self,
        path: P,
        content: &str,
    ) -> Result<FileMetadata, FileSystemError> {
        let target = path.as_ref();
        if crate::workspace_fs::is_mounted_path(target) {
            return self.write_atomic_sync(target, content);
        }
        let resolved_target = resolve_atomic_write_target(target)?;
        let parent = match resolved_target.parent() {
            Some(p) if !p.as_os_str().is_empty() => p,
            _ => Path::new("."),
        };
        if parent != Path::new(".") {
            tokio::fs::create_dir_all(parent).await?;
        }

        let file_stem = resolved_target
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("document");
        let temp_file_name = format!(".{}.tmp.{}", file_stem, uuid::Uuid::new_v4().simple());
        let temp_path = parent.join(temp_file_name);

        let write_result: Result<(), std::io::Error> = async {
            let mut file = tokio::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temp_path)
                .await?;
            file.write_all(content.as_bytes()).await?;
            file.flush().await?;
            file.sync_all().await?;
            Ok(())
        }
        .await;

        if let Err(e) = write_result {
            let _ = tokio::fs::remove_file(&temp_path).await;
            return Err(FileSystemError::Io(e));
        }

        preserve_file_permissions(&resolved_target, &temp_path);

        if let Err(e) = tokio::fs::rename(&temp_path, &resolved_target).await {
            let _ = tokio::fs::remove_file(&temp_path).await;
            return Err(FileSystemError::Io(e));
        }

        let metadata = Self::compute_metadata(target, content)?;
        self.on_did_change.fire(FileChangeEvent {
            path: target.to_path_buf(),
            change_type: FileChangeType::Changed,
        });

        Ok(metadata)
    }

    /// Save content atomically using synchronous `std::fs`, preserving symlinks (writing
    /// through to the resolved symlink target) and Unix file permissions/mode.
    pub fn write_atomic_sync<P: AsRef<Path>>(
        &self,
        path: P,
        content: &str,
    ) -> Result<FileMetadata, FileSystemError> {
        use std::io::Write;

        let target = path.as_ref();
        if crate::workspace_fs::is_mounted_path(target) {
            crate::workspace_fs::write(target, content.as_bytes())?;
            let metadata = Self::compute_metadata(target, content)?;
            self.on_did_change.fire(FileChangeEvent {
                path: target.to_path_buf(),
                change_type: FileChangeType::Changed,
            });
            return Ok(metadata);
        }
        let resolved_target = resolve_atomic_write_target(target)?;
        let parent = match resolved_target.parent() {
            Some(p) if !p.as_os_str().is_empty() => p,
            _ => Path::new("."),
        };
        if parent != Path::new(".") {
            std::fs::create_dir_all(parent)?;
        }

        let file_stem = resolved_target
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("document");
        let temp_file_name = format!(".{}.tmp.{}", file_stem, uuid::Uuid::new_v4().simple());
        let temp_path = parent.join(temp_file_name);

        let write_res = (|| -> Result<(), std::io::Error> {
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temp_path)?;
            file.write_all(content.as_bytes())?;
            file.flush()?;
            file.sync_all()?;
            Ok(())
        })();

        if let Err(e) = write_res {
            let _ = std::fs::remove_file(&temp_path);
            return Err(FileSystemError::Io(e));
        }

        preserve_file_permissions(&resolved_target, &temp_path);

        if let Err(e) = std::fs::rename(&temp_path, &resolved_target) {
            let _ = std::fs::remove_file(&temp_path);
            return Err(FileSystemError::Io(e));
        }

        let metadata = Self::compute_metadata(target, content)?;
        self.on_did_change.fire(FileChangeEvent {
            path: target.to_path_buf(),
            change_type: FileChangeType::Changed,
        });

        Ok(metadata)
    }

    /// Delete a file or directory, moving it to OS Trash / Recycle Bin when `use_trash` is `true`
    /// or deleting permanently when `use_trash` is `false`.
    pub fn delete_path<P: AsRef<Path>>(
        &self,
        path: P,
        use_trash: bool,
    ) -> Result<(), FileSystemError> {
        let target = path.as_ref();
        if crate::workspace_fs::is_mounted_path(target) {
            let meta = crate::workspace_fs::metadata(target).map_err(|e| {
                if e.kind() == std::io::ErrorKind::NotFound {
                    FileSystemError::NotFound(target.to_path_buf())
                } else {
                    FileSystemError::Io(e)
                }
            })?;
            if meta.is_dir() {
                crate::workspace_fs::remove_dir_all(target)?;
            } else {
                crate::workspace_fs::remove_file(target)?;
            }
            self.on_did_change.fire(FileChangeEvent {
                path: target.to_path_buf(),
                change_type: FileChangeType::Deleted,
            });
            return Ok(());
        }

        if use_trash {
            self.trash_backend.move_to_trash(target)?;
        } else {
            trash::permanent_delete(target)?;
        }

        self.on_did_change.fire(FileChangeEvent {
            path: target.to_path_buf(),
            change_type: FileChangeType::Deleted,
        });
        Ok(())
    }

    /// Delete a file or directory using OS Trash when `use_trash` is `true`, gracefully falling
    /// back to permanent delete if OS Trash fails (for example on an unsupported filesystem).
    /// Returns `Ok(true)` if moved to trash, `Ok(false)` if permanently deleted.
    pub fn delete_path_with_fallback<P: AsRef<Path>>(
        &self,
        path: P,
        use_trash: bool,
    ) -> Result<bool, FileSystemError> {
        let target = path.as_ref();
        if !use_trash || crate::workspace_fs::is_mounted_path(target) {
            self.delete_path(target, false)?;
            return Ok(false);
        }
        match self.delete_path(target, true) {
            Ok(()) => Ok(true),
            Err(FileSystemError::NotFound(p)) => Err(FileSystemError::NotFound(p)),
            Err(_) => {
                self.delete_path(target, false)?;
                Ok(false)
            }
        }
    }

    /// Delete a file or directory respecting `files.enableTrash` from `config` (defaults to `true`).
    pub fn delete_path_with_config<P: AsRef<Path>>(
        &self,
        path: P,
        config: &crate::configuration::ConfigurationService,
    ) -> Result<(), FileSystemError> {
        let target = path.as_ref();
        let enable_trash = config
            .get_for_resource::<bool>("files.enableTrash", Some(target))
            .unwrap_or(true);
        self.delete_path(target, enable_trash)
    }

    /// Compute file metadata (path, mtime, size, content hash).
    pub fn compute_metadata<P: AsRef<Path>>(
        path: P,
        content: &str,
    ) -> Result<FileMetadata, FileSystemError> {
        let target = path.as_ref();
        let (mtime, size) = if crate::workspace_fs::is_mounted_path(target) {
            let meta = crate::workspace_fs::metadata(target)?;
            (meta.modified.unwrap_or(SystemTime::UNIX_EPOCH), meta.len)
        } else {
            let meta = std::fs::metadata(target)?;
            (meta.modified().unwrap_or(SystemTime::UNIX_EPOCH), meta.len())
        };
        let hash = hash_content(content);

        Ok(FileMetadata {
            path: target.to_path_buf(),
            mtime,
            size,
            hash,
        })
    }

    /// Check if target file on disk differs from the expected metadata.
    pub fn check_conflict<P: AsRef<Path>>(
        &self,
        path: P,
        expected: &FileMetadata,
    ) -> Result<Option<FileConflict>, FileSystemError> {
        let target = path.as_ref();
        if !crate::workspace_fs::exists(target) {
            return Ok(Some(FileConflict::DeletedOnDisk));
        }

        let meta = crate::workspace_fs::metadata(target)?;
        let disk_mtime = meta.modified.unwrap_or(SystemTime::UNIX_EPOCH);
        let disk_size = meta.len;

        if disk_mtime != expected.mtime || disk_size != expected.size {
            let disk_content = crate::workspace_fs::read_to_string(target)?;
            let disk_hash = hash_content(&disk_content);
            if disk_hash != expected.hash {
                return Ok(Some(FileConflict::ModifiedOnDisk {
                    expected_mtime: expected.mtime,
                    disk_mtime,
                    expected_hash: expected.hash,
                    disk_hash,
                }));
            }
        }

        Ok(None)
    }
}

/// Configuration for [`FileSystemWatcher`] controlling debouncing, `files.watcherExclude`
/// glob filtering, and polling fallback behavior.
#[derive(Debug, Clone)]
pub struct FileSystemWatcherConfig {
    /// Event coalescing / debounce window.
    pub debounce: Duration,
    /// Scan interval when operating in polling fallback mode.
    pub poll_interval: Duration,
    /// When `true`, skip OS native watcher and start directly in polling fallback mode.
    pub force_polling: bool,
    /// Active `files.watcherExclude` glob patterns.
    pub exclude_patterns: Vec<String>,
}

impl Default for FileSystemWatcherConfig {
    fn default() -> Self {
        Self {
            debounce: Duration::from_millis(40),
            poll_interval: Duration::from_millis(250),
            force_polling: false,
            exclude_patterns: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PollEntryMeta {
    mtime: Option<SystemTime>,
    len: u64,
    is_dir: bool,
}

struct PollSnapshotState {
    snapshot: Option<HashMap<PathBuf, PollEntryMeta>>,
    last_poll_at: Instant,
    generation: u64,
}

fn coalesce_change(prev: FileChangeType, next: FileChangeType) -> Option<FileChangeType> {
    match (prev, next) {
        (FileChangeType::Created, FileChangeType::Changed) => Some(FileChangeType::Created),
        (FileChangeType::Created, FileChangeType::Deleted) => None,
        (FileChangeType::Deleted, FileChangeType::Created) => Some(FileChangeType::Changed),
        (_, other) => Some(other),
    }
}

#[derive(Debug, Clone)]
struct WatchedRoot {
    path: PathBuf,
    canonical: Option<PathBuf>,
    recursive: bool,
}

fn watched_root_matches_exact(a: &Path, b: &Path) -> bool {
    #[cfg(windows)]
    {
        paths_equivalent(a, b)
    }
    #[cfg(not(windows))]
    {
        a == b
    }
}

fn watched_root_strip_prefix_exact(path: &Path, base: &Path) -> Option<PathBuf> {
    #[cfg(windows)]
    {
        path_strip_prefix(path, base)
    }
    #[cfg(not(windows))]
    {
        path.strip_prefix(base).ok().map(Path::to_path_buf)
    }
}

/// Remap canonicalized OS watcher paths (such as macOS FSEvents emitting `/private/var/...`
/// for a watched `/var/...` directory, or any symlinked workspace root) back onto the caller's
/// original watched root. Uses canonical roots captured at `watch()` time so deleted-file
/// events remap accurately without filesystem I/O.
fn remap_watched_path(path: PathBuf, roots: &[WatchedRoot]) -> PathBuf {
    let cleaned = strip_windows_verbatim_prefix(path);
    if roots
        .iter()
        .any(|r| watched_root_strip_prefix_exact(&cleaned, &r.path).is_some())
    {
        return cleaned;
    }
    let mut best: Option<(usize, PathBuf)> = None;
    for root in roots {
        let Some(canon) = root.canonical.as_deref() else {
            continue;
        };
        if let Some(rel) = watched_root_strip_prefix_exact(&cleaned, canon) {
            let depth = canon.components().count();
            if best.as_ref().is_none_or(|(best_d, _)| depth > *best_d) {
                let mapped = if rel.as_os_str().is_empty() {
                    root.path.clone()
                } else {
                    root.path.join(rel)
                };
                best = Some((depth, mapped));
            }
        }
    }
    best.map_or(cleaned, |(_, mapped)| mapped)
}

fn is_covered_by_roots(path: &Path, roots: &[WatchedRoot]) -> bool {
    roots.iter().any(|root| {
        watched_root_strip_prefix_exact(path, &root.path).is_some_and(|rel| {
            !rel.as_os_str().is_empty() && (root.recursive || rel.components().count() == 1)
        })
    })
}

fn snapshot_watched_roots(
    roots: &[WatchedRoot],
    exclude_patterns: &[String],
) -> HashMap<PathBuf, PollEntryMeta> {
    let mut out = HashMap::new();
    let root_refs: Vec<&Path> = roots.iter().map(|r| r.path.as_path()).collect();
    for root in roots {
        scan_poll_dir(
            &root.path,
            root.recursive,
            &root_refs,
            exclude_patterns,
            &mut out,
        );
    }
    out
}

fn scan_poll_dir(
    dir: &Path,
    recursive: bool,
    roots: &[&Path],
    exclude_patterns: &[String],
    out: &mut HashMap<PathBuf, PollEntryMeta>,
) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path_matches_any_glob(&path, roots, exclude_patterns) {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let is_dir = meta.is_dir();
        out.insert(
            path.clone(),
            PollEntryMeta {
                mtime: meta.modified().ok(),
                len: meta.len(),
                is_dir,
            },
        );
        if is_dir && recursive {
            scan_poll_dir(&path, true, roots, exclude_patterns, out);
        }
    }
}

/// Filesystem watcher backed by `notify::RecommendedWatcher` with `files.watcherExclude`
/// glob filtering, event debouncing/coalescing, and automatic directory-pruning polling fallback.
/// Emits granular VS Code-style `on_did_create`, `on_did_change`, `on_did_delete` events.
pub struct FileSystemWatcher {
    watcher: Option<RecommendedWatcher>,
    watched_roots: Arc<RwLock<Vec<WatchedRoot>>>,
    exclude_patterns: Arc<RwLock<Vec<String>>>,
    poll_state: Arc<Mutex<PollSnapshotState>>,
    using_polling: Arc<AtomicBool>,
    stop_flag: Arc<AtomicBool>,
    pub on_did_create: Emitter<PathBuf>,
    pub on_did_change: Emitter<PathBuf>,
    pub on_did_delete: Emitter<PathBuf>,
    pub on_any_event: Emitter<FileChangeEvent>,
    _worker_thread: Option<std::thread::JoinHandle<()>>,
}

impl FileSystemWatcher {
    pub fn new() -> Result<Self, FileSystemError> {
        Self::with_config(FileSystemWatcherConfig::default())
    }

    /// Create a [`FileSystemWatcher`] configured with custom debounce, `files.watcherExclude`
    /// globs, and polling fallback settings. Automatically degrades to polling mode if the
    /// native OS watcher cannot be initialized.
    pub fn with_config(config: FileSystemWatcherConfig) -> Result<Self, FileSystemError> {
        let (tx, rx) = mpsc::channel();
        let watched_roots: Arc<RwLock<Vec<WatchedRoot>>> = Arc::new(RwLock::new(Vec::new()));
        let exclude_patterns: Arc<RwLock<Vec<String>>> =
            Arc::new(RwLock::new(config.exclude_patterns));
        let poll_state = Arc::new(Mutex::new(PollSnapshotState {
            snapshot: None,
            last_poll_at: Instant::now(),
            generation: 0,
        }));
        let stop_flag = Arc::new(AtomicBool::new(false));

        let (watcher, initial_polling) = if config.force_polling {
            (None, true)
        } else {
            let tx_clone = tx.clone();
            match RecommendedWatcher::new(
                move |res| {
                    let _ = tx_clone.send(res);
                },
                notify::Config::default(),
            ) {
                Ok(w) => (Some(w), false),
                Err(_) => (None, true),
            }
        };
        drop(tx);

        let using_polling = Arc::new(AtomicBool::new(initial_polling));

        let on_did_create = Emitter::new();
        let on_did_change = Emitter::new();
        let on_did_delete = Emitter::new();
        let on_any_event = Emitter::new();

        let create_emitter = on_did_create.clone();
        let change_emitter = on_did_change.clone();
        let delete_emitter = on_did_delete.clone();
        let any_emitter = on_any_event.clone();
        let roots_bg = Arc::clone(&watched_roots);
        let excludes_bg = Arc::clone(&exclude_patterns);
        let poll_state_bg = Arc::clone(&poll_state);
        let polling_bg = Arc::clone(&using_polling);
        let stop_bg = Arc::clone(&stop_flag);
        let debounce = config.debounce;
        let poll_interval = config.poll_interval.max(Duration::from_millis(20));

        let worker = std::thread::Builder::new()
            .name("rustcode-fs-watcher".to_string())
            .spawn(move || {
                let mut pending: HashMap<PathBuf, (FileChangeType, Instant)> = HashMap::new();
                let tick = debounce
                    .min(poll_interval)
                    .min(Duration::from_millis(20))
                    .max(Duration::from_millis(5));

                let enqueue_event = |path: PathBuf,
                                         change_type: FileChangeType,
                                         pending: &mut HashMap<PathBuf, (FileChangeType, Instant)>| {
                    let excludes = excludes_bg.read();
                    let roots = roots_bg.read();
                    let path = remap_watched_path(path, &roots);
                    let root_refs: Vec<&Path> = roots.iter().map(|r| r.path.as_path()).collect();
                    if path_matches_any_glob(&path, &root_refs, &excludes) {
                        return;
                    }
                    drop(roots);
                    drop(excludes);

                    let now = Instant::now();
                    if let Some((existing_kind, _)) = pending.get(&path).copied() {
                        match coalesce_change(existing_kind, change_type) {
                            Some(merged) => {
                                pending.insert(path, (merged, now));
                            }
                            None => {
                                pending.remove(&path);
                            }
                        }
                    } else {
                        pending.insert(path, (change_type, now));
                    }
                };

                loop {
                    if stop_bg.load(Ordering::SeqCst) {
                        break;
                    }

                    match rx.recv_timeout(tick) {
                        Ok(Ok(event)) => {
                            let kind = match event.kind {
                                EventKind::Create(_) => Some(FileChangeType::Created),
                                EventKind::Modify(_) => Some(FileChangeType::Changed),
                                EventKind::Remove(_) => Some(FileChangeType::Deleted),
                                _ => None,
                            };
                            if let Some(change_type) = kind {
                                for path in event.paths {
                                    enqueue_event(path, change_type, &mut pending);
                                }
                            }
                        }
                        Ok(Err(_)) => {}
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                        Err(mpsc::RecvTimeoutError::Disconnected) => {
                            if !polling_bg.load(Ordering::SeqCst) {
                                break;
                            }
                            std::thread::sleep(tick);
                        }
                    }

                    // Polling fallback loop when native OS watcher is unavailable or disabled.
                    if polling_bg.load(Ordering::SeqCst) {
                        let now = Instant::now();
                        let poll_job = {
                            let roots = roots_bg.read();
                            let ps = poll_state_bg.lock();
                            let has_snapshot = ps.snapshot.is_some();
                            if (!has_snapshot && !roots.is_empty())
                                || (has_snapshot
                                    && now.duration_since(ps.last_poll_at) >= poll_interval)
                            {
                                Some((roots.clone(), has_snapshot, ps.generation))
                            } else {
                                None
                            }
                        };
                        if let Some((roots, has_snapshot, start_gen)) = poll_job {
                            let excludes = excludes_bg.read().clone();
                            if has_snapshot {
                                let next_snap = snapshot_watched_roots(&roots, &excludes);
                                let diffs = {
                                    let mut ps = poll_state_bg.lock();
                                    let mut changes = Vec::new();
                                    if ps.generation == start_gen {
                                        if let Some(ref prev_snap) = ps.snapshot {
                                            for (p, meta) in &next_snap {
                                                match prev_snap.get(p) {
                                                    None => {
                                                        changes.push((
                                                            p.clone(),
                                                            FileChangeType::Created,
                                                        ));
                                                    }
                                                    Some(old_meta) if old_meta != meta => {
                                                        changes.push((
                                                            p.clone(),
                                                            FileChangeType::Changed,
                                                        ));
                                                    }
                                                    _ => {}
                                                }
                                            }
                                            for p in prev_snap.keys() {
                                                if !next_snap.contains_key(p) {
                                                    changes
                                                        .push((p.clone(), FileChangeType::Deleted));
                                                }
                                            }
                                        }
                                        ps.snapshot = Some(next_snap);
                                        ps.last_poll_at = Instant::now();
                                    }
                                    changes
                                };
                                for (p, kind) in diffs {
                                    enqueue_event(p, kind, &mut pending);
                                }
                            } else {
                                let snap = snapshot_watched_roots(&roots, &excludes);
                                let mut ps = poll_state_bg.lock();
                                if ps.snapshot.is_none() && ps.generation == start_gen {
                                    ps.snapshot = Some(snap);
                                    ps.last_poll_at = Instant::now();
                                }
                            }
                        }
                    }

                    // Flush debounced events whose quiet window has elapsed.
                    let now = Instant::now();
                    let ready: Vec<(PathBuf, FileChangeType)> = pending
                        .iter()
                        .filter(|(_, (_, ts))| now.duration_since(*ts) >= debounce)
                        .map(|(path, (kind, _))| (path.clone(), *kind))
                        .collect();

                    for (path, change_type) in ready {
                        pending.remove(&path);
                        match change_type {
                            FileChangeType::Created => create_emitter.fire(path.clone()),
                            FileChangeType::Changed => change_emitter.fire(path.clone()),
                            FileChangeType::Deleted => delete_emitter.fire(path.clone()),
                        }
                        any_emitter.fire(FileChangeEvent { path, change_type });
                    }
                }
            })
            .map_err(|e| FileSystemError::WatcherError(e.to_string()))?;

        Ok(Self {
            watcher,
            watched_roots,
            exclude_patterns,
            poll_state,
            using_polling,
            stop_flag,
            on_did_create,
            on_did_change,
            on_did_delete,
            on_any_event,
            _worker_thread: Some(worker),
        })
    }

    /// Update active `files.watcherExclude` glob patterns dynamically.
    pub fn set_exclude_patterns(&self, patterns: Vec<String>) {
        *self.exclude_patterns.write() = patterns;
    }

    /// Read active `files.watcherExclude` glob patterns from [`ConfigurationService`].
    pub fn set_exclude_from_config(&self, config: &crate::configuration::ConfigurationService) {
        let patterns = config
            .get_value("files.watcherExclude")
            .map(|v| extract_enabled_globs(&v))
            .unwrap_or_default();
        self.set_exclude_patterns(patterns);
    }

    /// Check whether `path` is currently filtered out by `files.watcherExclude`.
    pub fn is_excluded(&self, path: &Path) -> bool {
        let excludes = self.exclude_patterns.read();
        let roots = self.watched_roots.read();
        let mapped = remap_watched_path(path.to_path_buf(), &roots);
        let root_refs: Vec<&Path> = roots.iter().map(|r| r.path.as_path()).collect();
        path_matches_any_glob(&mapped, &root_refs, &excludes)
    }

    /// Return `true` when this watcher is running in polling fallback mode.
    pub fn is_using_polling(&self) -> bool {
        self.using_polling.load(Ordering::SeqCst)
    }

    fn seed_full_poll_snapshot(&self) {
        let excludes = self.exclude_patterns.read().clone();
        let roots = self.watched_roots.read().clone();
        if roots.is_empty() {
            return;
        }
        let snap = snapshot_watched_roots(&roots, &excludes);
        let mut ps = self.poll_state.lock();
        ps.snapshot = Some(snap);
        ps.last_poll_at = Instant::now();
        ps.generation = ps.generation.wrapping_add(1);
    }

    /// Explicitly switch to polling fallback mode (dropping any native OS watcher handles).
    pub fn enable_polling_fallback(&mut self) {
        let needs_seed = self.poll_state.lock().snapshot.is_none();
        if needs_seed {
            self.seed_full_poll_snapshot();
        }
        // Set `using_polling` before dropping `self.watcher` so the worker thread cannot exit
        // on `RecvTimeoutError::Disconnected` while transitioning into polling mode.
        self.using_polling.store(true, Ordering::SeqCst);
        self.watcher.take();
    }

    pub fn watch<P: AsRef<Path>>(&mut self, path: P, recursive: bool) -> Result<(), FileSystemError> {
        let p = strip_windows_verbatim_prefix(path.as_ref().to_path_buf());
        let mode = if recursive {
            RecursiveMode::Recursive
        } else {
            RecursiveMode::NonRecursive
        };
        let canonical = std::fs::canonicalize(&p)
            .ok()
            .map(strip_windows_verbatim_prefix)
            .filter(|c| !watched_root_matches_exact(c, &p));
        let new_root = WatchedRoot {
            path: p.clone(),
            canonical,
            recursive,
        };
        if self.using_polling.load(Ordering::SeqCst) {
            let excludes = self.exclude_patterns.read().clone();
            let (candidate_roots, needs_full) = {
                let roots = self.watched_roots.read();
                let ps = self.poll_state.lock();
                let mut candidate = roots.clone();
                candidate.retain(|existing| !watched_root_matches_exact(&existing.path, &p));
                candidate.push(new_root.clone());
                (candidate, ps.snapshot.is_none())
            };
            let scanned = if needs_full {
                snapshot_watched_roots(&candidate_roots, &excludes)
            } else {
                let root_refs: Vec<&Path> =
                    candidate_roots.iter().map(|r| r.path.as_path()).collect();
                let mut added = HashMap::new();
                scan_poll_dir(&p, recursive, &root_refs, &excludes, &mut added);
                added
            };
            let mut roots = self.watched_roots.write();
            let mut ps = self.poll_state.lock();
            roots.retain(|existing| !watched_root_matches_exact(&existing.path, &p));
            roots.push(new_root);
            if let Some(snap) = ps.snapshot.as_mut() {
                snap.retain(|existing, _| is_covered_by_roots(existing, &roots));
                for (path, meta) in scanned {
                    snap.entry(path).or_insert(meta);
                }
            } else {
                ps.snapshot = Some(scanned);
                ps.last_poll_at = Instant::now();
            }
            ps.generation = ps.generation.wrapping_add(1);
            return Ok(());
        }
        let previous = {
            let mut roots = self.watched_roots.write();
            let prev = roots
                .iter()
                .position(|existing| watched_root_matches_exact(&existing.path, &p))
                .map(|idx| roots.remove(idx));
            roots.push(new_root);
            prev
        };
        if let Some(Err(err)) = self.watcher.as_mut().map(|w| w.watch(&p, mode)) {
            // If native watch fails (e.g. inotify ENOSPC / unsupported network share) on an
            // existing path, seamlessly degrade to polling fallback instead of failing hard.
            if p.exists() {
                self.seed_full_poll_snapshot();
                self.using_polling.store(true, Ordering::SeqCst);
                self.watcher.take();
            } else {
                let mut roots = self.watched_roots.write();
                roots.retain(|existing| !watched_root_matches_exact(&existing.path, &p));
                if let Some(prev) = previous {
                    roots.push(prev);
                }
                return Err(FileSystemError::WatcherError(err.to_string()));
            }
        }
        Ok(())
    }

    pub fn unwatch<P: AsRef<Path>>(&mut self, path: P) -> Result<(), FileSystemError> {
        let p = strip_windows_verbatim_prefix(path.as_ref().to_path_buf());
        if let Some(w) = self.watcher.as_mut() {
            w.unwatch(&p)
                .map_err(|e| FileSystemError::WatcherError(e.to_string()))?;
        }
        let mut roots = self.watched_roots.write();
        roots.retain(|existing| !watched_root_matches_exact(&existing.path, &p));
        if self.using_polling.load(Ordering::SeqCst) {
            let mut ps = self.poll_state.lock();
            if roots.is_empty() {
                ps.snapshot = None;
            } else if let Some(ref mut snap) = ps.snapshot {
                snap.retain(|existing, _| is_covered_by_roots(existing, &roots));
            }
            ps.generation = ps.generation.wrapping_add(1);
        }
        Ok(())
    }
}

impl Disposable for FileSystemWatcher {
    fn dispose(&mut self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        self.watcher.take();
        if let Some(handle) = self._worker_thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for FileSystemWatcher {
    fn drop(&mut self) {
        self.dispose();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_sync_atomic_write_and_read() {
        let tmp_dir =
            std::env::temp_dir().join(format!("rustcode_test_{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&tmp_dir).unwrap();
        let file_path = tmp_dir.join("sample.txt");

        let fs = FileSystemService::new();
        let text = "Hello Atomic World!\nSecond Line";

        let meta = fs.write_atomic_sync(&file_path, text).unwrap();
        assert_eq!(meta.path, file_path);
        assert_eq!(meta.size, text.len() as u64);
        assert_eq!(meta.hash, hash_content(text));

        let read = FileSystemService::read_to_string_sync(&file_path).unwrap();
        assert_eq!(read, text);

        let conflict = fs.check_conflict(&file_path, &meta).unwrap();
        assert_eq!(conflict, None);

        std::fs::write(&file_path, "Modified outside editor!").unwrap();
        let conflict2 = fs.check_conflict(&file_path, &meta).unwrap();
        assert!(matches!(
            conflict2,
            Some(FileConflict::ModifiedOnDisk { .. })
        ));

        std::fs::remove_file(&file_path).unwrap();
        let conflict3 = fs.check_conflict(&file_path, &meta).unwrap();
        assert_eq!(conflict3, Some(FileConflict::DeletedOnDisk));

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[tokio::test]
    async fn test_async_atomic_write_and_read() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "rustcode_async_test_{}",
            uuid::Uuid::new_v4().simple()
        ));
        tokio::fs::create_dir_all(&tmp_dir).await.unwrap();
        let file_path = tmp_dir.join("async_sample.rs");

        let fs = FileSystemService::new();
        let text = "fn main() {\n    println!(\"Async rustcode\");\n}\n";

        let meta = fs.write_atomic(&file_path, text).await.unwrap();
        assert_eq!(meta.size, text.len() as u64);

        let read = FileSystemService::read_to_string(&file_path).await.unwrap();
        assert_eq!(read, text);

        let _ = tokio::fs::remove_dir_all(&tmp_dir).await;
    }

    #[test]
    fn test_filesystem_watcher_events() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "rustcode_watch_test_{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&tmp_dir).unwrap();
        let test_file = tmp_dir.join("watched.txt");

        let mut watcher = FileSystemWatcher::new().unwrap();
        watcher.watch(&tmp_dir, true).unwrap();

        let events = Arc::new(parking_lot::Mutex::new(Vec::<FileChangeEvent>::new()));
        let events_bg = Arc::clone(&events);

        let _sub = watcher.on_any_event.event().attach(move |ev| {
            events_bg.lock().push(ev.clone());
        });

        std::fs::write(&test_file, "init").unwrap();
        // Wait for the initial event before removing the file so slow OS watcher delivery
        // (e.g. macOS FSEvents under CI load) cannot coalesce Created + Deleted into None.
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && events.lock().is_empty() {
            std::thread::sleep(Duration::from_millis(25));
        }

        let after_init = events.lock().len();
        std::fs::write(&test_file, "updated content").unwrap();
        let update_deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < update_deadline && events.lock().len() == after_init {
            std::thread::sleep(Duration::from_millis(25));
        }

        let after_update = events.lock().len();
        std::fs::remove_file(&test_file).unwrap();
        let remove_deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < remove_deadline && events.lock().len() == after_update {
            std::thread::sleep(Duration::from_millis(25));
        }

        let captured = events.lock().clone();
        assert!(
            !captured.is_empty(),
            "expected native watcher to emit at least one event within deadline"
        );
        #[cfg(unix)]
        assert!(
            captured.iter().all(|ev| ev.path.starts_with(&tmp_dir)),
            "watcher events should preserve original watched root {}: {captured:?}",
            tmp_dir.display()
        );

        watcher.dispose();
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn test_watcher_remaps_canonical_and_symlinked_roots() {
        let outer = PathBuf::from("/var/folders/demo/T/ws");
        let outer_canon = PathBuf::from("/private/var/folders/demo/T/ws");
        let nested = outer.join("linked_sub");
        let nested_canon = outer_canon.join("real_sub");
        let roots = vec![
            WatchedRoot {
                path: outer.clone(),
                canonical: Some(outer_canon.clone()),
                recursive: true,
            },
            WatchedRoot {
                path: nested.clone(),
                canonical: Some(nested_canon.clone()),
                recursive: true,
            },
        ];

        // Canonicalized child (including deleted paths not present on disk) maps back to outer root.
        assert_eq!(
            remap_watched_path(outer_canon.join("deleted.rs"), &roots),
            outer.join("deleted.rs")
        );
        // Root directory itself maps cleanly without trailing components.
        assert_eq!(remap_watched_path(outer_canon, &roots), outer);
        // Deepest matching canonical root wins for nested symlinked roots.
        assert_eq!(
            remap_watched_path(nested_canon.join("mod.rs"), &roots),
            nested.join("mod.rs")
        );
        // Paths already under the caller's watched root pass through verbatim.
        assert_eq!(
            remap_watched_path(outer.join("keep.rs"), &roots),
            outer.join("keep.rs")
        );

        #[cfg(target_os = "macos")]
        {
            assert!(paths_equivalent(
                Path::new("/var/folders/xx/T/settings.json"),
                Path::new("/private/var/folders/xx/T/settings.json")
            ));
            assert!(paths_equivalent(Path::new("/tmp"), Path::new("/private/tmp")));
            assert!(paths_equivalent(
                Path::new("/etc/hosts"),
                Path::new("/private/etc/hosts")
            ));
            assert!(!paths_equivalent(
                Path::new("/variable/a"),
                Path::new("/private/variable/a")
            ));
            assert!(path_starts_with(
                Path::new("/private/var/folders/xx/T/ws/src/lib.rs"),
                Path::new("/var/folders/xx/T/ws")
            ));
            assert_eq!(
                path_strip_prefix(
                    Path::new("/private/var/folders/xx/T/ws/src/lib.rs"),
                    Path::new("/var/folders/xx/T/ws")
                ),
                Some(PathBuf::from("src/lib.rs"))
            );
        }
    }

    #[test]
    fn test_watcher_exclude_globs_debounce_and_polling_fallback() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "rustcode_poll_watch_{}",
            uuid::Uuid::new_v4().simple()
        ));
        let ignored_dir = tmp_dir.join("node_modules").join("pkg");
        let src_dir = tmp_dir.join("src");
        std::fs::create_dir_all(&ignored_dir).unwrap();
        std::fs::create_dir_all(&src_dir).unwrap();

        let cfg = crate::configuration::ConfigurationService::new();
        let mut watcher = FileSystemWatcher::with_config(FileSystemWatcherConfig {
            debounce: Duration::from_millis(30),
            poll_interval: Duration::from_millis(40),
            force_polling: true,
            exclude_patterns: Vec::new(),
        })
        .unwrap();
        assert!(watcher.is_using_polling());
        watcher.set_exclude_from_config(&cfg);
        watcher.watch(&tmp_dir, true).unwrap();

        // Glob exclusion checks
        assert!(watcher.is_excluded(&ignored_dir.join("index.js")));
        assert!(watcher.is_excluded(&tmp_dir.join("target").join("debug").join("app")));
        assert!(!watcher.is_excluded(&src_dir.join("main.rs")));

        let events = Arc::new(parking_lot::Mutex::new(Vec::<FileChangeEvent>::new()));
        let events_bg = Arc::clone(&events);
        let _sub = watcher.on_any_event.event().attach(move |ev| {
            events_bg.lock().push(ev.clone());
        });

        // Write immediately after `watch()` returns (no blind sleep): polling mode must seed
        // its baseline snapshot synchronously during `watch()`.
        // Write inside excluded node_modules -> must NOT fire
        std::fs::write(ignored_dir.join("ignored.js"), "ignored").unwrap();
        // Write inside watched src -> MUST fire
        let src_file = src_dir.join("main.rs");
        std::fs::write(&src_file, "fn main() {}").unwrap();

        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if events
                .lock()
                .iter()
                .any(|e| paths_equivalent(&e.path, &src_file))
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }

        let captured = events.lock().clone();
        assert!(
            captured
                .iter()
                .any(|e| paths_equivalent(&e.path, &src_file)
                    && e.change_type == FileChangeType::Created),
            "expected polling fallback to report Created for src/main.rs, got: {captured:?}"
        );
        assert!(
            !captured
                .iter()
                .any(|e| e.path.to_string_lossy().contains("ignored.js")),
            "excluded node_modules file should not emit watcher events: {captured:?}"
        );

        watcher.dispose();
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn test_watcher_polling_seeds_added_root_and_prunes_unwatched_root() {
        let tmp = tempfile::tempdir().unwrap();
        let root_a = tmp.path().join("root_a");
        let root_b = tmp.path().join("root_b");
        std::fs::create_dir_all(&root_a).unwrap();
        std::fs::create_dir_all(&root_b).unwrap();
        let a_existing = root_a.join("a_existing.rs");
        let b_existing = root_b.join("b_existing.rs");
        std::fs::write(&a_existing, "fn a() {}").unwrap();
        std::fs::write(&b_existing, "fn b() {}").unwrap();

        let mut watcher = FileSystemWatcher::with_config(FileSystemWatcherConfig {
            debounce: Duration::from_millis(25),
            poll_interval: Duration::from_millis(30),
            force_polling: true,
            exclude_patterns: Vec::new(),
        })
        .unwrap();

        let events = Arc::new(Mutex::new(Vec::<FileChangeEvent>::new()));
        let events_bg = Arc::clone(&events);
        let _sub = watcher.on_any_event.event().attach(move |ev| {
            events_bg.lock().push(ev.clone());
        });

        watcher.watch(&root_a, true).unwrap();
        watcher.watch(&root_b, true).unwrap();

        let b_new = root_b.join("b_new.rs");
        std::fs::write(&b_new, "fn b_new() {}").unwrap();

        let add_deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < add_deadline {
            if events
                .lock()
                .iter()
                .any(|e| paths_equivalent(&e.path, &b_new) && e.change_type == FileChangeType::Created)
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }

        let after_add = events.lock().clone();
        assert!(
            after_add
                .iter()
                .any(|e| paths_equivalent(&e.path, &b_new) && e.change_type == FileChangeType::Created),
            "expected Created for newly added root_b/b_new.rs, got: {after_add:?}"
        );
        assert!(
            !after_add.iter().any(|e| paths_equivalent(&e.path, &a_existing)
                || paths_equivalent(&e.path, &b_existing)),
            "pre-existing files seeded by watch() must not emit spurious events: {after_add:?}"
        );

        watcher.unwatch(&root_b).unwrap();
        let a_new = root_a.join("a_new.rs");
        std::fs::write(&a_new, "fn a_new() {}").unwrap();

        let unwatch_deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < unwatch_deadline {
            if events
                .lock()
                .iter()
                .any(|e| paths_equivalent(&e.path, &a_new) && e.change_type == FileChangeType::Created)
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }

        let after_unwatch = events.lock().clone();
        assert!(
            after_unwatch
                .iter()
                .any(|e| paths_equivalent(&e.path, &a_new) && e.change_type == FileChangeType::Created),
            "expected Created for root_a/a_new.rs after unwatching root_b, got: {after_unwatch:?}"
        );
        assert!(
            !after_unwatch.iter().any(|e| {
                e.change_type == FileChangeType::Deleted
                    && (paths_equivalent(&e.path, &b_existing)
                        || paths_equivalent(&e.path, &b_new))
            }),
            "unwatch() must not emit spurious Deleted events: {after_unwatch:?}"
        );

        watcher.dispose();
    }

    #[test]
    fn test_glob_matcher_patterns() {
        assert!(glob_matches("**/.git/objects/**", "/ws/.git/objects/ab/1234"));
        assert!(glob_matches("**/node_modules/*/**", "node_modules/lodash/index.js"));
        assert!(glob_matches("**/*.{tmp,bak,swp}", "dir/file.swp"));
        assert!(!glob_matches("**/*.{tmp,bak,swp}", "dir/file.rs"));
        assert!(glob_matches("src/file_[0-9].rs", "src/file_4.rs"));
        assert!(!glob_matches("src/file_[!0-9].rs", "src/file_4.rs"));
        assert!(glob_matches("**/target/**", "C:\\proj\\target\\debug\\bin.exe"));
    }

    #[test]
    fn test_trash_backend_enable_trash_and_fallback() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "rustcode_trash_test_{}",
            uuid::Uuid::new_v4().simple()
        ));
        let sandbox = tmp_dir.join("mock_recycle_bin");
        std::fs::create_dir_all(&tmp_dir).unwrap();

        let mock_trash = Arc::new(MockTrashBackend::with_sandbox_dir(sandbox.clone()));
        let fs = FileSystemService::with_trash_backend(mock_trash.clone());

        // 1. files.enableTrash = true (default) sends file to trash backend
        let cfg = crate::configuration::ConfigurationService::new();
        let f1 = tmp_dir.join("trash_me.txt");
        std::fs::write(&f1, "recoverable").unwrap();
        fs.delete_path_with_config(&f1, &cfg).unwrap();
        assert!(!f1.exists());
        assert_eq!(mock_trash.trashed_paths(), vec![f1.clone()]);
        assert!(sandbox.join("trash_me.txt").is_file());

        // 2. files.enableTrash = false permanently deletes without touching trash backend
        cfg.update(
            "files.enableTrash",
            serde_json::json!(false),
            crate::configuration::ConfigurationTarget::User,
        )
        .unwrap();
        let f2 = tmp_dir.join("perm_delete.txt");
        std::fs::write(&f2, "gone").unwrap();
        fs.delete_path_with_config(&f2, &cfg).unwrap();
        assert!(!f2.exists());
        assert_eq!(mock_trash.trashed_paths().len(), 1);

        // 3. Fallback to permanent delete when trash backend fails
        mock_trash.set_failure(Some("unsupported filesystem".to_string()));
        let f3 = tmp_dir.join("fallback.txt");
        std::fs::write(&f3, "fallback").unwrap();
        let used_trash = fs.delete_path_with_fallback(&f3, true).unwrap();
        assert!(!used_trash);
        assert!(!f3.exists());

        // 4. Freedesktop .trashinfo RFC-3986 formatting
        let info = format_freedesktop_trashinfo(
            Path::new("/home/dev/my file #1?.rs"),
            "2026-12-04T22:00:00",
        );
        assert!(info.contains("[Trash Info]\n"));
        assert!(info.contains("Path=/home/dev/my%20file%20%231%3F.rs\n"));
        assert!(info.contains("DeletionDate=2026-12-04T22:00:00\n"));

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn test_atomic_save_preserves_symlink_and_unix_permissions() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "rustcode_sym_perm_{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&tmp_dir).unwrap();
        let real_file = tmp_dir.join("real_target.sh");
        let link_file = tmp_dir.join("link_target.sh");
        std::fs::write(&real_file, "#!/bin/sh\necho old\n").unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&real_file, std::fs::Permissions::from_mode(0o751)).unwrap();
        }

        let fs = FileSystemService::new();

        // Try creating a symlink (on Windows without Developer Mode / admin privilege this may
        // return PermissionDenied; when supported, verify symlink preservation end-to-end).
        #[cfg(unix)]
        let symlink_res = std::os::unix::fs::symlink(&real_file, &link_file);
        #[cfg(windows)]
        let symlink_res = std::os::windows::fs::symlink_file(&real_file, &link_file);

        if symlink_res.is_ok() {
            fs.write_atomic_sync(&link_file, "#!/bin/sh\necho new\n")
                .unwrap();
            // Symlink MUST still be a symlink, and the underlying real file MUST have new content!
            assert!(
                std::fs::symlink_metadata(&link_file)
                    .unwrap()
                    .file_type()
                    .is_symlink(),
                "atomic save must preserve symlink instead of replacing it with a regular file"
            );
            assert_eq!(
                std::fs::read_to_string(&real_file).unwrap(),
                "#!/bin/sh\necho new\n"
            );
        } else {
            // Even without OS symlink privilege, atomic save on real file still preserves permissions
            fs.write_atomic_sync(&real_file, "#!/bin/sh\necho new\n")
                .unwrap();
            assert_eq!(
                std::fs::read_to_string(&real_file).unwrap(),
                "#!/bin/sh\necho new\n"
            );
        }

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&real_file).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o751, "Unix mode bits must be preserved on atomic save");
        }

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[tokio::test]
    async fn test_atomic_write_relative_paths() {
        let fs = FileSystemService::new();
        let filename = format!(".test_rel_{}.txt", uuid::Uuid::new_v4().simple());
        let content = "Relative file atomic persistence";

        let meta_sync = fs.write_atomic_sync(&filename, content).unwrap();
        assert_eq!(meta_sync.size, content.len() as u64);
        assert_eq!(
            FileSystemService::read_to_string_sync(&filename).unwrap(),
            content
        );
        let _ = std::fs::remove_file(&filename);

        let meta_async = fs.write_atomic(&filename, content).await.unwrap();
        assert_eq!(meta_async.size, content.len() as u64);
        assert_eq!(
            FileSystemService::read_to_string(&filename).await.unwrap(),
            content
        );
        let _ = tokio::fs::remove_file(&filename).await;
    }

    #[test]
    fn test_file_uri_to_path_cross_platform_and_rfc8089_percent_encoding() {
        assert_eq!(
            file_uri_to_path("file:///workspace/my%20file.rs"),
            PathBuf::from("/workspace/my file.rs")
        );
        assert_eq!(
            file_uri_to_path("file://localhost/tmp/demo.txt"),
            PathBuf::from("/tmp/demo.txt")
        );
        assert_eq!(
            file_uri_to_path("FILE://LOCALHOST/tmp/demo.txt"),
            PathBuf::from("/tmp/demo.txt")
        );
        assert_eq!(
            file_uri_to_path("relative/100%20literal.txt"),
            PathBuf::from("relative/100%20literal.txt")
        );

        // RFC 8089 percent-encoding: spaces, #, ?, %, non-ASCII UTF-8 bytes
        let literal_pct = Path::new("/workspace/100%20literal.rs");
        assert_eq!(
            path_to_file_uri(literal_pct),
            "file:///workspace/100%2520literal.rs"
        );
        assert_eq!(
            file_uri_to_path(&path_to_file_uri(literal_pct)),
            literal_pct
        );
        assert_eq!(
            path_to_file_uri(Path::new("/workspace/main.rs")),
            "file:///workspace/main.rs"
        );

        let special_unix = Path::new("/workspace/my dir/file #1?v=2 100% café 日本語.rs");
        let special_uri = path_to_file_uri(special_unix);
        assert_eq!(
            special_uri,
            "file:///workspace/my%20dir/file%20%231%3Fv=2%20100%25%20caf%C3%A9%20%E6%97%A5%E6%9C%AC%E8%AA%9E.rs"
        );
        assert_eq!(file_uri_to_path(&special_uri), special_unix);

        let lh_path = file_uri_to_path("file://localhostname/share/file.txt");
        assert!(!lh_path.to_string_lossy().starts_with("name/"));

        #[cfg(windows)]
        {
            assert_eq!(
                file_uri_to_path("file:///C:/Users/dev/main.rs"),
                PathBuf::from(r"C:\Users\dev\main.rs")
            );
            assert_eq!(
                file_uri_to_path("file:///c%3A/Users/dev/my%20app.rs"),
                PathBuf::from(r"c:\Users\dev\my app.rs")
            );
            assert_eq!(
                file_uri_to_path("FILE:///C:/Users/dev/main.rs"),
                PathBuf::from(r"C:\Users\dev\main.rs")
            );
            assert_eq!(
                file_uri_to_path("file://localhost/D:/work/lib.rs"),
                PathBuf::from(r"D:\work\lib.rs")
            );
            assert_eq!(
                file_uri_to_path(r"file://C:\Users\dev\main.rs"),
                PathBuf::from(r"C:\Users\dev\main.rs")
            );
            let bare_drive = file_uri_to_path("file:///C:");
            assert!(
                bare_drive.is_absolute(),
                "expected absolute drive root, got {:?}",
                bare_drive
            );
            assert_eq!(bare_drive, PathBuf::from(r"C:\"));

            assert_eq!(
                file_uri_to_path("file://server/share/dir/my%20file.txt"),
                PathBuf::from(r"\\server\share\dir\my file.txt")
            );
            assert_eq!(
                file_uri_to_path("file:////server/share/dir/file.txt"),
                PathBuf::from(r"\\server\share\dir\file.txt")
            );
            assert_eq!(
                file_uri_to_path("file://localhostname/share/file.txt"),
                PathBuf::from(r"\\localhostname\share\file.txt")
            );

            assert_eq!(
                path_to_file_uri(Path::new(r"C:\Users\dev\main.rs")),
                "file:///C:/Users/dev/main.rs"
            );
            assert_eq!(
                path_to_file_uri(Path::new(r"\\?\C:\Users\dev\main.rs")),
                "file:///C:/Users/dev/main.rs"
            );
            assert_eq!(
                path_to_file_uri(Path::new(r"\\server\share\dir\main.rs")),
                "file://server/share/dir/main.rs"
            );

            // RFC 8089 percent-encoding on Windows drive & UNC paths with spaces, #, ?, %, UTF-8
            let win_special = Path::new(r"C:\Users\dev\my file #1?q=1 50% café.rs");
            let win_uri = path_to_file_uri(win_special);
            assert_eq!(
                win_uri,
                "file:///C:/Users/dev/my%20file%20%231%3Fq=1%2050%25%20caf%C3%A9.rs"
            );
            assert_eq!(file_uri_to_path(&win_uri), win_special);

            let unc_special = Path::new(r"\\server\share\my folder\doc #2?.txt");
            let unc_uri = path_to_file_uri(unc_special);
            assert_eq!(
                unc_uri,
                "file://server/share/my%20folder/doc%20%232%3F.txt"
            );
            assert_eq!(file_uri_to_path(&unc_uri), unc_special);

            assert!(path_starts_with(
                Path::new(r"\\?\C:\Users\Dev\Proj\src\lib.rs"),
                Path::new(r"c:\users\dev\proj")
            ));
            assert_eq!(
                path_strip_prefix(
                    Path::new("c:/users/dev/proj/src/lib.rs"),
                    Path::new(r"C:\Users\Dev\Proj")
                ),
                Some(PathBuf::from(r"src\lib.rs"))
            );
            assert!(paths_equivalent(
                Path::new(r"\\?\C:\Users\Dev\App.rs"),
                Path::new("c:/users/dev/app.rs")
            ));
        }
    }
}
