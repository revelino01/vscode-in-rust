//! VSIX package downloader and zip archive unpacker.

use super::types::MarketplaceError;
use crate::manifest::ExtensionManifest;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Maximum number of entries allowed in a single `.vsix` archive.
pub const VSIX_DEFAULT_MAX_ENTRIES: usize = 10_000;
/// Maximum total uncompressed size across all entries (512 MiB).
pub const VSIX_DEFAULT_MAX_UNCOMPRESSED_BYTES: u64 = 512 * 1024 * 1024;
/// Maximum allowed uncompressed-to-compressed ratio for entries larger than `ratio_exempt_bytes`.
pub const VSIX_DEFAULT_MAX_COMPRESSION_RATIO: u64 = 100;
/// Small-entry threshold below which high compression ratio (e.g. tiny JSON) is tolerated.
pub const VSIX_DEFAULT_RATIO_EXEMPT_BYTES: u64 = 64 * 1024;
/// Maximum `package.json` manifest size read in-memory before full extraction (16 MiB).
const VSIX_MAX_MANIFEST_BYTES: u64 = 16 * 1024 * 1024;

static STAGING_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VsixUnpackLimits {
    pub max_entries: usize,
    pub max_total_uncompressed_bytes: u64,
    pub max_compression_ratio: u64,
    pub ratio_exempt_bytes: u64,
}

impl Default for VsixUnpackLimits {
    fn default() -> Self {
        Self {
            max_entries: VSIX_DEFAULT_MAX_ENTRIES,
            max_total_uncompressed_bytes: VSIX_DEFAULT_MAX_UNCOMPRESSED_BYTES,
            max_compression_ratio: VSIX_DEFAULT_MAX_COMPRESSION_RATIO,
            ratio_exempt_bytes: VSIX_DEFAULT_RATIO_EXEMPT_BYTES,
        }
    }
}

struct TempDirGuard {
    path: Option<PathBuf>,
}

impl TempDirGuard {
    fn new(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }

    fn disarm(&mut self) {
        self.path = None;
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        if let Some(dir) = self.path.take() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

fn validate_raw_zip_entry_name(raw_name: &str, is_dir: bool) -> Result<(), MarketplaceError> {
    if raw_name.is_empty() {
        return Err(MarketplaceError::Archive(
            "Unsafe VSIX entry: empty entry name".to_string(),
        ));
    }
    if raw_name.chars().any(|c| c == '\0' || c.is_control()) {
        return Err(MarketplaceError::Archive(format!(
            "Unsafe VSIX entry '{}': control characters not allowed",
            raw_name
        )));
    }
    if raw_name.contains('\\') {
        return Err(MarketplaceError::Archive(format!(
            "Unsafe VSIX entry '{}': backslashes not allowed",
            raw_name
        )));
    }
    if raw_name.starts_with('/') {
        return Err(MarketplaceError::Archive(format!(
            "Unsafe VSIX entry '{}': absolute paths not allowed",
            raw_name
        )));
    }
    if raw_name.contains(':') {
        return Err(MarketplaceError::Archive(format!(
            "Unsafe VSIX entry '{}': drive letters and alternate data streams not allowed",
            raw_name
        )));
    }
    let trimmed = if is_dir {
        raw_name.strip_suffix('/').unwrap_or(raw_name)
    } else {
        raw_name
    };
    if trimmed.is_empty() && is_dir {
        return Err(MarketplaceError::Archive(format!(
            "Unsafe VSIX entry '{}': root directory marker not allowed",
            raw_name
        )));
    }
    for seg in trimmed.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return Err(MarketplaceError::Archive(format!(
                "Unsafe VSIX entry '{}': invalid or traversal path segment",
                raw_name
            )));
        }
    }
    Ok(())
}

