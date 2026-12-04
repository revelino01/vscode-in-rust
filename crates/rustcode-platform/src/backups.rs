//! Hot exit configuration and dirty-buffer backup persistence (`<user data>/Backups/<workspace-hash>/`).

use crate::fs::strip_windows_verbatim_prefix;
use crate::os_ux::AppPaths;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const DEFAULT_BACKUP_DEBOUNCE: Duration = Duration::from_secs(1);
const EMPTY_WORKSPACE_SENTINEL: &str = "__empty_workspace__";
/// File beside the backups naming their folder (empty for a window without one), so that
/// the window can be opened again; the directory name alone cannot be turned back.
const WINDOW_META_FILE: &str = "window.meta";
static BACKUP_TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// VS Code `files.hotExit` behavior modes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum HotExitMode {
    Off,
    #[default]
    OnExit,
    OnExitAndWindowClose,
}

impl HotExitMode {
    pub fn parse(value: &str) -> Self {
        match value.trim() {
            "off" => Self::Off,
            "onExitAndWindowClose" => Self::OnExitAndWindowClose,
            _ => Self::OnExit,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::OnExit => "onExit",
            Self::OnExitAndWindowClose => "onExitAndWindowClose",
        }
    }
}

/// Persisted snapshot of a dirty buffer (file-backed or untitled).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupEntry {
    pub uri: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub file_path: Option<PathBuf>,
    #[serde(default)]
    pub is_untitled: bool,
    #[serde(default)]
    pub encoding: String,
    #[serde(default)]
    pub eol: String,
    #[serde(default)]
    pub version: u64,
    pub content: String,
    #[serde(default)]
    pub updated_at_epoch_secs: u64,
}

impl BackupEntry {
    fn fingerprint(&self) -> (u64, u128, &str, &str, &str) {
        (
            self.version,
            fnv1a_128(self.content.as_bytes()),
            self.encoding.as_str(),
            self.eol.as_str(),
            self.title.as_str(),
        )
    }

