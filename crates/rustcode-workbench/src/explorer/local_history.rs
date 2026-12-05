//! Local History snapshot store for the Explorer Timeline pane.
//!
//! Records versioned file snapshots on save under a user/workspace storage root
//! (`<storage_root>/<path_hash>/entries.json` + `<timestamp>_<id>.snap`), supporting
//! chronological listing, diffing any snapshot against current content, and restoring
//! any snapshot back to disk cleanly.

use serde::{Deserialize, Serialize};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// A single timestamped Local History snapshot entry shown in the Timeline pane.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalHistoryEntry {
    pub id: String,
    pub file_path: PathBuf,
    pub snapshot_path: PathBuf,
    pub timestamp_secs: u64,
    pub label: String,
    pub source: Option<String>,
    pub size_bytes: usize,
    pub content_hash: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct HistoryManifest {
    version: u32,
    resource: String,
    entries: Vec<LocalHistoryEntry>,
}

/// Persistent versioned Local History store matching VS Code's `workbench.localHistory.*`.
#[derive(Debug, Clone)]
pub struct LocalHistoryStore {
    pub storage_root: PathBuf,
    pub enabled: bool,
    /// Maximum snapshots retained per file (`workbench.localHistory.maxFileEntries`).
    pub max_entries_per_file: usize,
    /// Maximum file size eligible for local history (`workbench.localHistory.maxFileSize`).
    pub max_file_size_bytes: usize,
}

impl LocalHistoryStore {
    pub const DEFAULT_MAX_ENTRIES: usize = 50;
    pub const DEFAULT_MAX_FILE_SIZE: usize = 256 * 1024;

    pub fn new(storage_root: PathBuf) -> Self {
        Self {
            storage_root,
            enabled: true,
            max_entries_per_file: Self::DEFAULT_MAX_ENTRIES,
            max_file_size_bytes: Self::DEFAULT_MAX_FILE_SIZE,
        }
    }

    fn file_bucket_dir(&self, file_path: &Path) -> PathBuf {
        let normalized = rustcode_platform::strip_windows_verbatim_prefix(file_path.to_path_buf())
            .to_string_lossy()
            .replace('\\', "/");
        #[cfg(windows)]
        let key = normalized.to_ascii_lowercase();
        #[cfg(not(windows))]
        let key = normalized;

        let mut hasher = DefaultHasher::new();
        key.hash(&mut hasher);
        let hash = hasher.finish();
        self.storage_root.join(format!("{hash:016x}"))
    }

    fn manifest_path(&self, file_path: &Path) -> PathBuf {
        self.file_bucket_dir(file_path).join("entries.json")
    }

    fn hash_str(content: &str) -> u64 {
        let mut hasher = DefaultHasher::new();
        content.hash(&mut hasher);
        hasher.finish()
    }

