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
    pub sha256: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ExtensionMetadata {
    pub namespace: String,
    pub name: String,
    pub version: String,
    #[serde(rename = "displayName")]
    pub display_name: Option<String>,
    pub description: Option<String>,
    #[serde(rename = "downloadUrl")]
    pub download_url: Option<String>,
    #[serde(default)]
    pub sha256: Option<String>,
    #[serde(default)]
    pub hashes: Option<HashMap<String, String>>,
    pub files: Option<ExtensionFiles>,
    #[serde(rename = "allVersions", default)]
    pub all_versions: Option<HashMap<String, String>>,
    #[serde(rename = "preRelease", default)]
    pub pre_release: bool,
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
    pub homepage: Option<String>,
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

    pub fn resolved_download_url(&self) -> Option<String> {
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
        None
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
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchResponse {
    #[serde(rename = "totalSize", default)]
    pub total_size: usize,
    #[serde(default)]
    pub extensions: Vec<ExtensionMetadata>,
}