    fn owned_fingerprint(&self) -> BackupFingerprint {
        BackupFingerprint {
            version: self.version,
            content_hash: fnv1a_128(self.content.as_bytes()),
            encoding: self.encoding.clone(),
            eol: self.eol.clone(),
            title: self.title.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct BackupFingerprint {
    version: u64,
    content_hash: u128,
    encoding: String,
    eol: String,
    title: String,
}

impl BackupFingerprint {
    fn matches_entry(&self, entry: &BackupEntry) -> bool {
        let (v, h, enc, eol, title) = entry.fingerprint();
        self.version == v
            && self.content_hash == h
            && self.encoding == enc
            && self.eol == eol
            && self.title == title
    }
}

/// Backups a window left behind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredBackups {
    /// Directory name under the backups root.
    pub dir: String,
    /// Folder the window had open.
    pub folder: Option<PathBuf>,
}

#[derive(Debug, Clone)]
struct PendingBackup {
    last_edited_at: Instant,
    entry: BackupEntry,
}

#[derive(Debug)]
struct BackupInner {
    backups_root: Option<PathBuf>,
    workspace_hash: String,
    workspace_root: Option<PathBuf>,
    /// Directory used while no folder is open. Every extra empty window has its own, so
    /// that two windows never overwrite each other's untitled files.
    empty_hash: String,
    debounce_delay: Duration,
    hot_exit_mode: HotExitMode,
    pending: HashMap<String, PendingBackup>,
    staged_fingerprints: HashMap<String, BackupFingerprint>,
    persisted_uris: HashSet<String>,
}

/// Manages debounced dirty-buffer backups and hot-exit / panic-hook flushing.
#[derive(Debug, Clone)]
pub struct BackupService {
    inner: Arc<Mutex<BackupInner>>,
}

impl Default for BackupService {
    fn default() -> Self {
        Self::in_memory()
    }
}

impl BackupService {
    pub fn new(backups_root: PathBuf, workspace_root: Option<&Path>) -> Self {
        Self {
            inner: Arc::new(Mutex::new(BackupInner {
                backups_root: Some(backups_root),
                workspace_hash: workspace_backup_hash(workspace_root),
                workspace_root: workspace_root.map(Path::to_path_buf),
                empty_hash: workspace_backup_hash(None),
                debounce_delay: DEFAULT_BACKUP_DEBOUNCE,
                hot_exit_mode: HotExitMode::OnExit,
                pending: HashMap::new(),
                staged_fingerprints: HashMap::new(),
                persisted_uris: HashSet::new(),
            })),
        }
    }

    pub fn from_app_paths(app_paths: &AppPaths, workspace_root: Option<&Path>) -> Self {
        Self::new(app_paths.backups_dir(), workspace_root)
    }

    /// Service for a window opened beside the first one.
    pub fn for_new_window(backups_root: PathBuf) -> Self {
        let service = Self::new(backups_root, None);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos());
        let count = BACKUP_TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        service.use_empty_dir(format!("empty-{nanos:x}-{count}"));
        service
    }

    /// Service that carries on with the backups found by [`Self::stored_windows`].
    pub fn reopen(backups_root: PathBuf, stored: &StoredBackups) -> Self {
        let service = Self::new(backups_root, stored.folder.as_deref());
        if stored.folder.is_none() {
            service.use_empty_dir(stored.dir.clone());
        }
        service
    }

    /// Keep the backups of a window without a folder in `dir`.
    pub fn use_empty_dir(&self, dir: String) {
        let mut g = self.inner.lock();
        g.workspace_hash = dir.clone();
        g.empty_hash = dir;
    }

    /// Every window that left backups behind.
    pub fn stored_windows(backups_root: &Path) -> Vec<StoredBackups> {
        let Ok(read_dir) = fs::read_dir(backups_root) else {
            return Vec::new();
        };
        let mut windows: Vec<StoredBackups> = read_dir
            .flatten()
            .filter_map(|entry| {
                let path = entry.path();
                let meta = fs::read_to_string(path.join(WINDOW_META_FILE)).ok()?;
                if load_backups_from_dir(&path).is_empty() {
                    return None;
                }
                let folder = meta.trim_end_matches(['\r', '\n']);
                Some(StoredBackups {
                    dir: entry.file_name().into_string().ok()?,
                    folder: (!folder.is_empty()).then(|| PathBuf::from(folder)),
                })
            })
            .collect();
        windows.sort_by(|a, b| a.dir.cmp(&b.dir));
        windows
    }

    pub fn in_memory() -> Self {
        Self {
            inner: Arc::new(Mutex::new(BackupInner {
                backups_root: None,
                workspace_hash: workspace_backup_hash(None),
                workspace_root: None,
                empty_hash: workspace_backup_hash(None),
                debounce_delay: DEFAULT_BACKUP_DEBOUNCE,
                hot_exit_mode: HotExitMode::OnExit,
                pending: HashMap::new(),
                staged_fingerprints: HashMap::new(),
                persisted_uris: HashSet::new(),
            })),
        }
    }

    pub fn backups_root(&self) -> Option<PathBuf> {
        self.inner.lock().backups_root.clone()
    }

    pub fn workspace_hash(&self) -> String {
        self.inner.lock().workspace_hash.clone()
    }

    pub fn workspace_dir(&self) -> Option<PathBuf> {
        let g = self.inner.lock();
        g.backups_root.as_ref().map(|r| r.join(&g.workspace_hash))
    }

    pub fn set_backups_root(&self, root: Option<PathBuf>) {
        self.inner.lock().backups_root = root;
    }

    /// Follow the window to another folder. Its editors stay open, so their backups move
    /// along rather than being left behind to open a second time.
    pub fn set_workspace_root(&self, workspace_root: Option<&Path>) {
        let workspace_root = workspace_root.filter(|p| !p.as_os_str().is_empty());
        let mut g = self.inner.lock();
        let next_hash = match workspace_root {
            Some(root) => workspace_backup_hash(Some(root)),
            None => g.empty_hash.clone(),
        };
        g.workspace_root = workspace_root.map(Path::to_path_buf);
        if g.workspace_hash == next_hash {
            return;
        }
        if let Some(root) = g.backups_root.clone() {
            let from = root.join(&g.workspace_hash);
            let to = root.join(&next_hash);
            let moved = !g.persisted_uris.is_empty() && fs::create_dir_all(&to).is_ok();
            if moved {
                for uri in &g.persisted_uris {
                    let _ = fs::rename(backup_file_path(&from, uri), backup_file_path(&to, uri));
                }
                write_window_meta(&to, workspace_root);
            }
        }
        g.workspace_hash = next_hash;
    }

    pub fn set_debounce_delay(&self, delay: Duration) {
        self.inner.lock().debounce_delay = delay;
    }

    pub fn set_hot_exit_mode(&self, mode: HotExitMode) {
        self.inner.lock().hot_exit_mode = mode;
    }

    pub fn hot_exit_mode(&self) -> HotExitMode {
        self.inner.lock().hot_exit_mode
    }

    /// Whether `uri` is already staged or persisted at `version`, so callers can skip
    /// re-reading an unchanged buffer (which would otherwise copy and hash it every tick).
    pub fn is_current(&self, uri: &str, version: u64) -> bool {
        let g = self.inner.lock();
        g.staged_fingerprints
            .get(uri)
            .is_some_and(|fp| fp.version == version)
            && (g.pending.contains_key(uri) || g.persisted_uris.contains(uri))
    }

    /// Whether `uri` has a staged or persisted backup known to this service.
    pub fn is_tracked(&self, uri: &str) -> bool {
        let g = self.inner.lock();
        g.staged_fingerprints.contains_key(uri)
            || g.pending.contains_key(uri)
            || g.persisted_uris.contains(uri)
    }

    /// Whether any backup is currently pending, staged, or persisted.
    pub fn has_tracked_backups(&self) -> bool {
        let g = self.inner.lock();
        !g.pending.is_empty()
            || !g.staged_fingerprints.is_empty()
            || !g.persisted_uris.is_empty()
    }

    /// Earliest instant at which a pending debounced backup becomes due to flush.
    pub fn next_flush_deadline(&self) -> Option<Instant> {
        let g = self.inner.lock();
        if g.hot_exit_mode == HotExitMode::Off || g.pending.is_empty() {
            return None;
        }
        let delay = g.debounce_delay;
        g.pending
            .values()
            .map(|p| p.last_edited_at + delay)
            .min()
    }

    pub fn pending_count(&self) -> usize {
        self.inner.lock().pending.len()
    }

    pub fn stage_dirty(&self, entry: BackupEntry) {
        self.stage_dirty_at(entry, Instant::now());
    }

    /// Stage a dirty buffer snapshot using an explicit monotonic timestamp (deterministic tests).
    pub fn stage_dirty_at(&self, mut entry: BackupEntry, now: Instant) {
        if entry.uri.is_empty() {
            return;
        }
        if entry.updated_at_epoch_secs == 0 {
            entry.updated_at_epoch_secs = current_epoch_secs();
        }
        let mut g = self.inner.lock();
        if let Some(prev_fp) = g.staged_fingerprints.get(&entry.uri) {
            if prev_fp.matches_entry(&entry)
                && (g.pending.contains_key(&entry.uri) || g.persisted_uris.contains(&entry.uri))
            {
                return;
            }
        }
        let fp = entry.owned_fingerprint();
        let uri = entry.uri.clone();
        g.staged_fingerprints.insert(uri.clone(), fp);
        g.pending.insert(
            uri,
            PendingBackup {
                last_edited_at: now,
                entry,
            },
        );
    }

    /// Cancel any pending backup and delete any persisted backup file for `uri`.
    pub fn remove_backup(&self, uri: &str) {
        let ws_dir = {
            let mut g = self.inner.lock();
            g.pending.remove(uri);
            g.staged_fingerprints.remove(uri);
            g.persisted_uris.remove(uri);
            g.backups_root.as_ref().map(|r| r.join(&g.workspace_hash))
        };
        if let Some(dir) = ws_dir {
            let path = backup_file_path(&dir, uri);
            let _ = fs::remove_file(path);
        }
    }

    pub fn flush_due(&self) -> usize {
        self.flush_due_at(Instant::now())
    }

    /// Flush entries whose last edit is at least `debounce_delay` older than `now`.
    pub fn flush_due_at(&self, now: Instant) -> usize {
        let (ws_dir, due): (Option<PathBuf>, Vec<BackupEntry>) = {
            let g = self.inner.lock();
            let ws_dir = g.backups_root.as_ref().map(|r| r.join(&g.workspace_hash));
            let due = g
                .pending
                .values()
                .filter(|p| now.saturating_duration_since(p.last_edited_at) >= g.debounce_delay)
                .map(|p| p.entry.clone())
                .collect();
            (ws_dir, due)
        };
        self.write_entries_and_mark_persisted(ws_dir.as_deref(), due, true)
    }

    /// Synchronously flush all staged dirty backups to disk.
    pub fn flush_all(&self) -> usize {
        let (ws_dir, entries): (Option<PathBuf>, Vec<BackupEntry>) = {
            let g = self.inner.lock();
            let ws_dir = g.backups_root.as_ref().map(|r| r.join(&g.workspace_hash));
            let entries = g.pending.values().map(|p| p.entry.clone()).collect();
            (ws_dir, entries)
        };
        self.write_entries_and_mark_persisted(ws_dir.as_deref(), entries, true)
    }

    /// Panic-hook-safe synchronous flush using `try_lock()` to avoid deadlocking if a mutex
    /// was already held on the panicking thread.
    pub fn flush_all_try_lock(&self) -> usize {
        let Some(g) = self.inner.try_lock() else {
            return 0;
        };
        let Some(ws_dir) = g.backups_root.as_ref().map(|r| r.join(&g.workspace_hash)) else {
            return 0;
        };
        let entries: Vec<BackupEntry> = g.pending.values().map(|p| p.entry.clone()).collect();
        let folder = g.workspace_root.clone();
        drop(g);

        let mut written = 0usize;
        for entry in entries {
            if write_backup_entry_atomic(&ws_dir, &entry).is_ok() {
                written += 1;
            }
        }
        if written > 0 {
            write_window_meta(&ws_dir, folder.as_deref());
        }
        written
    }

    fn write_entries_and_mark_persisted(
        &self,
        ws_dir: Option<&Path>,
        entries: Vec<BackupEntry>,
        lock_state: bool,
    ) -> usize {
        let Some(dir) = ws_dir else {
            return 0;
        };
        if entries.is_empty() {
            return 0;
        }
        let mut flushed_uris = Vec::new();
        for entry in entries {
            if write_backup_entry_atomic(dir, &entry).is_ok() {
                flushed_uris.push((entry.uri, entry.version, fnv1a_128(entry.content.as_bytes())));
            }
        }
        if !flushed_uris.is_empty() {
            let folder = self.inner.lock().workspace_root.clone();
            write_window_meta(dir, folder.as_deref());
        }
        if lock_state && !flushed_uris.is_empty() {
            let mut g = self.inner.lock();
            for (uri, ver, hash) in &flushed_uris {
                g.persisted_uris.insert(uri.clone());
                if let Some(p) = g.pending.get(uri) {
                    if p.entry.version == *ver
                        && fnv1a_128(p.entry.content.as_bytes()) == *hash
                    {
                        g.pending.remove(uri);
                    }
                }
            }
        }
        flushed_uris.len()
    }

    /// Delete all staged and persisted backups for the active workspace (e.g. `hotExit = "off"`).
    pub fn clear_workspace_backups(&self) {
        let ws_dir = {
            let mut g = self.inner.lock();
            g.pending.clear();
            g.staged_fingerprints.clear();
            g.persisted_uris.clear();
            g.backups_root.as_ref().map(|r| r.join(&g.workspace_hash))
        };
        if let Some(dir) = ws_dir {
            if let Ok(read_dir) = fs::read_dir(&dir) {
                for entry in read_dir.flatten() {
                    let path = entry.path();
                    if path.extension().and_then(|e| e.to_str()) == Some("json") {
                        let _ = fs::remove_file(path);
                    }
                }
            }
        }
    }

    /// Delete the backups this service made or restored. Another window may keep its own
    /// in the same directory, and backups never restored must survive.
    pub fn clear_tracked_backups(&self) {
        let uris: HashSet<String> = {
            let g = self.inner.lock();
            g.pending
                .keys()
                .chain(g.staged_fingerprints.keys())
                .chain(g.persisted_uris.iter())
                .cloned()
                .collect()
        };
        for uri in uris {
            self.remove_backup(&uri);
        }
    }

    /// Load all persisted backup entries for the active workspace, sorted deterministically.
    pub fn load_workspace_backups(&self) -> Vec<BackupEntry> {
        let Some(dir) = self.workspace_dir() else {
            return Vec::new();
        };
        load_backups_from_dir(&dir)
    }

    pub fn has_workspace_backups(&self) -> bool {
        !self.load_workspace_backups().is_empty()
    }
}

/// Deterministic workspace hash used as directory name under `<user data>/Backups/<workspace-hash>/`.
pub fn workspace_backup_hash(workspace_root: Option<&Path>) -> String {
    match workspace_root {
        Some(path) if !path.as_os_str().is_empty() => {
            let cleaned = strip_windows_verbatim_prefix(path.to_path_buf());
            let canonical = fs::canonicalize(&cleaned)
                .map(strip_windows_verbatim_prefix)
                .unwrap_or(cleaned);
            let mut key = canonical.to_string_lossy().replace('\\', "/");
            if cfg!(windows) {
                key.make_ascii_lowercase();
            }
            while key.len() > 1 && key.ends_with('/') {
                key.pop();
            }
            format!("{:032x}", fnv1a_128(key.as_bytes()))
        }
        _ => format!("{:032x}", fnv1a_128(EMPTY_WORKSPACE_SENTINEL.as_bytes())),
    }
}

fn write_window_meta(dir: &Path, folder: Option<&Path>) {
    let folder = folder.map_or_else(String::new, |p| p.to_string_lossy().into_owned());
    let _ = fs::write(dir.join(WINDOW_META_FILE), folder);
}

fn load_backups_from_dir(dir: &Path) -> Vec<BackupEntry> {
    let Ok(read_dir) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut entries = Vec::new();
    for dir_entry in read_dir.flatten() {
        let path = dir_entry.path();
        let is_json = path.extension().and_then(|e| e.to_str()) == Some("json");
        let is_temp = path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with('.'));
        if !is_json || is_temp {
            continue;
        }
        if let Ok(raw) = fs::read_to_string(&path) {
            if let Ok(parsed) = serde_json::from_str::<BackupEntry>(&raw) {
                entries.push(parsed);
            }
        }
    }
    entries.sort_by(|a, b| a.is_untitled.cmp(&b.is_untitled).then_with(|| a.uri.cmp(&b.uri)));
    entries
}

