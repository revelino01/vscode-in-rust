//! Open VSX Marketplace data structures and error types.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum MarketplaceError {
    #[error("HTTP request error: {0}")]
    Http(String),
    #[error("Serialization / JSON error: {0}")]
    Serialization(String),
    #[error("Archive error: {0}")]
    Archive(String),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("Extension not found: {0}")]
    NotFound(String),
    #[error("Invalid extension manifest: {0}")]
    InvalidManifest(String),
    #[error("Missing download URL for extension: {0}")]
    MissingDownloadUrl(String),
    #[error("Extension signature verification failed: {0}")]
    SignatureInvalid(String),
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ExtensionFiles {
    pub download: Option<String>,
    pub icon: Option<String>,
    pub manifest: Option<String>,
    pub readme: Option<String>,
    #[serde(default)]
    pub changelog: Option<String>,
    #[serde(default)]
    pub license: Option<String>,
    #[serde(default)]
    pub sha256: Option<String>,
    #[serde(default)]
    pub signature: Option<String>,
    #[serde(default, rename = "publicKey")]
    pub public_key: Option<String>,
}

/// Effective enablement resolution state for an installed extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ExtensionEnablementState {
    EnabledGlobally,
    DisabledGlobally,
    EnabledWorkspace,
    DisabledWorkspace,
}

impl ExtensionEnablementState {
    pub fn is_enabled(self) -> bool {
        matches!(self, Self::EnabledGlobally | Self::EnabledWorkspace)
    }

    pub fn is_workspace_scoped(self) -> bool {
        matches!(self, Self::EnabledWorkspace | Self::DisabledWorkspace)
    }
}

/// Paginated search cursor returned by [`super::client::MarketplaceClient::search_query`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarketplacePage {
    pub items: Vec<ExtensionMetadata>,
    pub total_size: usize,
    pub offset: usize,
    pub page_size: usize,
    pub has_more: bool,
}

impl MarketplacePage {
    pub fn from_response(resp: SearchResponse, offset: usize, page_size: usize) -> Self {
        let fetched = resp.extensions.len();
        let next_offset = offset.saturating_add(fetched);
        let has_more = fetched > 0 && next_offset < resp.total_size;
        Self {
            items: resp.extensions,
            total_size: resp.total_size,
            offset,
            page_size,
            has_more,
        }
    }

    pub fn next_offset(&self) -> usize {
        self.offset.saturating_add(self.items.len())
    }
}

/// Progress phase emitted during transitive `extensionPack` / `extensionDependencies` installation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PackInstallStage {
    Discovering,
    Downloading,
    Installing,
    Completed,
    SkippedAlreadyInstalled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PackInstallProgress {
    pub extension_id: String,
    pub current_index: usize,
    pub total_discovered: usize,
    pub stage: PackInstallStage,
}

/// Return the VS Code / Open VSX target platform identifier for the current host OS/arch.
pub fn current_target_platform() -> &'static str {
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    {
        "win32-x64"
    }
    #[cfg(all(target_os = "windows", target_arch = "aarch64"))]
    {
        "win32-arm64"
    }
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        "darwin-arm64"
    }
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    {
        "darwin-x64"
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        "linux-x64"
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        "linux-arm64"
    }
    #[cfg(not(any(
        all(target_os = "windows", target_arch = "x86_64"),
        all(target_os = "windows", target_arch = "aarch64"),
        all(target_os = "macos", target_arch = "aarch64"),
        all(target_os = "macos", target_arch = "x86_64"),
        all(target_os = "linux", target_arch = "x86_64"),
        all(target_os = "linux", target_arch = "aarch64"),
    )))]
    {
        "universal"
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ExtensionMetadata {
    pub namespace: String,
    pub name: String,
    pub version: String,
    #[serde(rename = "displayName")]
    pub display_name: Option<String>,
    #[serde(rename = "namespaceDisplayName", default)]
    pub namespace_display_name: Option<String>,
    pub description: Option<String>,
    #[serde(rename = "downloadUrl")]
    pub download_url: Option<String>,
    #[serde(default)]
    pub sha256: Option<String>,
    #[serde(default)]
    pub hashes: Option<HashMap<String, String>>,
    pub files: Option<ExtensionFiles>,
    #[serde(default)]
    pub downloads: Option<HashMap<String, String>>,
    #[serde(rename = "downloadSizes", default)]
    pub download_sizes: Option<HashMap<String, u64>>,
    #[serde(rename = "targetPlatform", default)]
    pub target_platform: Option<String>,
    #[serde(rename = "allVersions", default)]
    pub all_versions: Option<HashMap<String, String>>,
    #[serde(rename = "preRelease", default)]
    pub pre_release: bool,
    #[serde(default)]
    pub verified: bool,
    #[serde(rename = "downloadCount", default)]
    pub download_count: Option<u64>,
    #[serde(rename = "averageRating", default)]
    pub average_rating: Option<f64>,
    #[serde(rename = "reviewCount", default)]
    pub review_count: Option<u64>,
    #[serde(default)]
    pub categories: Vec<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub license: Option<String>,
    #[serde(default)]
    pub repository: Option<String>,
    #[serde(default)]
    pub bugs: Option<String>,
    #[serde(default)]
    pub homepage: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(rename = "extensionPack", default)]
    pub extension_pack: Vec<String>,
    #[serde(rename = "extensionDependencies", default)]
    pub extension_dependencies: Vec<String>,
    #[serde(default)]
    pub timestamp: Option<String>,
}

