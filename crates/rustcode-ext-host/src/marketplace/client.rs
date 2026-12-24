//! Open VSX REST API client backed by native `ReqwestHttpClient` (or pluggable `HttpTransport`).

use super::catalog::{filter_and_sort_metadata, map_file_extension_to_recommendations};
use super::marketplace_query::parse_marketplace_query;
use super::transport::{HttpTransport, ReqwestHttpClient};
use super::types::{ExtensionMetadata, MarketplaceError, MarketplacePage, SearchResponse};
use crate::manifest::{ExtensionLoader, ExtensionManifest};
use rustcode_platform::configuration::ConfigurationService;
use std::sync::Arc;

/// Default Open VSX Registry API base URL.
pub const DEFAULT_OPEN_VSX_API_URL: &str = "https://open-vsx.org/api";

/// Resolve the marketplace API base URL from an explicit setting, `RUSTCODE_MARKETPLACE_URL`,
/// or the default Open VSX Registry API.
pub fn resolve_marketplace_url(configured: Option<&str>) -> String {
    if let Some(url) = configured.map(str::trim).filter(|s| !s.is_empty()) {
        return url.trim_end_matches('/').to_string();
    }
    if let Ok(env_url) = std::env::var("RUSTCODE_MARKETPLACE_URL") {
        let trimmed = env_url.trim();
        if !trimmed.is_empty() {
            return trimmed.trim_end_matches('/').to_string();
        }
    }
    DEFAULT_OPEN_VSX_API_URL.to_string()
}

/// Resolve the marketplace URL from `ConfigurationService` (`extensions.gallery.serviceUrl`),
/// falling back to `RUSTCODE_MARKETPLACE_URL` and `DEFAULT_OPEN_VSX_API_URL`.
pub fn resolve_marketplace_url_from_config(config: &ConfigurationService) -> String {
    let configured = config
        .get::<String>("extensions.gallery.serviceUrl")
        .or_else(|| {
            config
                .get_value("extensions.gallery")
                .and_then(|v| v.get("serviceUrl").and_then(|s| s.as_str()).map(str::to_string))
        });
    resolve_marketplace_url(configured.as_deref())
}

pub struct MarketplaceClient {
    base_url: String,
    transport: Arc<dyn HttpTransport>,
}

impl Default for MarketplaceClient {
    fn default() -> Self {
        Self::default_client()
    }
}

impl MarketplaceClient {
    pub fn new(base_url: impl Into<String>, transport: Arc<dyn HttpTransport>) -> Self {
        let mut base = base_url.into();
        while base.ends_with('/') {
            base.pop();
        }
        Self {
            base_url: base,
            transport,
        }
    }

    /// Construct the default live client using native Rust HTTP/TLS (`ReqwestHttpClient`).
    pub fn default_client() -> Self {
        Self::new(DEFAULT_OPEN_VSX_API_URL, Arc::new(ReqwestHttpClient::new()))
    }

