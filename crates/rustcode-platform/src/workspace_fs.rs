//! Workspace filesystem routing.
//!
//! Workbench code reads and writes workspace files through these helpers instead of
//! `std::fs` directly. Paths that start with a mounted prefix (for example
//! `vscode-remote://ssh-remote+build-box`) are routed to the mounted
//! [`WorkspaceFileSystem`] (the remote tunnel); every other path goes to the local disk.
//! Remote paths are carried around as `PathBuf`s holding the full `vscode-remote://` URI;
//! separators are normalized to `/` before they reach the provider.

use parking_lot::RwLock;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::SystemTime;

/// Kind of a workspace entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkspaceEntryKind {
    File,
    Directory,
    Other,
}

/// Minimal metadata used by the workbench.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceMetadata {
    pub kind: WorkspaceEntryKind,
    pub len: u64,
    pub modified: Option<SystemTime>,
    pub readonly: bool,
}

impl WorkspaceMetadata {
    pub fn is_dir(&self) -> bool {
        self.kind == WorkspaceEntryKind::Directory
    }

    pub fn is_file(&self) -> bool {
        self.kind == WorkspaceEntryKind::File
    }
}

/// A directory entry: full path (in the same form as the queried path) and kind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceDirEntry {
    pub name: String,
    pub path: PathBuf,
    pub kind: WorkspaceEntryKind,
}

/// A mounted filesystem. `path` arguments are full URIs/paths under the mount prefix
/// with `/` separators.
pub trait WorkspaceFileSystem: Send + Sync {
    fn read(&self, path: &str) -> io::Result<Vec<u8>>;
    fn write(&self, path: &str, contents: &[u8]) -> io::Result<()>;
    fn metadata(&self, path: &str) -> io::Result<WorkspaceMetadata>;
    /// Returns `(name, kind)` pairs.
    fn read_dir(&self, path: &str) -> io::Result<Vec<(String, WorkspaceEntryKind)>>;
    fn create_dir_all(&self, path: &str) -> io::Result<()>;
    fn remove_file(&self, path: &str) -> io::Result<()>;
    fn remove_dir_all(&self, path: &str) -> io::Result<()>;
    fn rename(&self, from: &str, to: &str) -> io::Result<()>;
    /// Human-readable label for the mount (e.g. `SSH: build-box`).
    fn label(&self) -> String;
}

type MountTable = RwLock<Vec<(String, Arc<dyn WorkspaceFileSystem>)>>;

fn mounts() -> &'static MountTable {
    static MOUNTS: OnceLock<MountTable> = OnceLock::new();
    MOUNTS.get_or_init(|| RwLock::new(Vec::new()))
}

/// Mount `fs` for every path starting with `prefix` (e.g. `vscode-remote://ssh-remote+box`).
pub fn mount(prefix: impl Into<String>, fs: Arc<dyn WorkspaceFileSystem>) {
    let prefix = prefix.into().trim_end_matches('/').to_string();
    let mut table = mounts().write();
    table.retain(|(p, _)| p != &prefix);
    table.push((prefix, fs));
    // Longest prefix first.
    table.sort_by_key(|(p, _)| std::cmp::Reverse(p.len()));
}

/// Remove a mount. Returns whether it existed.
pub fn unmount(prefix: &str) -> bool {
    let prefix = prefix.trim_end_matches('/');
    let mut table = mounts().write();
    let before = table.len();
    table.retain(|(p, _)| p != prefix);
    table.len() != before
}

/// Currently mounted prefixes.
pub fn mounted_prefixes() -> Vec<String> {
    mounts().read().iter().map(|(p, _)| p.clone()).collect()
}

/// Normalize a remote path (`\` → `/`, collapse duplicate separators after the scheme).
pub fn normalize_remote(path: &Path) -> String {
    let raw = path.to_string_lossy().replace('\\', "/");
    match raw.split_once("://") {
        Some((scheme, rest)) => {
            let mut collapsed = String::with_capacity(rest.len());
            let mut prev_slash = false;
            for c in rest.chars() {
                if c == '/' {
                    if !prev_slash {
                        collapsed.push(c);
                    }
                    prev_slash = true;
                } else {
                    collapsed.push(c);
                    prev_slash = false;
                }
            }
            format!("{scheme}://{collapsed}")
        }
        None => raw,
    }
}