    fn now_secs() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    }

    fn load_manifest(&self, file_path: &Path) -> HistoryManifest {
        let path = self.manifest_path(file_path);
        match std::fs::read_to_string(&path) {
            Ok(raw) => serde_json::from_str::<HistoryManifest>(&raw).unwrap_or_else(|_| {
                HistoryManifest {
                    version: 1,
                    resource: rustcode_platform::path_to_file_uri(file_path),
                    entries: Vec::new(),
                }
            }),
            Err(_) => HistoryManifest {
                version: 1,
                resource: rustcode_platform::path_to_file_uri(file_path),
                entries: Vec::new(),
            },
        }
    }

    fn save_manifest(&self, file_path: &Path, manifest: &HistoryManifest) -> Result<(), String> {
        let dir = self.file_bucket_dir(file_path);
        std::fs::create_dir_all(&dir)
            .map_err(|e| format!("Failed to create local history dir '{}': {e}", dir.display()))?;
        let json = serde_json::to_string_pretty(manifest)
            .map_err(|e| format!("Failed to serialize local history manifest: {e}"))?;
        std::fs::write(self.manifest_path(file_path), json)
            .map_err(|e| format!("Failed to write local history manifest: {e}"))
    }

    /// Record a new Local History snapshot for `file_path` (e.g. on Save).
    /// Returns the existing latest entry without creating a duplicate when content is unchanged.
    pub fn record_snapshot(
        &self,
        file_path: &Path,
        content: &str,
        source: Option<&str>,
    ) -> Result<LocalHistoryEntry, String> {
        if !self.enabled {
            return Err("Local history is disabled".to_string());
        }
        if content.len() > self.max_file_size_bytes {
            return Err(format!(
                "File size ({} bytes) exceeds local history limit ({} bytes)",
                content.len(),
                self.max_file_size_bytes
            ));
        }

        let content_hash = Self::hash_str(content);
        let mut manifest = self.load_manifest(file_path);
        if let Some(latest) = manifest.entries.first() {
            if latest.content_hash == content_hash && latest.snapshot_path.exists() {
                return Ok(latest.clone());
            }
        }

        let dir = self.file_bucket_dir(file_path);
        std::fs::create_dir_all(&dir)
            .map_err(|e| format!("Failed to create local history dir '{}': {e}", dir.display()))?;

        let ts = Self::now_secs();
        let short_id = uuid::Uuid::new_v4().simple().to_string();
        let id = format!("{ts}_{}", &short_id[..8]);
        let ext = file_path
            .extension()
            .and_then(|e| e.to_str())
            .filter(|e| !e.is_empty())
            .unwrap_or("snap");
        let snapshot_path = dir.join(format!("{id}.{ext}"));

        std::fs::write(&snapshot_path, content).map_err(|e| {
            format!(
                "Failed to write local history snapshot '{}': {e}",
                snapshot_path.display()
            )
        })?;

        let label = match source.map(str::trim).filter(|s| !s.is_empty()) {
            Some(src) => format!("File Saved ({src})"),
            None => "File Saved".to_string(),
        };
        let entry = LocalHistoryEntry {
            id,
            file_path: file_path.to_path_buf(),
            snapshot_path,
            timestamp_secs: ts,
            label,
            source: source.map(ToString::to_string),
            size_bytes: content.len(),
            content_hash,
        };

        manifest.version = 1;
        manifest.resource = rustcode_platform::path_to_file_uri(file_path);
        manifest.entries.insert(0, entry.clone());

        // Enforce per-file cap and remove pruned snapshot files from disk.
        let cap = self.max_entries_per_file.max(1);
        while manifest.entries.len() > cap {
            if let Some(evicted) = manifest.entries.pop() {
                let _ = std::fs::remove_file(&evicted.snapshot_path);
            }
        }

        self.save_manifest(file_path, &manifest)?;
        Ok(entry)
    }

    /// List all Local History entries for `file_path`, ordered newest-first.
    pub fn list_entries(&self, file_path: &Path) -> Vec<LocalHistoryEntry> {
        let mut manifest = self.load_manifest(file_path);
        manifest.entries.retain(|e| e.snapshot_path.exists());
        manifest.entries
    }

    /// Read the full text contents of a recorded snapshot entry.
    pub fn read_snapshot(&self, entry: &LocalHistoryEntry) -> Result<String, String> {
        std::fs::read_to_string(&entry.snapshot_path).map_err(|e| {
            format!(
                "Failed to read local history snapshot '{}': {e}",
                entry.snapshot_path.display()
            )
        })
    }

    /// Build a `(snapshot_content, current_content)` pair ready for `DiffEditorView`.
    pub fn diff_snapshot(
        &self,
        entry: &LocalHistoryEntry,
        current_content: &str,
    ) -> Result<(String, String), String> {
        let original = self.read_snapshot(entry)?;
        Ok((original, current_content.to_string()))
    }

    /// Restore `entry` back to `entry.file_path` on disk. Captures a `"Before Restore"` snapshot
    /// of the current file first so restoration is itself safely reversible!
    pub fn restore_snapshot(&self, entry: &LocalHistoryEntry) -> Result<String, String> {
        let restored = self.read_snapshot(entry)?;
        if let Ok(existing) = std::fs::read_to_string(&entry.file_path) {
            if existing != restored {
                let _ = self.record_snapshot(&entry.file_path, &existing, Some("Before Restore"));
            }
        }
        if let Some(parent) = entry.file_path.parent() {
            if !parent.as_os_str().is_empty() {
                let _ = std::fs::create_dir_all(parent);
            }
        }
        std::fs::write(&entry.file_path, &restored).map_err(|e| {
            format!(
                "Failed to restore snapshot to '{}': {e}",
                entry.file_path.display()
            )
        })?;
        Ok(restored)
    }

    /// Delete a single Local History entry by ID.
    pub fn delete_entry(&self, file_path: &Path, entry_id: &str) -> bool {
        let mut manifest = self.load_manifest(file_path);
        let before = manifest.entries.len();
        for entry in &manifest.entries {
            if entry.id == entry_id {
                let _ = std::fs::remove_file(&entry.snapshot_path);
            }
        }
        manifest.entries.retain(|e| e.id != entry_id);
        if manifest.entries.len() != before {
            let _ = self.save_manifest(file_path, &manifest);
            true
        } else {
            false
        }
    }

    /// Remove all Local History snapshots recorded for `file_path`.
    pub fn clear_file_history(&self, file_path: &Path) {
        let dir = self.file_bucket_dir(file_path);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