    /// Construct a live client honoring `extensions.gallery.serviceUrl` and all `http.proxy*` settings.
    pub fn from_configuration(config: &ConfigurationService) -> Result<Self, MarketplaceError> {
        let url = resolve_marketplace_url_from_config(config);
        let transport = ReqwestHttpClient::from_configuration(config)?;
        Ok(Self::new(url, Arc::new(transport)))
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// Query Open VSX search endpoint by keyword.
    pub async fn search(
        &self,
        query: &str,
        size: Option<usize>,
        offset: Option<usize>,
    ) -> Result<SearchResponse, MarketplaceError> {
        self.search_with_options(query, None, None, None, size, offset)
            .await
    }

    /// Query Open VSX search endpoint with optional category and sort controls
    /// (e.g. `sort_by: Some("downloadCount")`, `sort_order: Some("desc")`).
    pub async fn search_with_options(
        &self,
        query: &str,
        category: Option<&str>,
        sort_by: Option<&str>,
        sort_order: Option<&str>,
        size: Option<usize>,
        offset: Option<usize>,
    ) -> Result<SearchResponse, MarketplaceError> {
        let size_param = size.unwrap_or(20);
        let offset_param = offset.unwrap_or(0);
        let encoded_query = url_encode(query);
        let mut url = format!(
            "{}/-/search?query={}&size={}&offset={}",
            self.base_url, encoded_query, size_param, offset_param
        );
        if let Some(cat) = category.map(str::trim).filter(|s| !s.is_empty()) {
            url.push_str("&category=");
            url.push_str(&url_encode(cat));
        }
        if let Some(sb) = sort_by.map(str::trim).filter(|s| !s.is_empty()) {
            url.push_str("&sortBy=");
            url.push_str(&url_encode(sb));
        }
        if let Some(so) = sort_order.map(str::trim).filter(|s| !s.is_empty()) {
            url.push_str("&sortOrder=");
            url.push_str(&url_encode(so));
        }

        let bytes = self.transport.get(&url).await?;
        serde_json::from_slice::<SearchResponse>(&bytes)
            .map_err(|e| MarketplaceError::Serialization(format!("SearchResponse parse failed: {}", e)))
    }

    /// Execute a full VS Code `@`-directive marketplace search powered by lifted `marketplace_query`
    /// and return a paginated [`MarketplacePage`] cursor (`offset`, `total_size`, `has_more`).
    pub async fn search_query(
        &self,
        raw_query: &str,
        size: Option<usize>,
        offset: Option<usize>,
    ) -> Result<MarketplacePage, MarketplaceError> {
        let page_size = size.unwrap_or(20).max(1);
        let offset_val = offset.unwrap_or(0);
        let parsed = parse_marketplace_query(raw_query);

        // Direct `@id:publisher.name` lookup when explicit IDs are requested.
        if !parsed.ids.is_empty() && parsed.terms.is_empty() && parsed.categories.is_empty() {
            let mut found = Vec::new();
            for id in &parsed.ids {
                if let Some((ns, name)) = id.split_once('.') {
                    if let Ok(meta) = self.get_extension_metadata(ns, name).await {
                        found.push(meta);
                    }
                }
            }
            let total_size = found.len();
            let slice: Vec<ExtensionMetadata> = found
                .into_iter()
                .skip(offset_val)
                .take(page_size)
                .collect();
            let has_more = !slice.is_empty() && offset_val + slice.len() < total_size;
            return Ok(MarketplacePage {
                items: slice,
                total_size,
                offset: offset_val,
                page_size,
                has_more,
            });
        }

        let (sort_by, sort_order) = match parsed.sort_by.as_deref() {
            Some("installs") => (Some("downloadCount"), Some("desc")),
            Some("rating") => (Some("averageRating"), Some("desc")),
            Some("publishedDate" | "updatedDate") => (Some("timestamp"), Some("desc")),
            Some("name") => (Some("relevance"), Some("asc")),
            _ => {
                if parsed.flags.iter().any(|f| f == "popular") {
                    (Some("downloadCount"), Some("desc"))
                } else if parsed.flags.iter().any(|f| f == "recentlyPublished") {
                    (Some("timestamp"), Some("desc"))
                } else {
                    (None, None)
                }
            }
        };

        let mut query_parts = Vec::new();
        if !parsed.text.is_empty() {
            query_parts.push(parsed.text.clone());
        }
        for tag in &parsed.tags {
            query_parts.push(tag.clone());
        }
        for ext in &parsed.extensions {
            if query_parts.is_empty() {
                if let Some(first_rec) = map_file_extension_to_recommendations(ext).first() {
                    query_parts.push((*first_rec).to_string());
                } else {
                    query_parts.push(ext.clone());
                }
            }
        }
        let wire_query = query_parts.join(" ");
        let primary_cat = parsed.categories.first().map(String::as_str);

        let resp = self
            .search_with_options(
                &wire_query,
                primary_cat,
                sort_by,
                sort_order,
                Some(page_size),
                Some(offset_val),
            )
            .await?;

        let raw_count = resp.extensions.len();
        let total_size = resp.total_size;
        let items = if parsed.categories.len() > 1
            || !parsed.ids.is_empty()
            || parsed.sort_by.as_deref() == Some("name")
            || parsed.flags.iter().any(|f| f == "featured")
        {
            filter_and_sort_metadata(resp.extensions, &parsed)
        } else {
            resp.extensions
        };

        Ok(MarketplacePage {
            items,
            total_size,
            offset: offset_val,
            page_size,
            has_more: raw_count > 0 && offset_val.saturating_add(raw_count) < total_size,
        })
    }

    /// Fetch latest extension metadata by namespace and extension name.
    pub async fn get_extension_metadata(
        &self,
        namespace: &str,
        name: &str,
    ) -> Result<ExtensionMetadata, MarketplaceError> {
        let url = format!("{}/{}/{}", self.base_url, namespace, name);
        let bytes = self.transport.get(&url).await?;
        serde_json::from_slice::<ExtensionMetadata>(&bytes)
            .map_err(|e| MarketplaceError::Serialization(format!("ExtensionMetadata parse failed: {}", e)))
    }

    /// Fetch all published versions of an extension sorted descending via strict SemVer 2.0.
    pub async fn list_extension_versions(
        &self,
        namespace: &str,
        name: &str,
    ) -> Result<Vec<String>, MarketplaceError> {
        let meta = self.get_extension_metadata(namespace, name).await?;
        Ok(meta.sorted_versions_desc())
    }

    /// Fetch specific version metadata for an extension.
    pub async fn get_version_metadata(
        &self,
        namespace: &str,
        name: &str,
        version: &str,
    ) -> Result<ExtensionMetadata, MarketplaceError> {
        let url = format!("{}/{}/{}/{}", self.base_url, namespace, name, version);
        let bytes = self.transport.get(&url).await?;
        serde_json::from_slice::<ExtensionMetadata>(&bytes)
            .map_err(|e| MarketplaceError::Serialization(format!("Version metadata parse failed: {}", e)))
    }

    /// Download `.vsix` archive package bytes from a given URL.
    pub async fn download_vsix(&self, download_url: &str) -> Result<Vec<u8>, MarketplaceError> {
        self.transport.get(download_url).await
    }

    /// Download signature payload bytes (`.sigzip`, JSON envelope, or raw Ed25519 signature).
    pub async fn download_signature(&self, signature_url: &str) -> Result<Vec<u8>, MarketplaceError> {
        self.transport.get(signature_url).await
    }

    /// Download extension PNG/SVG icon bytes along with optional `Content-Type` header.
    pub async fn download_extension_icon(
        &self,
        meta: &ExtensionMetadata,
    ) -> Result<(Vec<u8>, Option<String>), MarketplaceError> {
        let url = meta
            .icon_url()
            .ok_or_else(|| {
                MarketplaceError::NotFound(format!("No icon URL for extension '{}'", meta.id()))
            })?;
        let resp = self.transport.get_with_meta(url).await?;
        Ok((resp.body, resp.content_type))
    }

    /// Download an image an extension's README or changelog points to. Only https is
    /// fetched, as VS Code's extension page allows; the transport's size cap applies.
    pub async fn download_readme_image(
        &self,
        url: &str,
    ) -> Result<(Vec<u8>, Option<String>), MarketplaceError> {
        let trimmed = url.trim();
        if !trimmed.to_ascii_lowercase().starts_with("https://") {
            return Err(MarketplaceError::Http(format!(
                "README images load over https only: {trimmed}"
            )));
        }
        let resp = self.transport.get_with_meta(trimmed).await?;
        Ok((resp.body, resp.content_type))
    }

    /// Resolve a SHA-256 reference into a 64-character hex digest.
    pub async fn resolve_sha256_digest(&self, sha_ref: &str) -> Result<String, MarketplaceError> {
        let trimmed = sha_ref.trim();
        if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
            let bytes = self.transport.get(trimmed).await?;
            let text = String::from_utf8_lossy(&bytes);
            let token = text
                .split_whitespace()
                .next()
                .unwrap_or("")
                .trim()
                .to_string();
            Ok(token)
        } else {
            Ok(trimmed.to_string())
        }
    }