/// Resolve the mounted provider for `path`, returning the provider and normalized path.
pub fn resolve(path: &Path) -> Option<(Arc<dyn WorkspaceFileSystem>, String)> {
    let raw = path.to_string_lossy();
    if !raw.contains("://") {
        return None;
    }
    let normalized = normalize_remote(path);
    let table = mounts().read();
    table.iter().find_map(|(prefix, fs)| {
        let matches = normalized == *prefix
            || normalized
                .strip_prefix(prefix.as_str())
                .is_some_and(|rest| rest.starts_with('/'));
        matches.then(|| (Arc::clone(fs), normalized.clone()))
    })
}

/// Whether `path` is served by a mounted (remote) filesystem.
pub fn is_mounted_path(path: &Path) -> bool {
    resolve(path).is_some()
}

/// Label of the mount serving `path`, if any.
pub fn mount_label(path: &Path) -> Option<String> {
    resolve(path).map(|(fs, _)| fs.label())
}

fn local_kind(meta: &std::fs::Metadata) -> WorkspaceEntryKind {
    if meta.is_dir() {
        WorkspaceEntryKind::Directory
    } else if meta.is_file() {
        WorkspaceEntryKind::File
    } else {
        WorkspaceEntryKind::Other
    }
}

pub fn read(path: impl AsRef<Path>) -> io::Result<Vec<u8>> {
    match resolve(path.as_ref()) {
        Some((fs, p)) => fs.read(&p),
        None => std::fs::read(path),
    }
}

pub fn read_to_string(path: impl AsRef<Path>) -> io::Result<String> {
    match resolve(path.as_ref()) {
        Some((fs, p)) => String::from_utf8(fs.read(&p)?)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e)),
        None => std::fs::read_to_string(path),
    }
}

pub fn write(path: impl AsRef<Path>, contents: impl AsRef<[u8]>) -> io::Result<()> {
    match resolve(path.as_ref()) {
        Some((fs, p)) => fs.write(&p, contents.as_ref()),
        None => std::fs::write(path, contents),
    }
}

pub fn metadata(path: impl AsRef<Path>) -> io::Result<WorkspaceMetadata> {
    match resolve(path.as_ref()) {
        Some((fs, p)) => fs.metadata(&p),
        None => {
            let meta = std::fs::metadata(path)?;
            Ok(WorkspaceMetadata {
                kind: local_kind(&meta),
                len: meta.len(),
                modified: meta.modified().ok(),
                readonly: meta.permissions().readonly(),
            })
        }
    }
}

pub fn exists(path: impl AsRef<Path>) -> bool {
    metadata(path).is_ok()
}

pub fn is_dir(path: impl AsRef<Path>) -> bool {
    metadata(path).map(|m| m.is_dir()).unwrap_or(false)
}

pub fn is_file(path: impl AsRef<Path>) -> bool {
    metadata(path).map(|m| m.is_file()).unwrap_or(false)
}

/// Returns `true` if `path` is a local symbolic link (remote mounts always return `false`).
pub fn is_symlink(path: impl AsRef<Path>) -> bool {
    let p = path.as_ref();
    if is_mounted_path(p) {
        return false;
    }
    std::fs::symlink_metadata(p)
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false)
}

/// Delete a file or directory, optionally routing local paths through OS Trash / Recycle Bin
/// when `use_trash` is `true` (remote mounted filesystems delete directly on the remote mount).
pub fn delete(path: impl AsRef<Path>, use_trash: bool) -> io::Result<()> {
    let p = path.as_ref();
    if let Some((fs, remote_path)) = resolve(p) {
        let meta = fs.metadata(&remote_path)?;
        return if meta.is_dir() {
            fs.remove_dir_all(&remote_path)
        } else {
            fs.remove_file(&remote_path)
        };
    }
    if use_trash {
        use crate::fs::trash::{OsTrashBackend, TrashBackend};
        OsTrashBackend.move_to_trash(p).map_err(|err| match err {
            crate::fs::FileSystemError::Io(io_err) => io_err,
            crate::fs::FileSystemError::NotFound(_) => io::Error::from(io::ErrorKind::NotFound),
            other => io::Error::other(other.to_string()),
        })
    } else {
        crate::fs::trash::permanent_delete(p).map_err(|err| match err {
            crate::fs::FileSystemError::Io(io_err) => io_err,
            crate::fs::FileSystemError::NotFound(_) => io::Error::from(io::ErrorKind::NotFound),
            other => io::Error::other(other.to_string()),
        })
    }
}