impl ExtensionMetadata {
    pub fn id(&self) -> String {
        if self.namespace.is_empty() {
            self.name.clone()
        } else {
            format!("{}.{}", self.namespace, self.name)
        }
    }

    pub fn publisher_display_name(&self) -> &str {
        self.namespace_display_name
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&self.namespace)
    }

    pub fn icon_url(&self) -> Option<&str> {
        self.files
            .as_ref()
            .and_then(|f| f.icon.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    pub fn signature_url(&self) -> Option<&str> {
        self.files
            .as_ref()
            .and_then(|f| f.signature.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    pub fn public_key_url(&self) -> Option<&str> {
        self.files
            .as_ref()
            .and_then(|f| f.public_key.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    pub fn primary_download_size(&self) -> Option<u64> {
        let sizes = self.download_sizes.as_ref()?;
        let platform = self
            .target_platform
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or(current_target_platform());
        sizes
            .get(platform)
            .or_else(|| sizes.get("universal"))
            .or_else(|| sizes.values().next())
            .copied()
    }

    pub fn resolved_download_url(&self) -> Option<String> {
        // Open VSX universal metadata responses often include platform-specific builds
        // in `downloads` alongside a universal stub in `files.download` (e.g. rust-analyzer).
        // Prefer the exact host platform build when available.
        if let Some(downloads) = &self.downloads {
            let platform = current_target_platform();
            if platform != "universal" {
                if let Some(url) = downloads.get(platform).filter(|u| !u.is_empty()) {
                    return Some(url.clone());
                }
            }
        }
        if let Some(url) = &self.download_url {
            if !url.is_empty() {
                return Some(url.clone());
            }
        }
        if let Some(files) = &self.files {
            if let Some(url) = &files.download {
                if !url.is_empty() {
                    return Some(url.clone());
                }
            }
        }
        if let Some(downloads) = &self.downloads {
            if let Some(url) = downloads.get("universal").filter(|u| !u.is_empty()) {
                return Some(url.clone());
            }
            if let Some(url) = downloads.values().find(|u| !u.is_empty()) {
                return Some(url.clone());
            }
        }
        None
    }

    /// Whether `files.sha256` / `sha256` corresponds to the selected `download_url`.
    pub fn download_matches_primary_sha256(&self, selected_url: &str) -> bool {
        if self.download_url.as_deref() == Some(selected_url) {
            return true;
        }
        if let Some(files) = &self.files {
            if files.download.as_deref() == Some(selected_url) {
                return true;
            }
        }
        false
    }

    pub fn resolved_sha256(&self) -> Option<String> {
        if let Some(hash) = &self.sha256 {
            let trimmed = hash.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
        if let Some(hashes) = &self.hashes {
            if let Some(hash) = hashes.get("sha256") {
                let trimmed = hash.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_string());
                }
            }
        }
        if let Some(files) = &self.files {
            if let Some(hash) = &files.sha256 {
                let trimmed = hash.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_string());
                }
            }
        }
        None
    }

    /// Return all published versions sorted descending via strict SemVer 2.0 comparison
    /// (powered by the verified `marketplace_query` engine).
    pub fn sorted_versions_desc(&self) -> Vec<String> {
        use super::marketplace_query::{cmp_semver_versions, parse_semver};
        let mut versions: Vec<String> = Vec::new();
        if let Some(all) = &self.all_versions {
            for k in all.keys() {
                let trimmed = k.trim();
                if trimmed.is_empty()
                    || trimmed.eq_ignore_ascii_case("latest")
                    || trimmed.eq_ignore_ascii_case("pre-release")
                {
                    continue;
                }
                if !versions.iter().any(|v| v == trimmed) {
                    versions.push(trimmed.to_string());
                }
            }
        }
        let cur = self.version.trim();
        if !cur.is_empty() && !versions.iter().any(|v| v == cur) {
            versions.push(cur.to_string());
        }
        versions.sort_by(|a, b| match (parse_semver(a), parse_semver(b)) {
            (Some(pa), Some(pb)) => cmp_semver_versions(&pb, &pa).then_with(|| b.cmp(a)),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => b.cmp(a),
        });
        versions
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchResponse {
    #[serde(rename = "totalSize", default)]
    pub total_size: usize,
    #[serde(default)]
    pub extensions: Vec<ExtensionMetadata>,
}