/// Decode an entry's name (zip 9 returns a `ZipResult<Cow<str>>` for names that are not UTF-8/CP437-clean).
fn zip_entry_name<R: Read>(file: &zip::read::ZipFile<'_, R>) -> Result<String, MarketplaceError> {
    file.name()
        .map(|name| name.into_owned())
        .map_err(|e| MarketplaceError::Archive(format!("Unreadable VSIX entry name: {}", e)))
}

fn is_zip_entry_symlink<R: Read>(file: &zip::read::ZipFile<'_, R>) -> bool {
    if file.is_symlink() {
        return true;
    }
    file.unix_mode()
        .is_some_and(|mode| (mode & 0o170_000) == 0o120_000)
}

fn check_compression_ratio(
    entry_name: &str,
    uncompressed: u64,
    compressed: u64,
    limits: &VsixUnpackLimits,
) -> Result<(), MarketplaceError> {
    if uncompressed > limits.ratio_exempt_bytes {
        if compressed == 0 {
            return Err(MarketplaceError::Archive(format!(
                "Zip-bomb rejected for VSIX entry '{}': non-empty payload has zero compressed size",
                entry_name
            )));
        }
        let ratio = uncompressed / compressed;
        if ratio > limits.max_compression_ratio {
            return Err(MarketplaceError::Archive(format!(
                "Zip-bomb rejected for VSIX entry '{}': compression ratio {}x exceeds limit {}x",
                entry_name, ratio, limits.max_compression_ratio
            )));
        }
    }
    Ok(())
}

fn is_symlink_or_reparse(path: &Path) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    #[cfg(windows)]
    {
        if meta.file_type().is_symlink() {
            return true;
        }
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
            && std::fs::read_link(path).is_ok()
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

/// Pure-Rust SHA-256 implementation returning lowercase hex digest.
pub fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
        0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
        0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
        0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
        0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
        0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
        0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(data.len() + 72);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for block in padded.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for (i, chunk) in block.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(*chunk);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut hex = String::with_capacity(64);
    for word in h {
        hex.push_str(&format!("{:08x}", word));
    }
    hex
}

pub struct ExtensionDownloader;