/// List a directory. Entry paths keep the form of `path` (local path or remote URI).
pub fn read_dir(path: impl AsRef<Path>) -> io::Result<Vec<WorkspaceDirEntry>> {
    let path = path.as_ref();
    match resolve(path) {
        Some((fs, p)) => {
            let base = p.trim_end_matches('/').to_string();
            Ok(fs
                .read_dir(&p)?
                .into_iter()
                .map(|(name, kind)| WorkspaceDirEntry {
                    path: PathBuf::from(format!("{base}/{name}")),
                    name,
                    kind,
                })
                .collect())
        }
        None => {
            let mut out = Vec::new();
            for entry in std::fs::read_dir(path)? {
                let entry = entry?;
                let p = entry.path();
                let kind = std::fs::metadata(&p)
                    .map(|m| local_kind(&m))
                    .unwrap_or(WorkspaceEntryKind::Other);
                out.push(WorkspaceDirEntry {
                    name: entry.file_name().to_string_lossy().to_string(),
                    path: p,
                    kind,
                });
            }
            Ok(out)
        }
    }
}

pub fn create_dir_all(path: impl AsRef<Path>) -> io::Result<()> {
    match resolve(path.as_ref()) {
        Some((fs, p)) => fs.create_dir_all(&p),
        None => std::fs::create_dir_all(path),
    }
}

pub fn remove_file(path: impl AsRef<Path>) -> io::Result<()> {
    match resolve(path.as_ref()) {
        Some((fs, p)) => fs.remove_file(&p),
        None => std::fs::remove_file(path),
    }
}

pub fn remove_dir_all(path: impl AsRef<Path>) -> io::Result<()> {
    match resolve(path.as_ref()) {
        Some((fs, p)) => fs.remove_dir_all(&p),
        None => std::fs::remove_dir_all(path),
    }
}

pub fn rename(from: impl AsRef<Path>, to: impl AsRef<Path>) -> io::Result<()> {
    match (resolve(from.as_ref()), resolve(to.as_ref())) {
        (Some((fs, a)), Some((_, b))) => fs.rename(&a, &b),
        (None, None) => std::fs::rename(from, to),
        _ => Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "cannot rename between local and remote filesystems",
        )),
    }
}