    /// Fetch and parse `package.json` manifest from Open VSX `files.manifest` or default file URL.
    pub async fn get_extension_manifest(
        &self,
        meta: &ExtensionMetadata,
    ) -> Result<ExtensionManifest, MarketplaceError> {
        let url = meta
            .files
            .as_ref()
            .and_then(|f| f.manifest.as_deref())
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| {
                format!(
                    "{}/{}/{}/{}/file/package.json",
                    self.base_url, meta.namespace, meta.name, meta.version
                )
            });
        let bytes = self.transport.get(&url).await?;
        let text = String::from_utf8_lossy(&bytes);
        ExtensionLoader::parse_manifest(&text).map_err(MarketplaceError::InvalidManifest)
    }

    /// Fetch extension README markdown from Open VSX `files.readme` or default file URL.
    pub async fn get_extension_readme(
        &self,
        meta: &ExtensionMetadata,
    ) -> Result<String, MarketplaceError> {
        let url = meta
            .files
            .as_ref()
            .and_then(|f| f.readme.as_deref())
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| {
                format!(
                    "{}/{}/{}/{}/file/README.md",
                    self.base_url, meta.namespace, meta.name, meta.version
                )
            });
        let bytes = self.transport.get(&url).await?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    /// Fetch extension CHANGELOG markdown from Open VSX `files.changelog` or default file URL.
    pub async fn get_extension_changelog(
        &self,
        meta: &ExtensionMetadata,
    ) -> Result<String, MarketplaceError> {
        let url = meta
            .files
            .as_ref()
            .and_then(|f| f.changelog.as_deref())
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| {
                format!(
                    "{}/{}/{}/{}/file/CHANGELOG.md",
                    self.base_url, meta.namespace, meta.name, meta.version
                )
            });
        let bytes = self.transport.get(&url).await?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    /// Fetch pre-release metadata (`/{namespace}/{name}/pre-release`, falling back to latest).
    pub async fn get_prerelease_metadata(
        &self,
        namespace: &str,
        name: &str,
    ) -> Result<ExtensionMetadata, MarketplaceError> {
        let pre_url = format!("{}/{}/{}/pre-release", self.base_url, namespace, name);
        if let Ok(bytes) = self.transport.get(&pre_url).await {
            let mut meta = serde_json::from_slice::<ExtensionMetadata>(&bytes).map_err(|e| {
                MarketplaceError::Serialization(format!("Pre-release metadata parse failed: {}", e))
            })?;
            meta.pre_release = true;
            return Ok(meta);
        }
        self.get_extension_metadata(namespace, name).await
    }
}

fn url_encode(input: &str) -> String {
    let mut encoded = String::new();
    for byte in input.bytes() {
        match byte {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                encoded.push(byte as char);
            }
            b' ' => encoded.push('+'),
            _ => {
                encoded.push_str(&format!("%{:02X}", byte));
            }
        }
    }
    encoded
}
