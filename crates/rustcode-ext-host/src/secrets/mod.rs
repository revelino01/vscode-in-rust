//! Extension-namespaced Secret Storage Manager (`ExtensionContext.secrets`).
//!
//! Delegates persistent storage to `rustcode_platform::OsKeyringSecretStorageBackend`
//! (Windows DPAPI with SHA-256 hashed filenames, macOS native `Security.framework` Keychain C API,
//! Linux freedesktop Secret Service / KDE KWallet over `stdin` pipes — with zero XOR obfuscation
//! fallback). Headless and unit-test callers explicitly use [`MemorySecretBackend`].

use parking_lot::RwLock;
pub use rustcode_platform::os_ux::{encode_secret_filename, MemorySecretBackend};
pub use rustcode_platform::{
    InMemorySecretStorageBackend, OsKeyringSecretStorageBackend, SecretStorageBackend,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SecretChangeEvent {
    pub extension_id: String,
    pub key: String,
}

pub type SecretChangeListener = Arc<dyn Fn(&SecretChangeEvent) + Send + Sync>;

/// Kind of active secret backend for diagnostics (never exposes secret values).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SecretBackendKind {
    InMemory,
    OsNativeKeyring,
    Custom,
}

#[derive(Clone)]
pub struct ExtHostSecretManager {
    backend: Arc<RwLock<Arc<dyn SecretStorageBackend>>>,
    backend_kind: Arc<RwLock<SecretBackendKind>>,
    is_persistent: Arc<AtomicBool>,
    tracked_keys: Arc<RwLock<BTreeMap<String, BTreeSet<String>>>>,
    listeners: Arc<RwLock<Vec<SecretChangeListener>>>,
    pending_events: Arc<RwLock<Vec<SecretChangeEvent>>>,
    revision: Arc<AtomicU64>,
}

impl fmt::Debug for ExtHostSecretManager {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExtHostSecretManager")
            .field("backend_kind", &*self.backend_kind.read())
            .field("is_persistent", &self.is_persistent.load(Ordering::Relaxed))
            .field("extension_count", &self.tracked_keys.read().len())
            .field("revision", &self.revision.load(Ordering::Relaxed))
            .finish()
    }
}

impl Default for ExtHostSecretManager {
    fn default() -> Self {
        Self::new()
    }
}