/// Join a child onto a (possibly remote) path, using `/` for remote URIs.
pub fn join(base: impl AsRef<Path>, child: &str) -> PathBuf {
    let base = base.as_ref();
    if base.to_string_lossy().contains("://") {
        let mut s = normalize_remote(base).trim_end_matches('/').to_string();
        for part in child.split(['/', '\\']).filter(|p| !p.is_empty()) {
            s.push('/');
            s.push_str(part);
        }
        PathBuf::from(s)
    } else {
        base.join(child)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use parking_lot::Mutex;
    use std::collections::BTreeMap;

    /// In-memory provider used to exercise routing.
    #[derive(Default)]
    struct MemFs {
        files: Mutex<BTreeMap<String, Vec<u8>>>,
        dirs: Mutex<Vec<String>>,
    }

    impl WorkspaceFileSystem for MemFs {
        fn read(&self, path: &str) -> io::Result<Vec<u8>> {
            self.files
                .lock()
                .get(path)
                .cloned()
                .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
        }
        fn write(&self, path: &str, contents: &[u8]) -> io::Result<()> {
            self.files.lock().insert(path.into(), contents.to_vec());
            Ok(())
        }
        fn metadata(&self, path: &str) -> io::Result<WorkspaceMetadata> {
            if let Some(f) = self.files.lock().get(path) {
                return Ok(WorkspaceMetadata {
                    kind: WorkspaceEntryKind::File,
                    len: f.len() as u64,
                    modified: None,
                    readonly: false,
                });
            }
            if self.dirs.lock().iter().any(|d| d == path) {
                return Ok(WorkspaceMetadata {
                    kind: WorkspaceEntryKind::Directory,
                    len: 0,
                    modified: None,
                    readonly: false,
                });
            }
            Err(io::Error::from(io::ErrorKind::NotFound))
        }
        fn read_dir(&self, path: &str) -> io::Result<Vec<(String, WorkspaceEntryKind)>> {
            let prefix = format!("{}/", path.trim_end_matches('/'));
            let mut out: Vec<(String, WorkspaceEntryKind)> = self
                .files
                .lock()
                .keys()
                .filter_map(|k| k.strip_prefix(&prefix))
                .filter(|rest| !rest.contains('/'))
                .map(|n| (n.to_string(), WorkspaceEntryKind::File))
                .collect();
            out.extend(
                self.dirs
                    .lock()
                    .iter()
                    .filter_map(|d| d.strip_prefix(&prefix))
                    .filter(|rest| !rest.is_empty() && !rest.contains('/'))
                    .map(|n| (n.to_string(), WorkspaceEntryKind::Directory)),
            );
            Ok(out)
        }
        fn create_dir_all(&self, path: &str) -> io::Result<()> {
            self.dirs.lock().push(path.into());
            Ok(())
        }
        fn remove_file(&self, path: &str) -> io::Result<()> {
            self.files.lock().remove(path).map(|_| ()).ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
        }
        fn remove_dir_all(&self, path: &str) -> io::Result<()> {
            self.dirs.lock().retain(|d| !d.starts_with(path));
            self.files.lock().retain(|k, _| !k.starts_with(path));
            Ok(())
        }
        fn rename(&self, from: &str, to: &str) -> io::Result<()> {
            let data = self.read(from)?;
            self.files.lock().remove(from);
            self.files.lock().insert(to.into(), data);
            Ok(())
        }
        fn label(&self) -> String {
            "Mem".into()
        }
    }

    #[test]
    fn routes_mounted_prefixes_and_falls_back_to_disk() {
        let prefix = "vscode-remote://ssh-remote+wsfs-test";
        let fs = Arc::new(MemFs::default());
        mount(prefix, fs.clone());
        let root = PathBuf::from(format!("{prefix}/home/me/proj"));
        create_dir_all(&root).unwrap();
        // Windows-style join keeps working thanks to separator normalization.
        let file = root.join("main.rs");
        write(&file, "fn main() {}").unwrap();
        assert!(is_mounted_path(&file));
        assert_eq!(mount_label(&file).as_deref(), Some("Mem"));
        assert_eq!(read_to_string(&file).unwrap(), "fn main() {}");
        assert!(is_file(&file));
        assert!(is_dir(&root));
        let entries = read_dir(&root).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "main.rs");
        assert_eq!(entries[0].path, PathBuf::from(format!("{prefix}/home/me/proj/main.rs")));
        rename(&file, join(&root, "lib.rs")).unwrap();
        assert!(!exists(&file));
        assert!(exists(join(&root, "lib.rs")));
        assert!(rename(join(&root, "lib.rs"), std::env::temp_dir().join("x")).is_err());
        // Unmounted lookalike prefixes are not routed.
        assert!(!is_mounted_path(Path::new("vscode-remote://ssh-remote+wsfs-test2/x")));
        assert!(unmount(prefix));
        assert!(!is_mounted_path(&file));

        // Local paths go to disk.
        let local = std::env::temp_dir().join(format!("rustcode-wsfs-{}", std::process::id()));
        create_dir_all(&local).unwrap();
        write(local.join("a.txt"), "local").unwrap();
        assert_eq!(read_to_string(local.join("a.txt")).unwrap(), "local");
        assert_eq!(read_dir(&local).unwrap()[0].kind, WorkspaceEntryKind::File);
        remove_dir_all(&local).unwrap();
    }

    #[test]
    fn normalizes_remote_separators() {
        assert_eq!(
            normalize_remote(Path::new(r"vscode-remote://ssh-remote+b/home\me//x")),
            "vscode-remote://ssh-remote+b/home/me/x"
        );
        assert_eq!(
            join("vscode-remote://ssh-remote+b/home/", "a\\b"),
            PathBuf::from("vscode-remote://ssh-remote+b/home/a/b")
        );
    }

    #[test]
    fn workspace_fs_delete_handles_local_and_remote() {
        let prefix = "vscode-remote://ssh-remote+wsfs-del-test";
        let fs = Arc::new(MemFs::default());
        mount(prefix, fs);
        let remote_file = PathBuf::from(format!("{prefix}/tmp/demo.txt"));
        write(&remote_file, "remote").unwrap();
        assert!(exists(&remote_file));
        assert!(!is_symlink(&remote_file));
        delete(&remote_file, true).unwrap();
        assert!(!exists(&remote_file));
        assert!(unmount(prefix));

        let local_dir =
            std::env::temp_dir().join(format!("rustcode-wsfs-del-{}", uuid::Uuid::new_v4()));
        create_dir_all(&local_dir).unwrap();
        let local_file = local_dir.join("perm.txt");
        write(&local_file, "bye").unwrap();
        delete(&local_file, false).unwrap();
        assert!(!exists(&local_file));
        delete(&local_dir, false).unwrap();
        assert!(!exists(&local_dir));
    }
}
