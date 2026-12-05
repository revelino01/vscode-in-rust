//! Safe extension PNG/SVG icon downloading, magic-byte/MIME validation, and bounded disk caching.

use super::client::MarketplaceClient;
use super::signature::compute_sha256_hex;
use super::types::{ExtensionMetadata, MarketplaceError};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

/// Maximum permitted raw byte size for a single extension icon (512 KiB).
pub const ICON_MAX_BYTES: usize = 512 * 1024;
/// Maximum allowed PNG width or height in pixels (guards against decompression bombs).
pub const ICON_MAX_PNG_DIM: u32 = 2048;
/// Default total disk budget for cached extension icons (16 MiB).
pub const ICON_CACHE_MAX_TOTAL_BYTES: u64 = 16 * 1024 * 1024;
/// Default maximum number of cached icon files on disk.
pub const ICON_CACHE_MAX_ENTRIES: usize = 256;

const PNG_MAGIC: [u8; 8] = [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n'];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IconFormat {
    Png,
    Svg,
}

impl IconFormat {
    pub fn file_ext(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Svg => "svg",
        }
    }

    pub fn mime_type(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Svg => "image/svg+xml",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedIcon {
    pub format: IconFormat,
    pub bytes: Vec<u8>,
    pub cache_path: Option<PathBuf>,
}

impl CachedIcon {
    /// Encode the validated icon as a safe `data:` URI for detail HTML views.
    pub fn to_data_uri(&self) -> String {
        format!(
            "data:{};base64,{}",
            self.format.mime_type(),
            BASE64.encode(&self.bytes)
        )
    }
}

/// Validate icon bytes against size caps, PNG/SVG magic bytes, dimensions, optional HTTP
/// `Content-Type`, and active-content guards (blocking `<script>`, `<!ENTITY`, `javascript:`,
/// `foreignObject`, and inline `on*=` event handlers in SVGs).
pub fn detect_and_validate_icon(
    bytes: &[u8],
    content_type: Option<&str>,
) -> Result<IconFormat, MarketplaceError> {
    if bytes.is_empty() {
        return Err(MarketplaceError::InvalidManifest(
            "Extension icon payload is empty".to_string(),
        ));
    }
    if bytes.len() > ICON_MAX_BYTES {
        return Err(MarketplaceError::InvalidManifest(format!(
            "Extension icon size {} bytes exceeds maximum {} bytes",
            bytes.len(),
            ICON_MAX_BYTES
        )));
    }

    let ct_base = content_type
        .map(|s| {
            s.split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase()
        })
        .filter(|s| !s.is_empty());

    // Reject obviously dangerous or non-image MIME types if declared by the server.
    if let Some(ref ct) = ct_base {
        let allowed = matches!(
            ct.as_str(),
            "image/png"
                | "image/svg+xml"
                | "application/octet-stream"
                | "binary/octet-stream"
                | "text/xml"
                | "application/xml"
        );
        if !allowed {
            return Err(MarketplaceError::InvalidManifest(format!(
                "Unsupported extension icon MIME type '{}'",
                ct
            )));
        }
    }

    // 1. Check PNG magic + IHDR chunk header and dimensions.
    if bytes.starts_with(&PNG_MAGIC) {
        if let Some(ref ct) = ct_base {
            if ct == "image/svg+xml" {
                return Err(MarketplaceError::InvalidManifest(
                    "Extension icon MIME type 'image/svg+xml' disagrees with PNG magic bytes"
                        .to_string(),
                ));
            }
        }
        if bytes.len() < 24 || &bytes[12..16] != b"IHDR" {
            return Err(MarketplaceError::InvalidManifest(
                "Truncated or invalid PNG header in extension icon".to_string(),
            ));
        }
        let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
        let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
        if width == 0 || height == 0 || width > ICON_MAX_PNG_DIM || height > ICON_MAX_PNG_DIM {
            return Err(MarketplaceError::InvalidManifest(format!(
                "PNG extension icon dimensions {}x{} out of safe bounds (1..={})",
                width, height, ICON_MAX_PNG_DIM
            )));
        }
        return Ok(IconFormat::Png);
    }

    // 2. Check SVG structure and block XXE / script injection.
    if let Some(ref ct) = ct_base {
        if ct == "image/png" {
            return Err(MarketplaceError::InvalidManifest(
                "Extension icon MIME type 'image/png' disagrees with non-PNG payload".to_string(),
            ));
        }
    }
    let text = std::str::from_utf8(bytes).map_err(|_| {
        MarketplaceError::InvalidManifest(
            "Extension icon is neither valid PNG nor UTF-8 SVG".to_string(),
        )
    })?;
    let trimmed = text.trim_start_matches('\u{feff}').trim_start();
    let lower = trimmed.to_ascii_lowercase();
    if lower.contains("<!entity") {
        return Err(MarketplaceError::InvalidManifest(
            "SVG extension icon rejected: DOCTYPE ENTITY declarations are forbidden".to_string(),
        ));
    }
    let has_svg_root = lower.starts_with("<svg")
        || (lower.starts_with("<?xml") && lower.contains("<svg"))
        || (lower.starts_with("<!--") && lower.contains("<svg"))
        || (lower.starts_with("<!doctype svg") && lower.contains("<svg"));
    if !has_svg_root {
        return Err(MarketplaceError::InvalidManifest(
            "Extension icon does not start with valid PNG magic bytes or <svg> root".to_string(),
        ));
    }
    if lower.contains("<script")
        || lower.contains("javascript:")
        || lower.contains("<foreignobject")
        || has_inline_event_handler(&lower)
    {
        return Err(MarketplaceError::InvalidManifest(
            "SVG extension icon rejected: active script content is forbidden".to_string(),
        ));
    }
    Ok(IconFormat::Svg)
}

fn has_inline_event_handler(lower_svg: &str) -> bool {
    let bytes = lower_svg.as_bytes();
    let mut i = 0usize;
    while i + 4 < bytes.len() {
        let prev_ok = i == 0 || bytes[i - 1].is_ascii_whitespace() || bytes[i - 1] == b'/';
        if prev_ok && bytes[i] == b'o' && bytes[i + 1] == b'n' && bytes[i + 2].is_ascii_alphabetic()
        {
            let mut j = i + 2;
            while j < bytes.len() && bytes[j].is_ascii_alphabetic() {
                j += 1;
            }
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < bytes.len() && bytes[j] == b'=' && j - i <= 24 {
                return true;
            }
        }
        i += 1;
    }
    false
}

/// Bounded SHA-256-keyed disk cache for downloaded marketplace PNG/SVG extension icons.
///
/// Cache filenames are always `<sha256(id + "@" + version)>.<png|svg>`, preventing any
/// path-traversal, reserved-name, or cross-platform filename issues.
#[derive(Debug, Clone)]
pub struct ExtensionIconCache {
    cache_dir: PathBuf,
    max_total_bytes: u64,
    max_entries: usize,
}

impl ExtensionIconCache {
    pub fn new(cache_dir: impl Into<PathBuf>) -> Self {
        Self {
            cache_dir: cache_dir.into(),
            max_total_bytes: ICON_CACHE_MAX_TOTAL_BYTES,
            max_entries: ICON_CACHE_MAX_ENTRIES,
        }
    }

    pub fn with_limits(
        cache_dir: impl Into<PathBuf>,
        max_total_bytes: u64,
        max_entries: usize,
    ) -> Self {
        Self {
            cache_dir: cache_dir.into(),
            max_total_bytes: max_total_bytes.max(ICON_MAX_BYTES as u64),
            max_entries: max_entries.max(1),
        }
    }

    pub fn cache_dir(&self) -> &Path {
        &self.cache_dir
    }

    /// Deterministic SHA-256 key stem (`64` lowercase hex chars).
    pub fn cache_key(extension_id: &str, version: &str) -> String {
        let input = format!(
            "{}@{}",
            extension_id.trim().to_ascii_lowercase(),
            version.trim()
        );
        compute_sha256_hex(input.as_bytes())
    }

    pub fn get_cached(&self, extension_id: &str, version: &str) -> Option<CachedIcon> {
        let stem = Self::cache_key(extension_id, version);
        for fmt in [IconFormat::Png, IconFormat::Svg] {
            let path = self.cache_dir.join(format!("{}.{}", stem, fmt.file_ext()));
            if let Ok(bytes) = std::fs::read(&path) {
                if let Ok(valid_fmt) = detect_and_validate_icon(&bytes, Some(fmt.mime_type())) {
                    return Some(CachedIcon {
                        format: valid_fmt,
                        bytes,
                        cache_path: Some(path),
                    });
                }
            }
        }
        None
    }

    pub fn put(
        &self,
        extension_id: &str,
        version: &str,
        bytes: &[u8],
        content_type: Option<&str>,
    ) -> Result<CachedIcon, MarketplaceError> {
        let format = detect_and_validate_icon(bytes, content_type)?;
        std::fs::create_dir_all(&self.cache_dir)?;
        let stem = Self::cache_key(extension_id, version);
        let path = self.cache_dir.join(format!("{}.{}", stem, format.file_ext()));
        let tmp = self
            .cache_dir
            .join(format!(".{}.tmp.{}", stem, std::process::id()));
        std::fs::write(&tmp, bytes)?;
        if std::fs::rename(&tmp, &path).is_err() {
            let _ = std::fs::remove_file(&path);
            if let Err(e) = std::fs::rename(&tmp, &path) {
                let _ = std::fs::remove_file(&tmp);
                return Err(e.into());
            }
        }
        self.evict_if_needed();
        Ok(CachedIcon {
            format,
            bytes: bytes.to_vec(),
            cache_path: Some(path),
        })
    }

    /// Return a cached icon if present, or fetch it from `meta.icon_url()`, validate it,
    /// store it in the bounded disk cache, and return it.
    pub async fn get_or_fetch(
        &self,
        client: &MarketplaceClient,
        meta: &ExtensionMetadata,
    ) -> Result<CachedIcon, MarketplaceError> {
        let id = meta.id();
        if let Some(cached) = self.get_cached(&id, &meta.version) {
            return Ok(cached);
        }
        let (bytes, content_type) = client.download_extension_icon(meta).await?;
        self.put(&id, &meta.version, &bytes, content_type.as_deref())
    }

    /// Safely load a local icon referenced by an installed extension's `package.json` `icon` field,
    /// blocking any `..`, absolute path, backslash, or symlink escaping `ext_root_dir`.
    pub fn load_local_extension_icon(
        ext_root_dir: &Path,
        manifest_icon_rel: &str,
    ) -> Result<CachedIcon, MarketplaceError> {
        let trimmed = manifest_icon_rel.trim();
        if trimmed.is_empty() || trimmed.contains('\0') || trimmed.contains('\\') {
            return Err(MarketplaceError::InvalidManifest(format!(
                "Invalid local icon path '{}'",
                manifest_icon_rel
            )));
        }
        let mut rel = PathBuf::new();
        for comp in Path::new(trimmed).components() {
            match comp {
                Component::CurDir => {}
                Component::Normal(seg) => rel.push(seg),
                Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                    return Err(MarketplaceError::InvalidManifest(format!(
                        "Local icon path '{}' escapes extension root",
                        manifest_icon_rel
                    )));
                }
            }
        }
        if rel.as_os_str().is_empty() {
            return Err(MarketplaceError::InvalidManifest(
                "Empty local icon path".to_string(),
            ));
        }
        let candidate = ext_root_dir.join(&rel);
        let canon_root = std::fs::canonicalize(ext_root_dir)?;
        let canon_icon = std::fs::canonicalize(&candidate)?;
        if !rustcode_platform::path_starts_with(&canon_icon, &canon_root) {
            return Err(MarketplaceError::InvalidManifest(format!(
                "Local icon path '{}' resolves outside extension root",
                manifest_icon_rel
            )));
        }
        let meta = std::fs::metadata(&canon_icon)?;
        if meta.len() > ICON_MAX_BYTES as u64 {
            return Err(MarketplaceError::InvalidManifest(format!(
                "Local icon '{}' exceeds maximum {} bytes",
                manifest_icon_rel, ICON_MAX_BYTES
            )));
        }
        let bytes = std::fs::read(&canon_icon)?;
        let format = detect_and_validate_icon(&bytes, None)?;
        Ok(CachedIcon {
            format,
            bytes,
            cache_path: Some(canon_icon),
        })
    }

    fn evict_if_needed(&self) {
        let Ok(read_dir) = std::fs::read_dir(&self.cache_dir) else {
            return;
        };
        let mut entries: Vec<(PathBuf, u64, SystemTime)> = Vec::new();
        let mut total_bytes: u64 = 0;
        for entry in read_dir.flatten() {
            let path = entry.path();
            let fname = entry.file_name();
            if fname.to_string_lossy().starts_with('.') {
                continue;
            }
            if let Ok(meta) = entry.metadata() {
                if meta.is_file() {
                    let len = meta.len();
                    let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
                    total_bytes = total_bytes.saturating_add(len);
                    entries.push((path, len, mtime));
                }
            }
        }
        if entries.len() <= self.max_entries && total_bytes <= self.max_total_bytes {
            return;
        }
        entries.sort_by_key(|(_, _, mtime)| *mtime);
        let mut remaining = entries.len();
        for (path, len, _) in entries {
            if remaining <= self.max_entries && total_bytes <= self.max_total_bytes {
                break;
            }
            if std::fs::remove_file(&path).is_ok() {
                remaining = remaining.saturating_sub(1);
                total_bytes = total_bytes.saturating_sub(len);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn minimal_valid_png_header(w: u32, h: u32) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&PNG_MAGIC);
        bytes.extend_from_slice(&13u32.to_be_bytes());
        bytes.extend_from_slice(b"IHDR");
        bytes.extend_from_slice(&w.to_be_bytes());
        bytes.extend_from_slice(&h.to_be_bytes());
        bytes.extend_from_slice(&[8, 6, 0, 0, 0]);
        bytes
    }

    #[test]
    fn test_icon_validation_and_bounded_cache_eviction() {
        let png = minimal_valid_png_header(64, 64);
        assert_eq!(
            detect_and_validate_icon(&png, Some("image/png")).unwrap(),
            IconFormat::Png
        );
        // Oversized PNG dimensions rejected
        let bomb_png = minimal_valid_png_header(9999, 9999);
        assert!(detect_and_validate_icon(&bomb_png, Some("image/png")).is_err());
        // Mismatched MIME rejected
        assert!(detect_and_validate_icon(&png, Some("text/html")).is_err());
        assert!(detect_and_validate_icon(&png, Some("image/svg+xml")).is_err());

        // Safe SVG accepted; script / XXE / inline handler rejected
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32"><circle cx="16" cy="16" r="12" fill="blue"/></svg>"#;
        assert_eq!(
            detect_and_validate_icon(svg, Some("image/svg+xml; charset=utf-8")).unwrap(),
            IconFormat::Svg
        );
        assert!(detect_and_validate_icon(b"<svg><script>alert(1)</script></svg>", None).is_err());
        assert!(detect_and_validate_icon(b"<svg onload=\"alert(1)\"/>", None).is_err());
        assert!(detect_and_validate_icon(b"<!DOCTYPE svg [<!ENTITY x \"a\">]><svg/>", None).is_err());

        // Size cap enforced
        let huge = vec![0u8; ICON_MAX_BYTES + 1];
        assert!(detect_and_validate_icon(&huge, None).is_err());

        // Traversal ID safely hashes into cache dir; eviction respects max_entries
        let tmp = tempfile::tempdir().unwrap();
        let cache = ExtensionIconCache::with_limits(tmp.path(), 4 * 1024 * 1024, 2);
        let c1 = cache.put("../../evil.ext", "1.0.0", &png, Some("image/png")).unwrap();
        assert_eq!(c1.cache_path.as_ref().unwrap().parent(), Some(tmp.path()));
        assert!(c1.to_data_uri().starts_with("data:image/png;base64,"));
        let _ = cache.put("pub.two", "1.0.0", svg, Some("image/svg+xml")).unwrap();
        let _ = cache.put("pub.three", "1.0.0", &png, Some("image/png")).unwrap();
        let file_count = std::fs::read_dir(tmp.path()).unwrap().count();
        assert!(file_count <= 2);

        // Local icon path traversal blocked
        let ext_dir = tmp.path().join("ext");
        std::fs::create_dir_all(&ext_dir).unwrap();
        std::fs::write(ext_dir.join("icon.png"), &png).unwrap();
        assert!(ExtensionIconCache::load_local_extension_icon(&ext_dir, "./icon.png").is_ok());
        assert!(ExtensionIconCache::load_local_extension_icon(&ext_dir, "../secret.png").is_err());
    }
}
