//! Extension installer orchestrating download, extraction, manifest discovery, and contribution registration.

use super::bisect::{BisectResponse, ExtensionBisectSession};
use super::client::MarketplaceClient;
use super::downloader::ExtensionDownloader;
use super::signature::{
    parse_ed25519_public_key_pem, verify_vsix_signature, PublisherKeyring,
    SignatureVerificationPolicy, SignatureVerificationResult, TrustedPublisherKey,
};
use super::types::{
    ExtensionEnablementState, ExtensionMetadata, MarketplaceError, PackInstallProgress,
    PackInstallStage,
};
use super::updater::select_rollback_version;
use crate::manifest::{ExtensionLoader, LoadedExtension};
use rustcode_base::disposable::DisposableStore;
use rustcode_platform::commands::CommandRegistry;
use rustcode_platform::theme::ThemeService;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

/// Maximum total extensions resolved in a single transitive `extensionPack`/`extensionDependencies` run.
pub const MAX_PACK_EXTENSIONS: usize = 128;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceEnablementRecord {
    #[serde(default)]
    pub enabled: Vec<String>,
    #[serde(default)]
    pub disabled: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstalledExtensionMeta {
    pub pre_release: bool,
    pub installed_from_vsix: bool,
    pub installed_version: String,
    #[serde(default)]
    pub installed_at_epoch_secs: u64,
}

pub struct ExtensionInstaller {
    client: Arc<MarketplaceClient>,
    extensions_dir: PathBuf,
    signature_policy: SignatureVerificationPolicy,
    keyring: Arc<PublisherKeyring>,
}

impl ExtensionInstaller {
    pub fn new(client: Arc<MarketplaceClient>, extensions_dir: impl Into<PathBuf>) -> Self {
        Self {
            client,
            extensions_dir: extensions_dir.into(),
            signature_policy: SignatureVerificationPolicy::Off,
            keyring: Arc::new(PublisherKeyring::new()),
        }
    }

    pub fn with_signature_verification(
        mut self,
        policy: SignatureVerificationPolicy,
        keyring: Arc<PublisherKeyring>,
    ) -> Self {
        self.signature_policy = policy;
        self.keyring = keyring;
        self
    }

    pub fn signature_policy(&self) -> SignatureVerificationPolicy {
        self.signature_policy
    }

    pub fn keyring(&self) -> &Arc<PublisherKeyring> {
        &self.keyring
    }

    pub fn with_default_dir(client: Arc<MarketplaceClient>) -> Self {
        Self::new(client, ExtensionDownloader::default_extensions_dir())
    }

    pub fn extensions_dir(&self) -> &Path {
        &self.extensions_dir
    }

    pub fn client(&self) -> &Arc<MarketplaceClient> {
        &self.client
    }

    /// Canonical extension ID (`<publisher>.<name>`, or `<name>` if publisher is empty).
    pub fn extension_id(publisher: &str, name: &str) -> String {
        if publisher.is_empty() {
            name.to_string()
        } else {
            format!("{}.{}", publisher, name)
        }
    }

    fn disabled_file_path(&self) -> PathBuf {
        self.extensions_dir.join(".disabled.json")
    }

    fn pinned_file_path(&self) -> PathBuf {
        self.extensions_dir.join(".pinned-versions.json")
    }

    fn workspace_enablement_file_path(&self) -> PathBuf {
        self.extensions_dir.join(".workspace-enablement.json")
    }

    pub fn bisect_file_path(&self) -> PathBuf {
        self.extensions_dir.join(".bisect.json")
    }

    pub fn icon_cache_dir(&self) -> PathBuf {
        self.extensions_dir.join(".icon-cache")
    }

    fn validate_path_segment(
        segment: &str,
        allow_empty: bool,
        field: &str,
    ) -> Result<(), MarketplaceError> {
        if segment.is_empty() {
            if allow_empty {
                return Ok(());
            }
            return Err(MarketplaceError::InvalidManifest(format!(
                "Empty {} path segment",
                field
            )));
        }

        if segment == "."
            || segment == ".."
            || segment.starts_with('.')
            || segment.ends_with('.')
            || segment.ends_with(' ')
            || segment.contains('/')
            || segment.contains('\\')
            || segment.contains('\0')
            || segment.contains(':')
            || segment.contains("..")
            || segment.chars().any(|c| c.is_control() || c.is_whitespace())
        {
            return Err(MarketplaceError::InvalidManifest(format!(
                "Invalid {} path segment '{}': unsafe characters or path traversal",
                field, segment
            )));
        }

        // `+` appears in semver build metadata, so versions and install folders derived from
        // them (`publisher.name-1.0.0+build`) may contain it.
        let allowed_chars = if field == "version" || field == "folder_name" {
            segment
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '+'))
        } else {
            segment
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        };
        if !allowed_chars {
            return Err(MarketplaceError::InvalidManifest(format!(
                "Invalid {} path segment '{}': unsupported characters for install directory",
                field, segment
            )));
        }

        let base_upper = segment
            .split('.')
            .next()
            .unwrap_or("")
            .to_ascii_uppercase();
        if matches!(
            base_upper.as_str(),
            "CON"
                | "PRN"
                | "AUX"
                | "NUL"
                | "COM1"
                | "COM2"
                | "COM3"
                | "COM4"
                | "COM5"
                | "COM6"
                | "COM7"
                | "COM8"
                | "COM9"
                | "LPT1"
                | "LPT2"
                | "LPT3"
                | "LPT4"
                | "LPT5"
                | "LPT6"
                | "LPT7"
                | "LPT8"
                | "LPT9"
        ) {
            return Err(MarketplaceError::InvalidManifest(format!(
                "Invalid {} path segment '{}': reserved OS device name",
                field, segment
            )));
        }

        let mut comps = Path::new(segment).components();
        match (comps.next(), comps.next()) {
            (Some(Component::Normal(_)), None) => Ok(()),
            _ => Err(MarketplaceError::InvalidManifest(format!(
                "Invalid {} path segment '{}': must be a single normal component",
                field, segment
            ))),
        }
    }

    /// Derive a sanitized, deterministic install folder name (`publisher.name-version`) from
    /// manifest identifiers, rejecting unsafe traversal/reserved segments.
    pub fn sanitized_install_dir_name(
        publisher: &str,
        name: &str,
        version: &str,
    ) -> Result<String, MarketplaceError> {
        Self::validate_path_segment(publisher, true, "publisher")?;
        Self::validate_path_segment(name, false, "name")?;
        Self::validate_path_segment(version, true, "version")?;
        Ok(if publisher.is_empty() {
            if version.is_empty() {
                name.to_string()
            } else {
                format!("{}-{}", name, version)
            }
        } else if version.is_empty() {
            format!("{}.{}", publisher, name)
        } else {
            format!("{}.{}-{}", publisher, name, version)
        })
    }

    fn validate_target_dir(&self, folder_name: &str) -> Result<PathBuf, MarketplaceError> {
        Self::validate_path_segment(folder_name, false, "folder_name")?;
        if folder_name.starts_with('.') {
            return Err(MarketplaceError::InvalidManifest(format!(
                "Invalid folder_name '{}': dot-prefixed folder names are not allowed",
                folder_name
            )));
        }
        let target_dir = self.extensions_dir.join(folder_name);
        if target_dir.parent() != Some(self.extensions_dir.as_path()) {
            return Err(MarketplaceError::InvalidManifest(format!(
                "Target directory '{}' escapes extensions directory",
                folder_name
            )));
        }
        if let Ok(meta) = std::fs::symlink_metadata(&target_dir) {
            let is_link = meta.file_type().is_symlink() || {
                #[cfg(windows)]
                {
                    use std::os::windows::fs::MetadataExt;
                    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
                    (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
                        && std::fs::read_link(&target_dir).is_ok()
                }
                #[cfg(not(windows))]
                {
                    false
                }
            };
            if is_link {
                return Err(MarketplaceError::InvalidManifest(format!(
                    "Target directory '{}' cannot be a symlink",
                    folder_name
                )));
            }
        }
        Ok(target_dir)
    }

    fn resolve_contribution_path(
        root_dir: &Path,
        contrib_path: &str,
        kind: &str,
    ) -> Result<PathBuf, MarketplaceError> {
        if contrib_path.is_empty() || contrib_path.contains('\0') || contrib_path.contains('\\') {
            return Err(MarketplaceError::InvalidManifest(format!(
                "Invalid {} contribution path '{}': unsafe path characters",
                kind, contrib_path
            )));
        }

        let mut rel_buf = PathBuf::new();
        for comp in Path::new(contrib_path).components() {
            match comp {
                Component::CurDir => {}
                Component::Normal(part) => rel_buf.push(part),
                Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                    return Err(MarketplaceError::InvalidManifest(format!(
                        "Invalid {} contribution path '{}': path escapes extension root",
                        kind, contrib_path
                    )));
                }
            }
        }

        if rel_buf.as_os_str().is_empty() {
            return Err(MarketplaceError::InvalidManifest(format!(
                "Invalid {} contribution path '{}': empty relative path",
                kind, contrib_path
            )));
        }

        let resolved = root_dir.join(&rel_buf);
        if !resolved.starts_with(root_dir) {
            return Err(MarketplaceError::InvalidManifest(format!(
                "Invalid {} contribution path '{}': resolved path outside extension root",
                kind, contrib_path
            )));
        }

        if root_dir.exists() {
            let canon_root = std::fs::canonicalize(root_dir).map_err(|_| {
                MarketplaceError::InvalidManifest(format!(
                    "Invalid {} contribution path '{}': failed to resolve extension root",
                    kind, contrib_path
                ))
            })?;
            // Walk up to the deepest existing component so escaping symlink/junction ancestors
            // are caught even when the leaf file does not exist yet.
            let mut probe = resolved.as_path();
            while std::fs::symlink_metadata(probe).is_err() {
                match probe.parent() {
                    Some(parent) if parent != root_dir && parent.starts_with(root_dir) => {
                        probe = parent;
                    }
                    _ => {
                        probe = root_dir;
                        break;
                    }
                }
            }
            if probe != root_dir {
                let canon_probe = std::fs::canonicalize(probe).map_err(|_| {
                    MarketplaceError::InvalidManifest(format!(
                        "Invalid {} contribution path '{}': invalid or broken symlink target",
                        kind, contrib_path
                    ))
                })?;
                if !rustcode_platform::path_starts_with(&canon_probe, &canon_root) {
                    return Err(MarketplaceError::InvalidManifest(format!(
                        "Invalid {} contribution path '{}': symlink escapes extension root",
                        kind, contrib_path
                    )));
                }
            }
        }

        Ok(resolved)
    }

    /// Install an extension directly from raw `.vsix` archive bytes.
    pub fn install_from_vsix(
        &self,
        vsix_bytes: &[u8],
        custom_folder_name: Option<&str>,
    ) -> Result<LoadedExtension, MarketplaceError> {
        self.install_from_vsix_with_sha256(vsix_bytes, None, custom_folder_name)
    }

    /// Install an extension directly from raw `.vsix` bytes with optional SHA-256 verification.
    pub fn install_from_vsix_with_sha256(
        &self,
        vsix_bytes: &[u8],
        expected_sha256: Option<&str>,
        custom_folder_name: Option<&str>,
    ) -> Result<LoadedExtension, MarketplaceError> {
        if let Some(expected) = expected_sha256 {
            ExtensionDownloader::verify_sha256(vsix_bytes, expected)?;
        }
        let manifest = ExtensionDownloader::read_manifest_from_vsix(vsix_bytes)?;
        let derived_folder = Self::sanitized_install_dir_name(
            &manifest.publisher,
            &manifest.name,
            &manifest.version,
        )?;

        let folder_name = if let Some(custom) = custom_folder_name {
            custom.to_string()
        } else {
            derived_folder
        };

        let target_dir = self.validate_target_dir(&folder_name)?;
        let unpacked_manifest = ExtensionDownloader::unpack_vsix(vsix_bytes, &target_dir)?;
        let _ = self.write_installed_meta(
            &target_dir,
            &InstalledExtensionMeta {
                pre_release: false,
                installed_from_vsix: true,
                installed_version: unpacked_manifest.version.clone(),
                installed_at_epoch_secs: now_epoch_secs(),
            },
        );

        Ok(LoadedExtension {
            root_dir: target_dir,
            manifest: unpacked_manifest,
            is_activated: false,
        })
    }

    /// Install a `.vsix` payload after enforcing cryptographic Ed25519 publisher signature
    /// verification under this installer's configured [`SignatureVerificationPolicy`] and keyring.
    pub fn install_from_vsix_verified(
        &self,
        vsix_bytes: &[u8],
        signature_bytes: Option<&[u8]>,
        expected_sha256: Option<&str>,
        custom_folder_name: Option<&str>,
    ) -> Result<(LoadedExtension, SignatureVerificationResult), MarketplaceError> {
        let manifest_preview = ExtensionDownloader::read_manifest_from_vsix(vsix_bytes)?;
        let sig_res = verify_vsix_signature(
            vsix_bytes,
            &manifest_preview.publisher,
            signature_bytes,
            &self.keyring,
            self.signature_policy,
        )?;
        let loaded =
            self.install_from_vsix_with_sha256(vsix_bytes, expected_sha256, custom_folder_name)?;
        Ok((loaded, sig_res))
    }

    /// Install an extension directly from a `.vsix` file path on disk.
    pub fn install_from_vsix_file(
        &self,
        vsix_path: &Path,
    ) -> Result<LoadedExtension, MarketplaceError> {
        if !vsix_path.is_file() {
            return Err(MarketplaceError::NotFound(format!(
                "VSIX file not found: {}",
                vsix_path.display()
            )));
        }
        let is_vsix = vsix_path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("vsix"));
        if !is_vsix {
            return Err(MarketplaceError::InvalidManifest(format!(
                "Expected a .vsix package file, got '{}'",
                vsix_path.display()
            )));
        }
        let bytes = std::fs::read(vsix_path)?;
        self.install_from_vsix(&bytes, None)
    }

    pub fn read_installed_meta(&self, root_dir: &Path) -> Option<InstalledExtensionMeta> {
        let raw = std::fs::read_to_string(root_dir.join(".metadata.json")).ok()?;
        serde_json::from_str(&raw).ok()
    }

    pub fn write_installed_meta(
        &self,
        root_dir: &Path,
        meta: &InstalledExtensionMeta,
    ) -> Result<(), MarketplaceError> {
        let content = serde_json::to_string_pretty(meta)
            .map_err(|e| MarketplaceError::Serialization(e.to_string()))?;
        std::fs::write(root_dir.join(".metadata.json"), content)?;
        Ok(())
    }

    /// Verify a downloaded `.vsix` against the registry signature under the configured policy.
    ///
    /// Open VSX signs every package with one registry-wide key advertised in the extension
    /// metadata, so no publisher needs a key of its own. That key is trusted when it is served
    /// by the configured marketplace itself (same host). Keyring entries (per publisher or
    /// `"*"`) are trusted too. A tampered or wrongly signed package is always rejected.
    ///
    /// Under `Warn`, a package whose signature can't be checked because no key is available
    /// installs with a warning, exactly like an unsigned one. `Strict` rejects it.
    async fn verify_marketplace_signature(
        &self,
        meta: &ExtensionMetadata,
        namespace: &str,
        vsix_bytes: &[u8],
    ) -> Result<(), MarketplaceError> {
        if self.signature_policy == SignatureVerificationPolicy::Off {
            return Ok(());
        }
        let sig_bytes = match meta.signature_url() {
            Some(url) => match self.client.download_signature(url).await {
                Ok(b) => Some(b),
                Err(MarketplaceError::NotFound(_)) => None,
                Err(err) => return Err(err),
            },
            None => None,
        };

        let mut keyring = PublisherKeyring::clone(&self.keyring);
        let has_trusted_key = |keyring: &PublisherKeyring| {
            keyring.keys.iter().any(|k| {
                !k.revoked && (k.publisher == "*" || k.publisher.eq_ignore_ascii_case(namespace))
            })
        };
        if sig_bytes.is_some() && !has_trusted_key(&keyring) {
            if let Some(url) = meta.public_key_url() {
                let same_host = url_host(url).is_some()
                    && url_host(url) == url_host(self.client.base_url());
                if same_host || self.signature_policy == SignatureVerificationPolicy::Warn {
                    let pem = self.client.download_signature(url).await?;
                    keyring.add_key(TrustedPublisherKey::from_raw_bytes(
                        "*",
                        url,
                        &parse_ed25519_public_key_pem(&pem)?,
                    ));
                }
            }
        }

        if sig_bytes.is_some()
            && !has_trusted_key(&keyring)
            && self.signature_policy == SignatureVerificationPolicy::Warn
        {
            eprintln!(
                "[extensions] warning: the signature of {namespace} could not be checked \
                 because the marketplace gave no public key; installing as unsigned \
                 (extensions.verifySignature = warn)"
            );
            return Ok(());
        }

        verify_vsix_signature(
            vsix_bytes,
            namespace,
            sig_bytes.as_deref(),
            &keyring,
            self.signature_policy,
        )?;
        Ok(())
    }

    /// Download and install an extension from Open VSX by namespace and extension name.
    pub async fn install_from_marketplace(
        &self,
        namespace: &str,
        name: &str,
        version: Option<&str>,
    ) -> Result<LoadedExtension, MarketplaceError> {
        self.install_from_marketplace_with_options(namespace, name, version, false)
            .await
    }

    /// Download and install an extension from Open VSX with explicit pre-release option.
    pub async fn install_from_marketplace_with_options(
        &self,
        namespace: &str,
        name: &str,
        version: Option<&str>,
        pre_release: bool,
    ) -> Result<LoadedExtension, MarketplaceError> {
        Self::validate_path_segment(namespace, false, "namespace")?;
        Self::validate_path_segment(name, false, "name")?;

        let meta = if let Some(v) = version {
            Self::validate_path_segment(v, false, "version")?;
            match self.client.get_version_metadata(namespace, name, v).await {
                Ok(m) => m,
                Err(MarketplaceError::NotFound(_)) => {
                    self.client.get_extension_metadata(namespace, name).await?
                }
                Err(err) => return Err(err),
            }
        } else if pre_release {
            self.client.get_prerelease_metadata(namespace, name).await?
        } else {
            self.client.get_extension_metadata(namespace, name).await?
        };

        Self::validate_path_segment(&meta.version, false, "version")?;

        let download_url = meta.resolved_download_url().ok_or_else(|| {
            MarketplaceError::MissingDownloadUrl(format!("{}.{}", namespace, name))
        })?;

        let vsix_bytes = self.client.download_vsix(&download_url).await?;
        if let Some(sha_ref) = meta.resolved_sha256() {
            if meta.download_matches_primary_sha256(&download_url) {
                let expected_hex = self.client.resolve_sha256_digest(&sha_ref).await?;
                ExtensionDownloader::verify_sha256(&vsix_bytes, &expected_hex)?;
            }
        }
        self.verify_marketplace_signature(&meta, namespace, &vsix_bytes)
            .await?;

        let folder_name = Self::sanitized_install_dir_name(namespace, name, &meta.version)?;
        let target_dir = self.validate_target_dir(&folder_name)?;

        let manifest = ExtensionDownloader::unpack_vsix(&vsix_bytes, &target_dir)?;
        Self::sanitized_install_dir_name(&manifest.publisher, &manifest.name, &manifest.version)?;
        let _ = self.write_installed_meta(
            &target_dir,
            &InstalledExtensionMeta {
                pre_release: pre_release || meta.pre_release,
                installed_from_vsix: false,
                installed_version: manifest.version.clone(),
                installed_at_epoch_secs: now_epoch_secs(),
            },
        );
        self.prune_superseded_versions(&manifest.publisher, &manifest.name, &target_dir);

        Ok(LoadedExtension {
            root_dir: target_dir,
            manifest,
            is_activated: false,
        })
    }

    /// Install an exact published version (`"Install Specific Version"`), returning `NotFound`
    /// if the requested version does not exist (never silently upgrading to latest). When
    /// `pin_for_rollback` is `true`, pins the extension so scheduled auto-updates will not
    /// overwrite the chosen rollback version.
    pub async fn install_specific_version(
        &self,
        namespace: &str,
        name: &str,
        version: &str,
        pin_for_rollback: bool,
    ) -> Result<LoadedExtension, MarketplaceError> {
        Self::validate_path_segment(namespace, false, "namespace")?;
        Self::validate_path_segment(name, false, "name")?;
        Self::validate_path_segment(version, false, "version")?;

        let meta = self
            .client
            .get_version_metadata(namespace, name, version)
            .await?;
        let download_url = meta.resolved_download_url().ok_or_else(|| {
            MarketplaceError::MissingDownloadUrl(format!("{}.{}@{}", namespace, name, version))
        })?;
        let vsix_bytes = self.client.download_vsix(&download_url).await?;
        if let Some(sha_ref) = meta.resolved_sha256() {
            if meta.download_matches_primary_sha256(&download_url) {
                let expected_hex = self.client.resolve_sha256_digest(&sha_ref).await?;
                ExtensionDownloader::verify_sha256(&vsix_bytes, &expected_hex)?;
            }
        }
        self.verify_marketplace_signature(&meta, namespace, &vsix_bytes)
            .await?;

        let folder_name = Self::sanitized_install_dir_name(namespace, name, &meta.version)?;
        let target_dir = self.validate_target_dir(&folder_name)?;
        let manifest = ExtensionDownloader::unpack_vsix(&vsix_bytes, &target_dir)?;
        let _ = self.write_installed_meta(
            &target_dir,
            &InstalledExtensionMeta {
                pre_release: meta.pre_release,
                installed_from_vsix: false,
                installed_version: manifest.version.clone(),
                installed_at_epoch_secs: now_epoch_secs(),
            },
        );
        self.prune_superseded_versions(&manifest.publisher, &manifest.name, &target_dir);

        let id = Self::extension_id(&manifest.publisher, &manifest.name);
        if pin_for_rollback {
            self.pin_version(&id, &manifest.version)?;
        } else {
            let _ = self.unpin_version(&id);
        }

        Ok(LoadedExtension {
            root_dir: target_dir,
            manifest,
            is_activated: false,
        })
    }

    /// Roll back an installed extension to the highest published SemVer 2.0 version strictly
    /// older than the currently installed version (selected via lifted `marketplace_query`),
    /// pinning it against future auto-updates.
    pub async fn rollback_to_previous_version(
        &self,
        namespace: &str,
        name: &str,
    ) -> Result<LoadedExtension, MarketplaceError> {
        let target_id = Self::extension_id(namespace, name);
        let current = self
            .list_installed()
            .into_iter()
            .find(|e| {
                Self::extension_id(&e.manifest.publisher, &e.manifest.name)
                    .eq_ignore_ascii_case(&target_id)
            })
            .ok_or_else(|| {
                MarketplaceError::NotFound(format!("Extension '{}' is not installed", target_id))
            })?;
        let versions = self
            .client
            .list_extension_versions(namespace, name)
            .await?;
        let prev = select_rollback_version(&versions, &current.manifest.version).ok_or_else(
            || {
                MarketplaceError::NotFound(format!(
                    "No older version available to roll back '{}' from v{}",
                    target_id, current.manifest.version
                ))
            },
        )?;
        self.install_specific_version(namespace, name, &prev, true)
            .await
    }

    /// Load rollback-pinned extension versions (`lowercase id -> pinned version`).
    pub fn load_pinned_versions(&self) -> BTreeMap<String, String> {
        let Ok(raw) = std::fs::read_to_string(self.pinned_file_path()) else {
            return BTreeMap::new();
        };
        serde_json::from_str::<BTreeMap<String, String>>(&raw).unwrap_or_default()
    }

    pub fn pinned_version(&self, id: &str) -> Option<String> {
        let key = id.trim().to_ascii_lowercase();
        if key.is_empty() {
            return None;
        }
        self.load_pinned_versions().remove(&key)
    }

    pub fn pin_version(&self, id: &str, version: &str) -> Result<(), MarketplaceError> {
        let key = id.trim().to_ascii_lowercase();
        let ver = version.trim();
        if key.is_empty() || ver.is_empty() {
            return Err(MarketplaceError::InvalidManifest(
                "Extension ID and version cannot be empty when pinning".to_string(),
            ));
        }
        std::fs::create_dir_all(&self.extensions_dir)?;
        let mut pins = self.load_pinned_versions();
        pins.insert(key, ver.to_string());
        write_json_atomic(&self.pinned_file_path(), &pins)
    }

    pub fn unpin_version(&self, id: &str) -> Result<bool, MarketplaceError> {
        let key = id.trim().to_ascii_lowercase();
        if key.is_empty() || !self.pinned_file_path().exists() {
            return Ok(false);
        }
        let mut pins = self.load_pinned_versions();
        let removed = pins.remove(&key).is_some();
        if removed {
            write_json_atomic(&self.pinned_file_path(), &pins)?;
        }
        Ok(removed)
    }

    fn prune_superseded_versions(&self, publisher: &str, name: &str, keep_dir: &Path) {
        let Ok(entries) = std::fs::read_dir(&self.extensions_dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path == keep_dir || !path.is_dir() {
                continue;
            }
            let manifest_path = path.join("package.json");
            let Ok(raw) = std::fs::read_to_string(&manifest_path) else {
                continue;
            };
            if let Ok(old_manifest) = ExtensionLoader::parse_manifest(&raw) {
                if old_manifest.publisher.eq_ignore_ascii_case(publisher)
                    && old_manifest.name.eq_ignore_ascii_case(name)
                {
                    let _ = std::fs::remove_dir_all(&path);
                }
            }
        }
    }

    /// Install an extension along with any transitive `extensionPack` and `extensionDependencies`,
    /// protecting against dependency cycles and skipping already-installed extensions.
    pub async fn install_with_pack(
        &self,
        namespace: &str,
        name: &str,
        pre_release: bool,
    ) -> Result<Vec<LoadedExtension>, MarketplaceError> {
        self.install_with_pack_with_progress(namespace, name, pre_release, |_| {})
            .await
    }

    /// Install an extension plus all transitive `extensionPack` and `extensionDependencies`,
    /// emitting [`PackInstallProgress`] notifications and guarding against cycles and oversized packs.
    pub async fn install_with_pack_with_progress<F>(
        &self,
        namespace: &str,
        name: &str,
        pre_release: bool,
        mut on_progress: F,
    ) -> Result<Vec<LoadedExtension>, MarketplaceError>
    where
        F: FnMut(PackInstallProgress),
    {
        let already_installed: HashSet<String> = self
            .list_installed()
            .into_iter()
            .map(|e| e.id().to_ascii_lowercase())
            .collect();
        let mut visited: HashSet<String> = already_installed.clone();

        let mut queue: VecDeque<(String, String, bool)> = VecDeque::new();
        let root_id = Self::extension_id(namespace, name);
        let root_lower = root_id.to_ascii_lowercase();
        visited.remove(&root_lower);
        queue.push_back((namespace.to_string(), name.to_string(), pre_release));

        let mut discovered_total: usize = 1;
        let mut processed_index: usize = 0;
        let mut installed = Vec::new();
        while let Some((ns, ext_name, is_pre)) = queue.pop_front() {
            let ext_id = Self::extension_id(&ns, &ext_name);
            let id_lower = ext_id.to_ascii_lowercase();
            if !visited.insert(id_lower.clone()) {
                if already_installed.contains(&id_lower) {
                    on_progress(PackInstallProgress {
                        extension_id: ext_id,
                        current_index: processed_index,
                        total_discovered: discovered_total,
                        stage: PackInstallStage::SkippedAlreadyInstalled,
                    });
                }
                continue;
            }
            if installed.len() >= MAX_PACK_EXTENSIONS {
                return Err(MarketplaceError::InvalidManifest(format!(
                    "Extension pack exceeded maximum transitive limit ({})",
                    MAX_PACK_EXTENSIONS
                )));
            }
            processed_index += 1;
            on_progress(PackInstallProgress {
                extension_id: ext_id.clone(),
                current_index: processed_index,
                total_discovered: discovered_total,
                stage: PackInstallStage::Downloading,
            });
            let ext = self
                .install_from_marketplace_with_options(&ns, &ext_name, None, is_pre)
                .await?;
            on_progress(PackInstallProgress {
                extension_id: ext_id.clone(),
                current_index: processed_index,
                total_discovered: discovered_total,
                stage: PackInstallStage::Installing,
            });

            for dep_id in ext
                .manifest
                .extension_pack
                .iter()
                .chain(ext.manifest.extension_dependencies.iter())
            {
                if let Some((dep_ns, dep_name)) = dep_id.trim().split_once('.') {
                    let dep_lower = dep_id.trim().to_ascii_lowercase();
                    if already_installed.contains(&dep_lower) {
                        on_progress(PackInstallProgress {
                            extension_id: dep_id.trim().to_string(),
                            current_index: processed_index,
                            total_discovered: discovered_total,
                            stage: PackInstallStage::SkippedAlreadyInstalled,
                        });
                    } else if !visited.contains(&dep_lower)
                        && !queue.iter().any(|(qns, qnm, _)| {
                            Self::extension_id(qns, qnm).eq_ignore_ascii_case(&dep_lower)
                        })
                    {
                        discovered_total += 1;
                        queue.push_back((dep_ns.to_string(), dep_name.to_string(), false));
                        on_progress(PackInstallProgress {
                            extension_id: dep_id.trim().to_string(),
                            current_index: processed_index,
                            total_discovered: discovered_total,
                            stage: PackInstallStage::Discovering,
                        });
                    }
                }
            }
            on_progress(PackInstallProgress {
                extension_id: ext_id,
                current_index: processed_index,
                total_discovered: discovered_total,
                stage: PackInstallStage::Completed,
            });
            installed.push(ext);
        }

        Ok(installed)
    }

    /// List installed extensions by scanning `self.extensions_dir` subdirectories for `package.json`.
    pub fn list_installed(&self) -> Vec<LoadedExtension> {
        if !self.extensions_dir.is_dir() {
            return Vec::new();
        }

        let Ok(entries) = std::fs::read_dir(&self.extensions_dir) else {
            return Vec::new();
        };

        let mut installed = Vec::new();
        for entry in entries.flatten() {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if !ft.is_dir() {
                continue;
            }
            let dir_path = entry.path();
            let manifest_path = dir_path.join("package.json");
            if !manifest_path.is_file() {
                continue;
            }
            let Ok(raw) = std::fs::read_to_string(&manifest_path) else {
                continue;
            };
            if let Ok(manifest) = ExtensionLoader::parse_manifest(&raw) {
                installed.push(LoadedExtension {
                    root_dir: dir_path,
                    manifest,
                    is_activated: false,
                });
            }
        }

        installed.sort_by(|a, b| {
            (
                a.manifest.publisher.to_ascii_lowercase(),
                a.manifest.name.to_ascii_lowercase(),
                &a.manifest.version,
                &a.root_dir,
            )
                .cmp(&(
                    b.manifest.publisher.to_ascii_lowercase(),
                    b.manifest.name.to_ascii_lowercase(),
                    &b.manifest.version,
                    &b.root_dir,
                ))
        });

        installed
    }

    /// Load the set of disabled extension IDs from `.disabled.json` (read-only when absent).
    pub fn load_disabled_set(&self) -> HashSet<String> {
        let path = self.disabled_file_path();
        let Ok(raw) = std::fs::read_to_string(path) else {
            return HashSet::new();
        };
        serde_json::from_str::<Vec<String>>(&raw)
            .map(|list| list.into_iter().collect())
            .unwrap_or_default()
    }

    /// Check whether an extension ID is enabled (true by default when not in `.disabled.json`).
    pub fn is_enabled(&self, id: &str) -> bool {
        let trimmed = id.trim();
        if trimmed.is_empty() {
            return true;
        }
        !self
            .load_disabled_set()
            .iter()
            .any(|entry| entry.trim().eq_ignore_ascii_case(trimmed))
    }

    /// Persist enabled/disabled state for an extension ID in `<extensions_dir>/.disabled.json`.
    pub fn set_enabled(&self, id: &str, enabled: bool) -> Result<(), MarketplaceError> {
        let trimmed = id.trim();
        if trimmed.is_empty() {
            return Err(MarketplaceError::InvalidManifest(
                "Extension ID cannot be empty".to_string(),
            ));
        }

        std::fs::create_dir_all(&self.extensions_dir)?;
        let mut disabled = self.load_disabled_set();
        disabled.retain(|entry| !entry.trim().eq_ignore_ascii_case(trimmed));
        if !enabled {
            disabled.insert(trimmed.to_string());
        }

        let mut sorted: Vec<String> = disabled.into_iter().collect();
        sorted.sort_by_key(|a| a.to_ascii_lowercase());
        let json_str = serde_json::to_string_pretty(&sorted)
            .map_err(|e| MarketplaceError::Serialization(e.to_string()))?;
        std::fs::write(self.disabled_file_path(), json_str)?;
        Ok(())
    }

    fn write_disabled_list(&self, disabled_ids: &[String]) -> Result<(), MarketplaceError> {
        std::fs::create_dir_all(&self.extensions_dir)?;
        let mut sorted: Vec<String> = disabled_ids
            .iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        sorted.sort_by_key(|a| a.to_ascii_lowercase());
        sorted.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
        write_json_atomic(&self.disabled_file_path(), &sorted)
    }

    /// Load workspace-scoped enable/disable override map (`workspace_id -> record`).
    pub fn load_workspace_enablement(&self) -> BTreeMap<String, WorkspaceEnablementRecord> {
        let Ok(raw) = std::fs::read_to_string(self.workspace_enablement_file_path()) else {
            return BTreeMap::new();
        };
        serde_json::from_str::<BTreeMap<String, WorkspaceEnablementRecord>>(&raw)
            .unwrap_or_default()
    }

    fn normalize_workspace_key(workspace_id: &str) -> Result<String, MarketplaceError> {
        let trimmed = workspace_id.trim();
        if trimmed.is_empty() {
            return Err(MarketplaceError::InvalidManifest(
                "Workspace identifier cannot be empty".to_string(),
            ));
        }
        Ok(trimmed.trim_end_matches(['/', '\\']).to_string())
    }

    /// Enable an extension strictly for `workspace_id` (overrides global disable inside that workspace).
    pub fn enable_for_workspace(
        &self,
        id: &str,
        workspace_id: &str,
    ) -> Result<(), MarketplaceError> {
        let trimmed = id.trim();
        if trimmed.is_empty() {
            return Err(MarketplaceError::InvalidManifest(
                "Extension ID cannot be empty".to_string(),
            ));
        }
        let ws_key = Self::normalize_workspace_key(workspace_id)?;
        std::fs::create_dir_all(&self.extensions_dir)?;
        let mut map = self.load_workspace_enablement();
        let rec = map.entry(ws_key).or_default();
        rec.disabled
            .retain(|e| !e.trim().eq_ignore_ascii_case(trimmed));
        if !rec
            .enabled
            .iter()
            .any(|e| e.trim().eq_ignore_ascii_case(trimmed))
        {
            rec.enabled.push(trimmed.to_string());
            rec.enabled.sort_by_key(|s| s.to_ascii_lowercase());
        }
        write_json_atomic(&self.workspace_enablement_file_path(), &map)
    }

    /// Disable an extension strictly for `workspace_id` (overrides global enable inside that workspace).
    pub fn disable_for_workspace(
        &self,
        id: &str,
        workspace_id: &str,
    ) -> Result<(), MarketplaceError> {
        let trimmed = id.trim();
        if trimmed.is_empty() {
            return Err(MarketplaceError::InvalidManifest(
                "Extension ID cannot be empty".to_string(),
            ));
        }
        let ws_key = Self::normalize_workspace_key(workspace_id)?;
        std::fs::create_dir_all(&self.extensions_dir)?;
        let mut map = self.load_workspace_enablement();
        let rec = map.entry(ws_key).or_default();
        rec.enabled
            .retain(|e| !e.trim().eq_ignore_ascii_case(trimmed));
        if !rec
            .disabled
            .iter()
            .any(|e| e.trim().eq_ignore_ascii_case(trimmed))
        {
            rec.disabled.push(trimmed.to_string());
            rec.disabled.sort_by_key(|s| s.to_ascii_lowercase());
        }
        write_json_atomic(&self.workspace_enablement_file_path(), &map)
    }

    /// Clear any workspace-scoped enable/disable override for `id` in `workspace_id`.
    pub fn clear_workspace_override(
        &self,
        id: &str,
        workspace_id: &str,
    ) -> Result<bool, MarketplaceError> {
        let trimmed = id.trim();
        if trimmed.is_empty() || !self.workspace_enablement_file_path().exists() {
            return Ok(false);
        }
        let ws_key = Self::normalize_workspace_key(workspace_id)?;
        let mut map = self.load_workspace_enablement();
        let mut changed = false;
        if let Some(rec) = map.get_mut(&ws_key) {
            let before = rec.enabled.len() + rec.disabled.len();
            rec.enabled
                .retain(|e| !e.trim().eq_ignore_ascii_case(trimmed));
            rec.disabled
                .retain(|e| !e.trim().eq_ignore_ascii_case(trimmed));
            changed = rec.enabled.len() + rec.disabled.len() != before;
            if rec.enabled.is_empty() && rec.disabled.is_empty() {
                map.remove(&ws_key);
            }
        }
        if changed {
            write_json_atomic(&self.workspace_enablement_file_path(), &map)?;
        }
        Ok(changed)
    }

    /// Resolve effective [`ExtensionEnablementState`] combining workspace override (when present)
    /// and global `.disabled.json`.
    pub fn enablement_state(
        &self,
        id: &str,
        workspace_id: Option<&str>,
    ) -> ExtensionEnablementState {
        let trimmed = id.trim();
        if trimmed.is_empty() {
            return ExtensionEnablementState::EnabledGlobally;
        }
        if let Some(ws_raw) = workspace_id.map(str::trim).filter(|s| !s.is_empty()) {
            let ws_key = ws_raw.trim_end_matches(['/', '\\']);
            let map = self.load_workspace_enablement();
            if let Some(rec) = map.get(ws_key) {
                if rec
                    .enabled
                    .iter()
                    .any(|e| e.trim().eq_ignore_ascii_case(trimmed))
                {
                    return ExtensionEnablementState::EnabledWorkspace;
                }
                if rec
                    .disabled
                    .iter()
                    .any(|e| e.trim().eq_ignore_ascii_case(trimmed))
                {
                    return ExtensionEnablementState::DisabledWorkspace;
                }
            }
        }
        if self.is_enabled(trimmed) {
            ExtensionEnablementState::EnabledGlobally
        } else {
            ExtensionEnablementState::DisabledGlobally
        }
    }

    pub fn is_enabled_in_workspace(&self, id: &str, workspace_id: Option<&str>) -> bool {
        self.enablement_state(id, workspace_id).is_enabled()
    }

    /// Load an active or finished persisted Extension Bisect session (if present).
    pub fn load_bisect_session(&self) -> Result<Option<ExtensionBisectSession>, MarketplaceError> {
        ExtensionBisectSession::load_from_file(&self.bisect_file_path())
    }

    /// Start a new Extension Bisect session over currently enabled installed extensions,
    /// persisting `.bisect.json` and updating `.disabled.json` for step 1.
    pub fn start_bisect_session(&self) -> Result<ExtensionBisectSession, MarketplaceError> {
        let orig_disabled: Vec<String> = self.load_disabled_set().into_iter().collect();
        let enabled_ids: Vec<String> = self
            .list_installed()
            .into_iter()
            .map(|e| Self::extension_id(&e.manifest.publisher, &e.manifest.name))
            .filter(|id| self.is_enabled(id))
            .collect();
        let session = ExtensionBisectSession::start(enabled_ids, orig_disabled);
        if session.is_running() {
            self.write_disabled_list(&session.effective_disabled_ids())?;
            session.save_to_file(&self.bisect_file_path())?;
        }
        Ok(session)
    }

    /// Record user bisect feedback (`Good`, `Bad`, `CantReproduce`), update `.disabled.json`,
    /// and automatically restore the original disabled list when bisect finishes.
    pub fn respond_bisect_session(
        &self,
        response: BisectResponse,
    ) -> Result<ExtensionBisectSession, MarketplaceError> {
        let mut session = self.load_bisect_session()?.ok_or_else(|| {
            MarketplaceError::NotFound("No active Extension Bisect session".to_string())
        })?;
        session.respond(response);
        if session.is_running() {
            self.write_disabled_list(&session.effective_disabled_ids())?;
            session.save_to_file(&self.bisect_file_path())?;
        } else {
            self.write_disabled_list(&session.original_disabled_ids)?;
            let _ = std::fs::remove_file(self.bisect_file_path());
        }
        Ok(session)
    }

    /// Stop an active Extension Bisect session, restoring original enabled/disabled extensions.
    pub fn stop_bisect_session(&self) -> Result<Option<ExtensionBisectSession>, MarketplaceError> {
        let Some(mut session) = self.load_bisect_session()? else {
            return Ok(None);
        };
        session.stop();
        self.write_disabled_list(&session.original_disabled_ids)?;
        let _ = std::fs::remove_file(self.bisect_file_path());
        Ok(Some(session))
    }

    /// Uninstall an extension by publisher and name, cleaning matching directories and `.disabled.json`.
    /// Returns `Ok(true)` if one or more directories were removed, `Ok(false)` otherwise.
    pub fn uninstall(&self, publisher: &str, name: &str) -> Result<bool, MarketplaceError> {
        Self::validate_path_segment(publisher, true, "publisher")?;
        Self::validate_path_segment(name, false, "name")?;

        if !self.extensions_dir.is_dir() {
            return Ok(false);
        }

        let exact_id = if publisher.is_empty() {
            name.to_ascii_lowercase()
        } else {
            format!("{}.{}", publisher, name).to_ascii_lowercase()
        };
        let versioned_prefix = format!("{}-", exact_id);

        let mut removed = false;
        for entry in std::fs::read_dir(&self.extensions_dir)? {
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                continue;
            }
            let path = entry.path();
            if path.parent() != Some(self.extensions_dir.as_path()) {
                continue;
            }

            let manifest_path = path.join("package.json");
            let parsed_manifest = if manifest_path.is_file() {
                std::fs::read_to_string(&manifest_path)
                    .ok()
                    .and_then(|raw| ExtensionLoader::parse_manifest(&raw).ok())
            } else {
                None
            };

            let matches = if let Some(manifest) = parsed_manifest {
                manifest.publisher.eq_ignore_ascii_case(publisher)
                    && manifest.name.eq_ignore_ascii_case(name)
            } else {
                let folder_lower = entry.file_name().to_string_lossy().to_ascii_lowercase();
                !folder_lower.starts_with('.')
                    && (folder_lower == exact_id
                        || folder_lower.strip_prefix(&versioned_prefix).is_some_and(|rest| {
                            rest.chars().next().is_some_and(|c| c.is_ascii_digit())
                        }))
            };

            if matches {
                std::fs::remove_dir_all(&path)?;
                removed = true;
            }
        }

        if removed {
            let ext_id = Self::extension_id(publisher, name);
            if self.disabled_file_path().exists() && !self.is_enabled(&ext_id) {
                self.set_enabled(&ext_id, true)?;
            }
            let _ = self.unpin_version(&ext_id);
            if self.workspace_enablement_file_path().exists() {
                let mut map = self.load_workspace_enablement();
                let mut dirty = false;
                for rec in map.values_mut() {
                    let before = rec.enabled.len() + rec.disabled.len();
                    rec.enabled
                        .retain(|e| !e.trim().eq_ignore_ascii_case(&ext_id));
                    rec.disabled
                        .retain(|e| !e.trim().eq_ignore_ascii_case(&ext_id));
                    if rec.enabled.len() + rec.disabled.len() != before {
                        dirty = true;
                    }
                }
                map.retain(|_, rec| !rec.enabled.is_empty() || !rec.disabled.is_empty());
                if dirty {
                    let _ = write_json_atomic(&self.workspace_enablement_file_path(), &map);
                }
            }
        }

        Ok(removed)
    }

    /// Convenience helper to uninstall an extension using its canonical `<publisher>.<name>` ID.
    pub fn uninstall_by_id(&self, id: &str) -> Result<bool, MarketplaceError> {
        let trimmed = id.trim();
        if trimmed.is_empty() {
            return Err(MarketplaceError::InvalidManifest(
                "Extension ID cannot be empty".to_string(),
            ));
        }

        let mut matched_pairs: Vec<(String, String)> = Vec::new();
        for ext in self.list_installed() {
            if Self::extension_id(&ext.manifest.publisher, &ext.manifest.name)
                .eq_ignore_ascii_case(trimmed)
            {
                let pair = (ext.manifest.publisher, ext.manifest.name);
                if !matched_pairs.iter().any(|(p, n)| {
                    p.eq_ignore_ascii_case(&pair.0) && n.eq_ignore_ascii_case(&pair.1)
                }) {
                    matched_pairs.push(pair);
                }
            }
        }

        if !matched_pairs.is_empty() {
            let mut removed = false;
            for (publisher, name) in matched_pairs {
                if self.uninstall(&publisher, &name)? {
                    removed = true;
                }
            }
            return Ok(removed);
        }

        if let Some((publisher, name)) = trimmed.split_once('.') {
            self.uninstall(publisher, name)
        } else {
            self.uninstall("", trimmed)
        }
    }

    /// Register contributed commands, themes, and grammars from the unpacked extension into runtime services.
    /// Returns the number of registered items and a `DisposableStore` managing lifetime of registered commands.
    pub fn register_contributions<F>(
        &self,
        ext: &LoadedExtension,
        command_registry: &CommandRegistry,
        mut theme_service: Option<&mut ThemeService>,
        mut grammar_registrar: F,
    ) -> Result<(usize, DisposableStore), MarketplaceError>
    where
        F: FnMut(&str, &Path) -> Result<(), String>,
    {
        let mut registered_count = 0;
        let mut store = DisposableStore::new();

        if let Some(contributes) = &ext.manifest.contributes {
            // 1. Register contributed commands
            if let Some(commands) = &contributes.commands {
                for cmd in commands {
                    let cmd_id = cmd.command.clone();
                    let title = cmd.title.clone();
                    let cat = cmd.category.clone();
                    let id_for_fn = cmd_id.clone();
                    let disp = command_registry.register(&cmd_id, move |_args| {
                        Ok(json!({
                            "command": id_for_fn,
                            "title": title,
                            "category": cat
                        }))
                    });
                    store.add_boxed(disp);
                    registered_count += 1;
                }
            }

            // 2. Register contributed themes
            if let Some(themes) = &contributes.themes {
                for theme_contrib in themes {
                    let theme_path =
                        Self::resolve_contribution_path(&ext.root_dir, &theme_contrib.path, "theme")?;
                    if let Some(ts) = theme_service.as_deref_mut() {
                        if theme_path.exists() {
                            if let Ok(theme_content) = std::fs::read_to_string(&theme_path) {
                                if let Ok(parsed_theme) =
                                    ThemeService::parse_theme_json(&theme_content)
                                {
                                    ts.set_theme(parsed_theme);
                                    registered_count += 1;
                                }
                            }
                        }
                    }
                }
            }

            // 3. Register contributed icon themes & product icon themes
            if let Some(icon_themes) = &contributes.icon_themes {
                for it in icon_themes {
                    let icon_path =
                        Self::resolve_contribution_path(&ext.root_dir, &it.path, "iconTheme")?;
                    if let Some(ts) = theme_service.as_deref_mut() {
                        if icon_path.exists()
                            && ts
                                .load_icon_theme_from_disk(&it.id, &it.label, &icon_path)
                                .is_ok()
                        {
                            registered_count += 1;
                        }
                    }
                }
            }
            if let Some(prod_themes) = &contributes.product_icon_themes {
                for pt in prod_themes {
                    let pt_path = Self::resolve_contribution_path(
                        &ext.root_dir,
                        &pt.path,
                        "productIconTheme",
                    )?;
                    if let Some(ts) = theme_service.as_deref_mut() {
                        if pt_path.exists()
                            && ts
                                .load_product_icon_theme_from_disk(&pt.id, &pt.label, &pt_path)
                                .is_ok()
                        {
                            registered_count += 1;
                        }
                    }
                }
            }

            // 4. Register contributed grammars
            if let Some(grammars) = &contributes.grammars {
                for g in grammars {
                    let grammar_path =
                        Self::resolve_contribution_path(&ext.root_dir, &g.path, "grammar")?;
                    if grammar_path.exists() && grammar_registrar(&g.language, &grammar_path).is_ok()
                    {
                        registered_count += 1;
                    }
                }
            }
        }

        Ok((registered_count, store))
    }
}

fn now_epoch_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> Result<(), MarketplaceError> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    let json = serde_json::to_string_pretty(value)
        .map_err(|e| MarketplaceError::Serialization(e.to_string()))?;
    let tmp = path.with_file_name(format!(
        ".{}.tmp.{}",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("state"),
        std::process::id()
    ));
    std::fs::write(&tmp, json.as_bytes())?;
    if std::fs::rename(&tmp, path).is_err() {
        let _ = std::fs::remove_file(path);
        if let Err(e) = std::fs::rename(&tmp, path) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e.into());
        }
    }
    Ok(())
}

/// Lower-cased host of an `http(s)` URL, without port or credentials.
fn url_host(url: &str) -> Option<String> {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let host = authority.rsplit('@').next()?;
    let host = host.split(':').next()?;
    (!host.is_empty()).then(|| host.to_ascii_lowercase())
}
