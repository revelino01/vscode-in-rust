//! Shared helpers for the Phase 12 E2E harness (Workspace Trust, Security Audit,
//! Keyring Encryption, Hot Exit & Crash Recovery).

use std::path::{Path, PathBuf};
use uuid::Uuid;

/// RAII temporary workspace root removed on drop.
pub struct TempWorkspace {
    root: PathBuf,
}

impl TempWorkspace {
    pub fn new(prefix: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "{prefix}_{}_{}",
            std::process::id(),
            Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&root).expect("create temp workspace");
        Self { root }
    }

    pub fn path(&self) -> &Path {
        &self.root
    }

    pub fn write_file(&self, rel: impl AsRef<Path>, content: &str) -> PathBuf {
        let target = self.root.join(rel.as_ref());
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).expect("create parent dirs");
        }
        std::fs::write(&target, content).expect("write temp file");
        target
    }

    pub fn mkdir(&self, rel: impl AsRef<Path>) -> PathBuf {
        let target = self.root.join(rel.as_ref());
        std::fs::create_dir_all(&target).expect("create temp subdir");
        target
    }
}

impl Drop for TempWorkspace {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}