fn backup_file_path(ws_dir: &Path, uri: &str) -> PathBuf {
    ws_dir.join(format!("{:032x}.json", fnv1a_128(uri.as_bytes())))
}

fn write_backup_entry_atomic(ws_dir: &Path, entry: &BackupEntry) -> std::io::Result<()> {
    fs::create_dir_all(ws_dir)?;
    let target = backup_file_path(ws_dir, &entry.uri);
    let seq = BACKUP_TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp = ws_dir.join(format!(".backup.tmp.{}.{}.json", std::process::id(), seq));
    let payload = serde_json::to_vec_pretty(entry).map_err(std::io::Error::other)?;
    if let Err(err) = write_and_sync(&tmp, &payload) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    match fs::rename(&tmp, &target) {
        Ok(()) => Ok(()),
        Err(rename_err) => {
            if target.exists() {
                let _ = fs::remove_file(&target);
                if fs::rename(&tmp, &target).is_ok() {
                    return Ok(());
                }
            }
            let _ = fs::remove_file(&tmp);
            Err(rename_err)
        }
    }
}

fn write_and_sync(path: &Path, payload: &[u8]) -> std::io::Result<()> {
    let mut f = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(path)?;
    f.write_all(payload)?;
    f.sync_all()
}

fn current_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn fnv1a_128(bytes: &[u8]) -> u128 {
    const OFFSET_BASIS: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
    const PRIME: u128 = 0x0000_0000_0100_0000_0000_0000_0000_013b;
    let mut hash = OFFSET_BASIS;
    for &b in bytes {
        hash ^= u128::from(b);
        hash = hash.wrapping_mul(PRIME);
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn sample_entry(uri: &str, content: &str, version: u64, is_untitled: bool) -> BackupEntry {
        BackupEntry {
            uri: uri.to_string(),
            title: if is_untitled {
                "Untitled-1".to_string()
            } else {
                "main.rs".to_string()
            },
            file_path: if is_untitled {
                None
            } else {
                Some(PathBuf::from("src/main.rs"))
            },
            is_untitled,
            encoding: "UTF-8 with BOM".to_string(),
            eol: "CRLF".to_string(),
            version,
            content: content.to_string(),
            updated_at_epoch_secs: 1_700_000_000,
        }
    }

    #[test]
    fn test_backup_debounce_and_duplicate_stage_noop() {
        let dir = tempdir().unwrap();
        let ws = dir.path().join("proj");
        fs::create_dir_all(&ws).unwrap();
        let backups = BackupService::new(dir.path().join("Backups"), Some(&ws));
        backups.set_debounce_delay(Duration::from_secs(1));

        let t0 = Instant::now();
        let entry = sample_entry("file:///proj/src/main.rs", "fn main() {}\r\n", 2, false);
        backups.stage_dirty_at(entry.clone(), t0);

        // Before 1s debounce: nothing flushed
        assert_eq!(backups.flush_due_at(t0 + Duration::from_millis(500)), 0);
        assert!(backups.load_workspace_backups().is_empty());

        // Re-staging identical snapshot does NOT reset the debounce timer
        backups.stage_dirty_at(entry, t0 + Duration::from_millis(800));
        assert_eq!(backups.flush_due_at(t0 + Duration::from_secs(1)), 1);

        let loaded = backups.load_workspace_backups();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].encoding, "UTF-8 with BOM");
        assert_eq!(loaded[0].eol, "CRLF");
        assert_eq!(loaded[0].version, 2);
        assert_eq!(loaded[0].content, "fn main() {}\r\n");
    }

    #[test]
    fn test_backup_remove_and_clear_workspace_backups() {
        let dir = tempdir().unwrap();
        let backups = BackupService::new(dir.path().join("Backups"), Some(dir.path()));
        let untitled = sample_entry("untitled:Untitled-1", "unsaved note", 3, true);
        let file_entry = sample_entry("file:///a.rs", "let x = 1;", 2, false);

        backups.stage_dirty(untitled);
        backups.stage_dirty(file_entry);
        assert_eq!(backups.flush_all(), 2);
        assert_eq!(backups.load_workspace_backups().len(), 2);

        // Saving or reverting removes single entry
        backups.remove_backup("file:///a.rs");
        let after_remove = backups.load_workspace_backups();
        assert_eq!(after_remove.len(), 1);
        assert!(after_remove[0].is_untitled);

        // Clearing workspace removes all entries (e.g. files.hotExit = "off")
        backups.clear_workspace_backups();
        assert!(backups.load_workspace_backups().is_empty());
    }

    #[test]
    fn test_backup_try_lock_flush_for_panic_hook() {
        let dir = tempdir().unwrap();
        let backups = BackupService::new(dir.path().join("Backups"), None);
        backups.stage_dirty(sample_entry("untitled:Untitled-1", "crash payload", 4, true));
        assert_eq!(backups.flush_all_try_lock(), 1);
        assert_eq!(backups.load_workspace_backups().len(), 1);

        // When inner mutex is already locked, try_lock returns 0 without deadlocking
        let _guard = backups.inner.lock();
        assert_eq!(backups.flush_all_try_lock(), 0);
    }

    #[test]
    fn test_hot_exit_mode_parsing() {
        assert_eq!(HotExitMode::parse("off"), HotExitMode::Off);
        assert_eq!(HotExitMode::parse("onExit"), HotExitMode::OnExit);
        assert_eq!(
            HotExitMode::parse("onExitAndWindowClose"),
            HotExitMode::OnExitAndWindowClose
        );
        assert_eq!(HotExitMode::parse("unknown"), HotExitMode::OnExit);
    }
}