impl ExtensionDownloader {
    /// Resolve default user extensions directory (`~/.rustcode/extensions/`).
    pub fn default_extensions_dir() -> PathBuf {
        let home = std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .or_else(|| std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()))
            .map(PathBuf::from)
            .or_else(|| {
                let drive = std::env::var_os("HOMEDRIVE").filter(|v| !v.is_empty())?;
                let path = std::env::var_os("HOMEPATH").filter(|v| !v.is_empty())?;
                let mut combined = drive;
                combined.push(path);
                Some(PathBuf::from(combined))
            });
        if let Some(home) = home {
            home.join(".rustcode").join("extensions")
        } else {
            PathBuf::from(".rustcode").join("extensions")
        }
    }

    /// Verify a `.vsix` payload against an expected SHA-256 hex digest.
    pub fn verify_sha256(vsix_bytes: &[u8], expected_hex: &str) -> Result<(), MarketplaceError> {
        let normalized = expected_hex.trim().to_ascii_lowercase();
        if normalized.len() != 64 || !normalized.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(MarketplaceError::Archive(format!(
                "Invalid expected SHA-256 digest '{}'",
                expected_hex
            )));
        }
        let actual = sha256_hex(vsix_bytes);
        if actual != normalized {
            return Err(MarketplaceError::Archive(format!(
                "VSIX SHA-256 checksum mismatch: expected {}, got {}",
                normalized, actual
            )));
        }
        Ok(())
    }

    /// Read and parse extension manifest (`package.json`) directly from in-memory VSIX package bytes.
    pub fn read_manifest_from_vsix(vsix_bytes: &[u8]) -> Result<ExtensionManifest, MarketplaceError> {
        let reader = std::io::Cursor::new(vsix_bytes);
        let mut archive = zip::ZipArchive::new(reader)
            .map_err(|e| MarketplaceError::Archive(format!("Failed to read zip archive: {}", e)))?;

        if archive.len() > VSIX_DEFAULT_MAX_ENTRIES {
            return Err(MarketplaceError::Archive(format!(
                "VSIX entry count {} exceeds limit {}",
                archive.len(),
                VSIX_DEFAULT_MAX_ENTRIES
            )));
        }

        let mut manifest_content: Option<String> = None;
        for i in 0..archive.len() {
            let mut file = archive
                .by_index(i)
                .map_err(|e| MarketplaceError::Archive(format!("Failed to read entry {}: {}", i, e)))?;

            let raw_name = zip_entry_name(&file)?;
            validate_raw_zip_entry_name(&raw_name, file.is_dir())?;
            if is_zip_entry_symlink(&file) {
                return Err(MarketplaceError::Archive(format!(
                    "Unsafe VSIX entry '{}': symlink entries are rejected",
                    raw_name
                )));
            }
            let enclosed = file.enclosed_name().ok_or_else(|| {
                MarketplaceError::Archive(format!(
                    "Unsafe VSIX entry '{}': rejected by path sandbox",
                    raw_name
                ))
            })?;

            if manifest_content.is_none()
                && !file.is_dir()
                && (enclosed == Path::new("extension/package.json")
                    || enclosed == Path::new("package.json"))
            {
                let mut bytes = Vec::new();
                (&mut file)
                    .take(VSIX_MAX_MANIFEST_BYTES + 1)
                    .read_to_end(&mut bytes)?;
                if bytes.len() as u64 > VSIX_MAX_MANIFEST_BYTES {
                    return Err(MarketplaceError::Archive(
                        "VSIX package.json exceeds maximum manifest size".to_string(),
                    ));
                }
                let content = String::from_utf8(bytes).map_err(|e| {
                    MarketplaceError::InvalidManifest(format!(
                        "package.json is not valid UTF-8: {}",
                        e
                    ))
                })?;
                manifest_content = Some(content);
            }
        }

        let Some(content) = manifest_content else {
            return Err(MarketplaceError::NotFound(
                "package.json not found in VSIX archive".to_string(),
            ));
        };
        crate::manifest::ExtensionLoader::parse_manifest(&content)
            .map_err(MarketplaceError::InvalidManifest)
    }

    /// Unpack a `.vsix` ZIP archive into `target_dir` using default zip-slip/zip-bomb protections
    /// and parse the root `package.json`. Automatically strips the standard `"extension/"` prefix
    /// and stages extraction atomically via a temporary sibling directory before renaming.
    pub fn unpack_vsix(
        vsix_bytes: &[u8],
        target_dir: &Path,
    ) -> Result<ExtensionManifest, MarketplaceError> {
        Self::unpack_vsix_with_limits(vsix_bytes, target_dir, VsixUnpackLimits::default())
    }

    /// Unpack a `.vsix` archive with explicit `VsixUnpackLimits` into a temporary staging dir
    /// and atomically rename into `target_dir`.
    pub fn unpack_vsix_with_limits(
        vsix_bytes: &[u8],
        target_dir: &Path,
        limits: VsixUnpackLimits,
    ) -> Result<ExtensionManifest, MarketplaceError> {
        if is_symlink_or_reparse(target_dir) {
            return Err(MarketplaceError::InvalidManifest(format!(
                "Target directory '{}' cannot be a symlink",
                target_dir.display()
            )));
        }

        let reader = std::io::Cursor::new(vsix_bytes);
        let mut archive = zip::ZipArchive::new(reader)
            .map_err(|e| MarketplaceError::Archive(format!("Failed to read zip archive: {}", e)))?;

        if archive.len() > limits.max_entries {
            return Err(MarketplaceError::Archive(format!(
                "Zip-bomb rejected: VSIX entry count {} exceeds limit {}",
                archive.len(),
                limits.max_entries
            )));
        }

        let parent_dir = target_dir
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        std::fs::create_dir_all(parent_dir)?;

        let seq = STAGING_COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let target_name = target_dir
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("ext");
        let staging_dir = parent_dir.join(format!(".staging-{}-{}-{}", target_name, pid, seq));
        if staging_dir.exists() {
            let _ = std::fs::remove_dir_all(&staging_dir);
        }
        std::fs::create_dir_all(&staging_dir)?;
        let mut staging_guard = TempDirGuard::new(staging_dir.clone());

        let mut total_uncompressed: u64 = 0;

        for i in 0..archive.len() {
            let mut file = archive
                .by_index(i)
                .map_err(|e| MarketplaceError::Archive(format!("Failed to read entry {}: {}", i, e)))?;

            let raw_name = zip_entry_name(&file)?;
            validate_raw_zip_entry_name(&raw_name, file.is_dir())?;
            if is_zip_entry_symlink(&file) {
                return Err(MarketplaceError::Archive(format!(
                    "Unsafe VSIX entry '{}': symlink entries are rejected",
                    raw_name
                )));
            }

            let enclosed = file.enclosed_name().ok_or_else(|| {
                MarketplaceError::Archive(format!(
                    "Unsafe VSIX entry '{}': rejected by path sandbox",
                    raw_name
                ))
            })?;

            let declared_size = file.size();
            let compressed_size = file.compressed_size();
            let remaining = limits
                .max_total_uncompressed_bytes
                .saturating_sub(total_uncompressed);
            if declared_size > remaining {
                return Err(MarketplaceError::Archive(format!(
                    "Zip-bomb rejected: uncompressed size exceeds {} byte limit",
                    limits.max_total_uncompressed_bytes
                )));
            }
            if !file.is_dir() {
                check_compression_ratio(&raw_name, declared_size, compressed_size, &limits)?;
            }

            // Strip "extension" prefix if present as VSIX packages place contents in `extension/`
            let dest_rel = enclosed.strip_prefix("extension").unwrap_or(&enclosed);
            if dest_rel.as_os_str().is_empty() {
                continue;
            }

            let dest = staging_dir.join(dest_rel);

            if file.is_dir() {
                std::fs::create_dir_all(&dest)?;
            } else {
                if let Some(parent) = dest.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                let mut outfile = std::fs::File::create(&dest)?;
                let mut limited = (&mut file).take(remaining.saturating_add(1));
                let written = std::io::copy(&mut limited, &mut outfile)?;
                if written > remaining {
                    return Err(MarketplaceError::Archive(format!(
                        "Zip-bomb rejected: decompressed bytes for '{}' exceeded {} byte limit",
                        raw_name, limits.max_total_uncompressed_bytes
                    )));
                }
                check_compression_ratio(&raw_name, written, compressed_size, &limits)?;
                total_uncompressed = total_uncompressed.saturating_add(written);
            }
        }

        let package_json_path = staging_dir.join("package.json");
        if !package_json_path.exists() {
            return Err(MarketplaceError::NotFound(
                "package.json not found in unpacked extension".to_string(),
            ));
        }

        let manifest_content = std::fs::read_to_string(&package_json_path)?;
        let manifest = crate::manifest::ExtensionLoader::parse_manifest(&manifest_content)
            .map_err(MarketplaceError::InvalidManifest)?;

        // Atomically move staging_dir -> target_dir
        if target_dir.exists() {
            let backup_dir = parent_dir.join(format!(".backup-{}-{}-{}", target_name, pid, seq));
            if backup_dir.exists() {
                let _ = std::fs::remove_dir_all(&backup_dir);
            }
            std::fs::rename(target_dir, &backup_dir)?;
            if let Err(err) = std::fs::rename(&staging_dir, target_dir) {
                let _ = std::fs::rename(&backup_dir, target_dir);
                return Err(err.into());
            }
            staging_guard.disarm();
            let _ = std::fs::remove_dir_all(&backup_dir);
        } else {
            std::fs::rename(&staging_dir, target_dir)?;
            staging_guard.disarm();
        }

        Ok(manifest)
    }
}