impl ExtHostSecretManager {
    /// Construct a manager backed by [`MemorySecretBackend`] (headless / unit tests).
    pub fn new() -> Self {
        Self {
            backend: Arc::new(RwLock::new(Arc::new(MemorySecretBackend::new()))),
            backend_kind: Arc::new(RwLock::new(SecretBackendKind::InMemory)),
            is_persistent: Arc::new(AtomicBool::new(false)),
            tracked_keys: Arc::new(RwLock::new(BTreeMap::new())),
            listeners: Arc::new(RwLock::new(Vec::new())),
            pending_events: Arc::new(RwLock::new(Vec::new())),
            revision: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Explicit alias for [`Self::new`] creating an ephemeral in-memory secret manager.
    pub fn new_memory() -> Self {
        Self::new()
    }

    /// Construct a manager backed by the native OS keyring / Windows DPAPI backend
    /// (fails explicitly when no OS keyring daemon is available on Unix; never downgrades to XOR).
    pub fn new_with_os_keyring(
        service_name: impl Into<String>,
        secrets_dir: impl AsRef<Path>,
    ) -> Self {
        let backend = Arc::new(OsKeyringSecretStorageBackend::new(service_name, secrets_dir));
        Self {
            backend: Arc::new(RwLock::new(backend)),
            backend_kind: Arc::new(RwLock::new(SecretBackendKind::OsNativeKeyring)),
            is_persistent: Arc::new(AtomicBool::new(true)),
            tracked_keys: Arc::new(RwLock::new(BTreeMap::new())),
            listeners: Arc::new(RwLock::new(Vec::new())),
            pending_events: Arc::new(RwLock::new(Vec::new())),
            revision: Arc::new(AtomicU64::new(0)),
        }
    }

    pub fn with_backend(self, backend: Arc<dyn SecretStorageBackend>) -> Self {
        self.set_backend(backend);
        self
    }

    pub fn set_backend(&self, backend: Arc<dyn SecretStorageBackend>) {
        *self.backend.write() = backend;
        *self.backend_kind.write() = SecretBackendKind::Custom;
        self.is_persistent.store(true, Ordering::SeqCst);
    }

    pub fn set_os_keyring_backend(
        &self,
        service_name: impl Into<String>,
        secrets_dir: impl AsRef<Path>,
    ) {
        let backend = Arc::new(OsKeyringSecretStorageBackend::new(service_name, secrets_dir));
        *self.backend.write() = backend;
        *self.backend_kind.write() = SecretBackendKind::OsNativeKeyring;
        self.is_persistent.store(true, Ordering::SeqCst);
    }

    pub fn backend_kind(&self) -> SecretBackendKind {
        *self.backend_kind.read()
    }

    pub fn is_persistent(&self) -> bool {
        self.is_persistent.load(Ordering::SeqCst)
    }

    pub fn revision(&self) -> u64 {
        self.revision.load(Ordering::SeqCst)
    }

    pub fn on_did_change<F>(&self, listener: F)
    where
        F: Fn(&SecretChangeEvent) + Send + Sync + 'static,
    {
        self.listeners.write().push(Arc::new(listener));
    }

    pub fn take_pending_events(&self) -> Vec<SecretChangeEvent> {
        std::mem::take(&mut *self.pending_events.write())
    }

    fn emit(&self, ev: SecretChangeEvent) {
        self.revision.fetch_add(1, Ordering::SeqCst);
        self.pending_events.write().push(ev.clone());
        let listeners = self.listeners.read().clone();
        for cb in listeners {
            cb(&ev);
        }
    }

    /// Build a strictly namespaced storage account key so extension A cannot read
    /// or overwrite secrets stored by extension B.
    pub fn namespaced_account(extension_id: &str, key: &str) -> Result<String, String> {
        let ext = extension_id.trim();
        if ext.is_empty()
            || ext.chars().any(char::is_whitespace)
            || ext.contains('\0')
            || ext.contains(':')
            || ext.contains('/')
            || ext.contains('\\')
        {
            return Err(format!("Invalid extensionId '{extension_id}'"));
        }
        if key.is_empty() || key.contains('\0') {
            return Err("Secret key cannot be empty or contain NUL bytes".to_string());
        }
        Ok(format!(
            "rustcode.ext.{}:{}",
            ext.to_ascii_lowercase(),
            key
        ))
    }

    /// SHA-256 hashed on-disk filename corresponding to `(extension_id, key)`.
    pub fn hashed_filename_for(extension_id: &str, key: &str) -> Result<String, String> {
        let account = Self::namespaced_account(extension_id, key)?;
        Ok(encode_secret_filename(&account))
    }

    pub fn get(&self, extension_id: &str, key: &str) -> Result<Option<String>, String> {
        let account = Self::namespaced_account(extension_id, key)?;
        self.backend.read().get_secret(&account)
    }

    pub fn store(&self, extension_id: &str, key: &str, value: &str) -> Result<(), String> {
        let account = Self::namespaced_account(extension_id, key)?;
        self.backend.read().set_secret(&account, value)?;
        let norm_ext = extension_id.trim().to_ascii_lowercase();
        self.tracked_keys
            .write()
            .entry(norm_ext.clone())
            .or_default()
            .insert(key.to_string());
        self.emit(SecretChangeEvent {
            extension_id: norm_ext,
            key: key.to_string(),
        });
        Ok(())
    }

    pub fn delete(&self, extension_id: &str, key: &str) -> Result<(), String> {
        let account = Self::namespaced_account(extension_id, key)?;
        self.backend.read().delete_secret(&account)?;
        let norm_ext = extension_id.trim().to_ascii_lowercase();
        if let Some(set) = self.tracked_keys.write().get_mut(&norm_ext) {
            set.remove(key);
        }
        self.emit(SecretChangeEvent {
            extension_id: norm_ext,
            key: key.to_string(),
        });
        Ok(())
    }

    pub fn list_keys_for_extension(&self, extension_id: &str) -> Vec<String> {
        let norm = extension_id.trim().to_ascii_lowercase();
        self.tracked_keys
            .read()
            .get(&norm)
            .map(|s| s.iter().cloned().collect())
            .unwrap_or_default()
    }

    pub fn handle_rpc_call(&self, method: &str, params: &Value) -> Result<Value, String> {
        let extension_id = params
            .get("extensionId")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "Missing string 'extensionId' parameter".to_string())?;
        let key = params
            .get("key")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "Missing string 'key' parameter".to_string())?;

        match method {
            "secrets.get" => {
                let value = self.get(extension_id, key)?;
                Ok(json!({ "value": value }))
            }
            "secrets.store" => {
                let value = params
                    .get("value")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "Missing string 'value' parameter".to_string())?;
                self.store(extension_id, key, value)?;
                Ok(json!({ "stored": true }))
            }
            "secrets.delete" => {
                self.delete(extension_id, key)?;
                Ok(json!({ "deleted": true }))
            }
            _ => Err(format!("Unsupported secret RPC method: {method}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FailingBackend;
    impl SecretStorageBackend for FailingBackend {
        fn get_secret(&self, _account: &str) -> Result<Option<String>, String> {
            Err("keyring daemon unavailable".to_string())
        }
        fn set_secret(&self, _account: &str, _value: &str) -> Result<(), String> {
            Err("keyring daemon unavailable".to_string())
        }
        fn delete_secret(&self, _account: &str) -> Result<(), String> {
            Err("keyring daemon unavailable".to_string())
        }
    }

    #[test]
    fn test_secret_namespace_isolation_and_rpc() {
        let mgr = ExtHostSecretManager::new_memory();
        assert_eq!(mgr.backend_kind(), SecretBackendKind::InMemory);
        assert!(!mgr.is_persistent());

        mgr.handle_rpc_call(
            "secrets.store",
            &json!({ "extensionId": "GitHub.copilot", "key": "apiToken", "value": "tok_a" }),
        )
        .unwrap();
        mgr.handle_rpc_call(
            "secrets.store",
            &json!({ "extensionId": "Other.ext", "key": "apiToken", "value": "tok_b" }),
        )
        .unwrap();

        let got_a = mgr
            .handle_rpc_call(
                "secrets.get",
                &json!({ "extensionId": "github.copilot", "key": "apiToken" }),
            )
            .unwrap();
        let got_b = mgr
            .handle_rpc_call(
                "secrets.get",
                &json!({ "extensionId": "other.ext", "key": "apiToken" }),
            )
            .unwrap();
        assert_eq!(got_a["value"], json!("tok_a"));
        assert_eq!(got_b["value"], json!("tok_b"));

        // Debug output never contains secret values.
        let dbg = format!("{mgr:?}");
        assert!(!dbg.contains("tok_a"));
        assert!(!dbg.contains("tok_b"));

        // Hashed filename hides extension id & key and blocks traversal.
        let fname =
            ExtHostSecretManager::hashed_filename_for("github.copilot", "../../token:1").unwrap();
        assert_eq!(fname.len(), 68);
        assert!(fname.ends_with(".sec"));
        assert!(!fname.contains("copilot"));
        assert!(!fname.contains(".."));

        // Rejects colon/slash/NUL in extensionId (prevents cross-extension namespace spoofing).
        assert!(ExtHostSecretManager::namespaced_account("a.b:evil", "k").is_err());
        assert!(ExtHostSecretManager::namespaced_account("../evil", "k").is_err());
        assert!(ExtHostSecretManager::namespaced_account("a.b", "k\0v").is_err());

        mgr.handle_rpc_call(
            "secrets.delete",
            &json!({ "extensionId": "GitHub.copilot", "key": "apiToken" }),
        )
        .unwrap();
        assert!(mgr.get("github.copilot", "apiToken").unwrap().is_none());
        assert_eq!(
            mgr.get("other.ext", "apiToken").unwrap().as_deref(),
            Some("tok_b")
        );
        assert_eq!(mgr.take_pending_events().len(), 3);
    }

    #[test]
    fn test_secrets_backend_failure_does_not_track_or_emit() {
        let mgr = ExtHostSecretManager::new().with_backend(Arc::new(FailingBackend));
        assert!(mgr.store("pub.ext", "tok", "secret").is_err());
        assert!(mgr.list_keys_for_extension("pub.ext").is_empty());
        assert!(mgr.take_pending_events().is_empty());
        assert_eq!(mgr.revision(), 0);
    }
}
