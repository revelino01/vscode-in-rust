//! Self-contained binary delta formats for update packages:
//! - `RCDELTA1`: single-blob rolling-hash COPY/INSERT delta with deflate-compressed op stream.
//! - `RCDELTA2`: single-blob rolling-hash COPY/INSERT delta with **uncompressed** op stream
//!   (ideal for already-compressed artifacts or low-CPU patching).
//! - `RCFDLT1\0`: **per-file directory delta bundle** storing per-file `Unchanged` / `Add` /
//!   `Patch` / `Remove` / `Symlink` instructions with SHA-256 verification before AND after
//!   patching, avoiding the archive re-compression avalanche of whole-tarball diffs.
//!
//! Single-blob layout (all integers little-endian):
//! ```text
//! magic          8 bytes  "RCDELTA1" (deflate) or "RCDELTA2" (raw uncompressed)
//! source_len     u64
//! target_len     u64
//! source_sha256  32 bytes
//! target_sha256  32 bytes
//! body           op stream (deflated for RCDELTA1, raw for RCDELTA2):
//!                  0x00 COPY   offset u64, len u64   (bytes from the source)
//!                  0x01 INSERT len u64, <len bytes>  (literal bytes)
//! ```

use flate2::read::DeflateDecoder;
use flate2::write::DeflateEncoder;
use flate2::Compression;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};

const MAGIC_DEFLATE: &[u8; 8] = b"RCDELTA1";
const MAGIC_RAW: &[u8; 8] = b"RCDELTA2";
const MAGIC_DIR_DELTA: &[u8; 8] = b"RCFDLT1\0";
const HEADER_LEN: usize = 8 + 8 + 8 + 32 + 32;
const BLOCK: usize = 32;
const HASH_BASE: u64 = 0x0100_0000_01b3;
const MAX_CANDIDATES_PER_HASH: usize = 8;
const OP_COPY: u8 = 0;
const OP_INSERT: u8 = 1;
/// Refuse to materialise outputs larger than this (guards against hostile headers).
const MAX_TARGET_LEN: u64 = 4 * 1024 * 1024 * 1024;
/// Maximum JSON manifest size inside a per-file directory delta bundle (32 MiB).
const MAX_DIR_MANIFEST_LEN: u64 = 32 * 1024 * 1024;

/// Op-stream compression mode for binary deltas.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DeltaCompression {
    #[default]
    Deflate,
    None,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeltaError {
    Malformed(String),
    SourceMismatch,
    TargetMismatch,
    Io(String),
}

impl std::fmt::Display for DeltaError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Malformed(msg) => write!(f, "malformed delta: {msg}"),
            Self::SourceMismatch => {
                write!(f, "delta does not apply to this source (hash mismatch)")
            }
            Self::TargetMismatch => write!(f, "delta output failed verification (hash mismatch)"),
            Self::Io(msg) => write!(f, "delta I/O error: {msg}"),
        }
    }
}

impl std::error::Error for DeltaError {}

/// SHA-256 of `data`.
pub fn sha256(data: &[u8]) -> [u8; 32] {
    Sha256::digest(data).into()
}

/// Lowercase hex SHA-256 of `data`.
pub fn sha256_hex(data: &[u8]) -> String {
    to_hex(&sha256(data))
}

pub(crate) fn to_hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(DIGITS[(b >> 4) as usize] as char);
        out.push(DIGITS[(b & 0x0f) as usize] as char);
    }
    out
}

/// Returns `true` when `bytes` begins with the `RCFDLT1\0` per-file directory delta magic.
pub fn is_directory_delta(bytes: &[u8]) -> bool {
    bytes.len() >= MAGIC_DIR_DELTA.len() && &bytes[..8] == MAGIC_DIR_DELTA
}

/// Returns `true` when `bytes` begins with `RCDELTA2` (uncompressed single-blob delta).
pub fn is_uncompressed_delta(bytes: &[u8]) -> bool {
    bytes.len() >= MAGIC_RAW.len() && &bytes[..8] == MAGIC_RAW
}

fn block_hash(window: &[u8]) -> u64 {
    window.iter().fold(0u64, |h, &b| {
        h.wrapping_mul(HASH_BASE).wrapping_add(u64::from(b) + 1)
    })
}

/// `HASH_BASE^(BLOCK-1)`, used to remove the outgoing byte from the rolling hash.
fn leading_factor() -> u64 {
    (1..BLOCK).fold(1u64, |acc, _| acc.wrapping_mul(HASH_BASE))
}

struct OpWriter {
    ops: Vec<u8>,
    pending_insert: Vec<u8>,
}

impl OpWriter {
    fn flush_insert(&mut self) {
        if self.pending_insert.is_empty() {
            return;
        }
        self.ops.push(OP_INSERT);
        self.ops
            .extend_from_slice(&(self.pending_insert.len() as u64).to_le_bytes());
        self.ops.append(&mut self.pending_insert);
    }

    fn copy(&mut self, offset: usize, len: usize) {
        self.flush_insert();
        self.ops.push(OP_COPY);
        self.ops.extend_from_slice(&(offset as u64).to_le_bytes());
        self.ops.extend_from_slice(&(len as u64).to_le_bytes());
    }
}

fn build_ops(source: &[u8], target: &[u8]) -> Vec<u8> {
    let mut index: HashMap<u64, Vec<usize>> = HashMap::new();
    if source.len() >= BLOCK {
        for start in (0..=source.len() - BLOCK).step_by(BLOCK) {
            let slot = index
                .entry(block_hash(&source[start..start + BLOCK]))
                .or_default();
            if slot.len() < MAX_CANDIDATES_PER_HASH {
                slot.push(start);
            }
        }
    }

    let mut writer = OpWriter {
        ops: Vec::new(),
        pending_insert: Vec::new(),
    };
    let lead = leading_factor();
    let mut pos = 0usize;
    let mut hash = 0u64;
    let mut hash_valid = false;

    while pos < target.len() {
        if index.is_empty() || pos + BLOCK > target.len() {
            writer.pending_insert.extend_from_slice(&target[pos..]);
            break;
        }
        if !hash_valid {
            hash = block_hash(&target[pos..pos + BLOCK]);
            hash_valid = true;
        }

        let best = index.get(&hash).and_then(|candidates| {
            candidates
                .iter()
                .filter(|&&start| source[start..start + BLOCK] == target[pos..pos + BLOCK])
                .map(|&start| {
                    let mut len = BLOCK;
                    while start + len < source.len()
                        && pos + len < target.len()
                        && source[start + len] == target[pos + len]
                    {
                        len += 1;
                    }
                    (start, len)
                })
                .max_by_key(|&(_, len)| len)
        });

        if let Some((start, len)) = best {
            writer.copy(start, len);
            pos += len;
            hash_valid = false;
            continue;
        }

        let outgoing = target[pos];
        writer.pending_insert.push(outgoing);
        pos += 1;
        if pos + BLOCK <= target.len() {
            let incoming = target[pos + BLOCK - 1];
            hash = hash
                .wrapping_sub((u64::from(outgoing) + 1).wrapping_mul(lead))
                .wrapping_mul(HASH_BASE)
                .wrapping_add(u64::from(incoming) + 1);
        } else {
            hash_valid = false;
        }
    }
    writer.flush_insert();
    writer.ops
}

/// Build a deflate-compressed delta (`RCDELTA1`) that turns `source` into `target`.
pub fn make_delta(source: &[u8], target: &[u8]) -> Vec<u8> {
    make_delta_with_compression(source, target, DeltaCompression::Deflate)
}

/// Build an uncompressed binary delta (`RCDELTA2`) that turns `source` into `target`.
pub fn make_uncompressed_delta(source: &[u8], target: &[u8]) -> Vec<u8> {
    make_delta_with_compression(source, target, DeltaCompression::None)
}

/// Build a binary delta using the requested [`DeltaCompression`] mode.
pub fn make_delta_with_compression(
    source: &[u8],
    target: &[u8],
    compression: DeltaCompression,
) -> Vec<u8> {
    let ops = build_ops(source, target);
    let magic = match compression {
        DeltaCompression::Deflate => MAGIC_DEFLATE,
        DeltaCompression::None => MAGIC_RAW,
    };
    let mut out = Vec::with_capacity(HEADER_LEN + ops.len());
    out.extend_from_slice(magic);
    out.extend_from_slice(&(source.len() as u64).to_le_bytes());
    out.extend_from_slice(&(target.len() as u64).to_le_bytes());
    out.extend_from_slice(&sha256(source));
    out.extend_from_slice(&sha256(target));
    match compression {
        DeltaCompression::Deflate => {
            let mut encoder = DeflateEncoder::new(out, Compression::best());
            encoder
                .write_all(&ops)
                .expect("writing to an in-memory buffer cannot fail");
            encoder
                .finish()
                .expect("finishing an in-memory deflate stream cannot fail")
        }
        DeltaCompression::None => {
            out.extend_from_slice(&ops);
            out
        }
    }
}

fn read_u64(body: &[u8], cursor: &mut usize) -> Result<u64, DeltaError> {
    let end = cursor
        .checked_add(8)
        .filter(|&end| end <= body.len())
        .ok_or_else(|| DeltaError::Malformed("truncated op".to_string()))?;
    let mut buf = [0u8; 8];
    buf.copy_from_slice(&body[*cursor..end]);
    *cursor = end;
    Ok(u64::from_le_bytes(buf))
}

/// Apply either a deflate-compressed (`RCDELTA1`) or uncompressed (`RCDELTA2`) delta to `source`,
/// verifying source SHA-256 before patching and target length + SHA-256 after.
pub fn apply_delta(source: &[u8], delta: &[u8]) -> Result<Vec<u8>, DeltaError> {
    if delta.len() < HEADER_LEN {
        return Err(DeltaError::Malformed(
            "missing RCDELTA1/RCDELTA2 header".to_string(),
        ));
    }
    let compressed = if &delta[..8] == MAGIC_DEFLATE {
        true
    } else if &delta[..8] == MAGIC_RAW {
        false
    } else {
        return Err(DeltaError::Malformed(
            "missing RCDELTA1/RCDELTA2 header".to_string(),
        ));
    };
    let mut header_cursor = 8usize;
    let source_len = read_u64(delta, &mut header_cursor)?;
    let target_len = read_u64(delta, &mut header_cursor)?;
    let source_hash = &delta[24..56];
    let target_hash = &delta[56..88];
    if source_len != source.len() as u64 || sha256(source)[..] != source_hash[..] {
        return Err(DeltaError::SourceMismatch);
    }
    if target_len > MAX_TARGET_LEN {
        return Err(DeltaError::Malformed(format!(
            "target length {target_len} exceeds the {MAX_TARGET_LEN}-byte limit"
        )));
    }

    let max_body = target_len.saturating_mul(2).saturating_add(1 << 20);
    let owned_body: Vec<u8>;
    let body: &[u8] = if compressed {
        let mut buf = Vec::new();
        DeflateDecoder::new(&delta[HEADER_LEN..])
            .take(max_body)
            .read_to_end(&mut buf)
            .map_err(|e| DeltaError::Io(e.to_string()))?;
        owned_body = buf;
        &owned_body
    } else {
        let raw = &delta[HEADER_LEN..];
        if raw.len() as u64 > max_body {
            return Err(DeltaError::Malformed(
                "uncompressed delta body exceeds safety bound".to_string(),
            ));
        }
        raw
    };

    let capacity = usize::try_from(target_len)
        .map_err(|_| DeltaError::Malformed("target length overflows usize".to_string()))?;
    let mut out = Vec::with_capacity(capacity);
    let mut cursor = 0usize;
    while cursor < body.len() {
        let op = body[cursor];
        cursor += 1;
        match op {
            OP_COPY => {
                let offset = read_u64(body, &mut cursor)?;
                let len = read_u64(body, &mut cursor)?;
                let start = usize::try_from(offset)
                    .map_err(|_| DeltaError::Malformed("copy offset overflow".to_string()))?;
                let end = usize::try_from(len)
                    .ok()
                    .and_then(|len| start.checked_add(len))
                    .filter(|&end| end <= source.len())
                    .ok_or_else(|| {
                        DeltaError::Malformed("copy range outside source".to_string())
                    })?;
                out.extend_from_slice(&source[start..end]);
            }
            OP_INSERT => {
                let len = read_u64(body, &mut cursor)?;
                let end = usize::try_from(len)
                    .ok()
                    .and_then(|len| cursor.checked_add(len))
                    .filter(|&end| end <= body.len())
                    .ok_or_else(|| {
                        DeltaError::Malformed("insert runs past end of delta".to_string())
                    })?;
                out.extend_from_slice(&body[cursor..end]);
                cursor = end;
            }
            other => {
                return Err(DeltaError::Malformed(format!("unknown op 0x{other:02x}")));
            }
        }
        if out.len() as u64 > target_len {
            return Err(DeltaError::TargetMismatch);
        }
    }

    if out.len() as u64 != target_len || sha256(&out)[..] != target_hash[..] {
        return Err(DeltaError::TargetMismatch);
    }
    Ok(out)
}

// ============================================================================
// Per-File Directory Delta Format (`RCFDLT1\0`)
// ============================================================================

/// Instruction for a single file or symlink inside an `RCFDLT1\0` directory delta bundle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "camelCase")]
pub enum FileDeltaOp {
    Unchanged {
        path: String,
        sha256: String,
        size: u64,
        #[serde(default)]
        executable: bool,
    },
    Add {
        path: String,
        sha256: String,
        size: u64,
        payload_offset: u64,
        payload_len: u64,
        #[serde(default)]
        executable: bool,
    },
    Patch {
        path: String,
        source_sha256: String,
        target_sha256: String,
        target_size: u64,
        payload_offset: u64,
        payload_len: u64,
        #[serde(default)]
        executable: bool,
    },
    Symlink {
        path: String,
        target: String,
    },
    Remove {
        path: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DirectoryDeltaHeader {
    version: u32,
    entries: Vec<FileDeltaOp>,
    target_tree_sha256: String,
}

/// Summary counts returned after applying an `RCFDLT1\0` per-file directory delta.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FileDeltaSummary {
    pub unchanged: usize,
    pub added: usize,
    pub patched: usize,
    pub symlinks: usize,
    pub removed: usize,
}

#[derive(Debug, Clone)]
enum ScannedEntry {
    File {
        bytes: Vec<u8>,
        sha256: String,
        executable: bool,
    },
    Symlink {
        target: String,
    },
}

fn validate_rel_posix_path(raw: &str) -> Result<PathBuf, DeltaError> {
    if raw.is_empty() || raw.contains('\0') || raw.contains('\\') || raw.starts_with('/') {
        return Err(DeltaError::Malformed(format!(
            "illegal relative delta path '{raw}'"
        )));
    }
    let mut out = PathBuf::new();
    for seg in raw.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." || seg.contains(':') {
            return Err(DeltaError::Malformed(format!(
                "illegal path segment '{seg}' in delta path '{raw}'"
            )));
        }
        out.push(seg);
    }
    if out
        .components()
        .any(|c| !matches!(c, Component::Normal(_)))
    {
        return Err(DeltaError::Malformed(format!(
            "non-normal path component in delta path '{raw}'"
        )));
    }
    Ok(out)
}

fn scan_directory(root: &Path) -> Result<BTreeMap<String, ScannedEntry>, DeltaError> {
    fn walk(
        base: &Path,
        dir: &Path,
        out: &mut BTreeMap<String, ScannedEntry>,
    ) -> Result<(), DeltaError> {
        let entries = std::fs::read_dir(dir).map_err(|e| DeltaError::Io(e.to_string()))?;
        for entry in entries {
            let entry = entry.map_err(|e| DeltaError::Io(e.to_string()))?;
            let path = entry.path();
            let meta = std::fs::symlink_metadata(&path).map_err(|e| DeltaError::Io(e.to_string()))?;
            let rel = path
                .strip_prefix(base)
                .map_err(|e| DeltaError::Io(e.to_string()))?;
            let rel_str = rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            if meta.file_type().is_symlink() {
                let target = std::fs::read_link(&path)
                    .map_err(|e| DeltaError::Io(e.to_string()))?
                    .to_string_lossy()
                    .into_owned();
                out.insert(rel_str, ScannedEntry::Symlink { target });
            } else if meta.file_type().is_dir() {
                walk(base, &path, out)?;
            } else if meta.file_type().is_file() {
                let bytes = std::fs::read(&path).map_err(|e| DeltaError::Io(e.to_string()))?;
                let digest = sha256_hex(&bytes);
                #[cfg(unix)]
                let executable = {
                    use std::os::unix::fs::PermissionsExt;
                    (meta.permissions().mode() & 0o111) != 0
                };
                #[cfg(not(unix))]
                let executable = false;
                out.insert(
                    rel_str,
                    ScannedEntry::File {
                        bytes,
                        sha256: digest,
                        executable,
                    },
                );
            }
        }
        Ok(())
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out)?;
    Ok(out)
}

fn compute_tree_digest(entries: &BTreeMap<String, String>) -> String {
    let mut hasher = Sha256::new();
    for (rel, sig) in entries {
        hasher.update(rel.as_bytes());
        hasher.update(b"\0");
        hasher.update(sig.as_bytes());
        hasher.update(b"\n");
    }
    to_hex(&hasher.finalize())
}

/// Build an `RCFDLT1\0` per-file directory delta transforming `old_dir` into `new_dir`.
///
/// Unchanged files are referenced only by SHA-256; modified files store a binary delta
/// (`RCDELTA1` or `RCDELTA2` per `compression`), or raw `Add` when the delta isn't smaller.
pub fn make_directory_delta(
    old_dir: &Path,
    new_dir: &Path,
    compression: DeltaCompression,
) -> Result<Vec<u8>, DeltaError> {
    let old_map = scan_directory(old_dir)?;
    let new_map = scan_directory(new_dir)?;

    let mut ops = Vec::new();
    let mut arena = Vec::new();
    let mut tree_sigs: BTreeMap<String, String> = BTreeMap::new();

    for (path, new_entry) in &new_map {
        match new_entry {
            ScannedEntry::Symlink { target } => {
                tree_sigs.insert(path.clone(), format!("L:{target}"));
                ops.push(FileDeltaOp::Symlink {
                    path: path.clone(),
                    target: target.clone(),
                });
            }
            ScannedEntry::File {
                bytes: new_bytes,
                sha256: new_hash,
                executable,
            } => {
                tree_sigs.insert(path.clone(), format!("F:{new_hash}"));
                if let Some(ScannedEntry::File {
                    bytes: old_bytes,
                    sha256: old_hash,
                    ..
                }) = old_map.get(path)
                {
                    if old_hash == new_hash {
                        ops.push(FileDeltaOp::Unchanged {
                            path: path.clone(),
                            sha256: new_hash.clone(),
                            size: new_bytes.len() as u64,
                            executable: *executable,
                        });
                        continue;
                    }
                    let patch = make_delta_with_compression(old_bytes, new_bytes, compression);
                    if patch.len() < new_bytes.len() {
                        let offset = arena.len() as u64;
                        let len = patch.len() as u64;
                        arena.extend_from_slice(&patch);
                        ops.push(FileDeltaOp::Patch {
                            path: path.clone(),
                            source_sha256: old_hash.clone(),
                            target_sha256: new_hash.clone(),
                            target_size: new_bytes.len() as u64,
                            payload_offset: offset,
                            payload_len: len,
                            executable: *executable,
                        });
                        continue;
                    }
                }
                let offset = arena.len() as u64;
                let len = new_bytes.len() as u64;
                arena.extend_from_slice(new_bytes);
                ops.push(FileDeltaOp::Add {
                    path: path.clone(),
                    sha256: new_hash.clone(),
                    size: len,
                    payload_offset: offset,
                    payload_len: len,
                    executable: *executable,
                });
            }
        }
    }

    for old_path in old_map.keys() {
        if !new_map.contains_key(old_path) {
            ops.push(FileDeltaOp::Remove {
                path: old_path.clone(),
            });
        }
    }

    let header = DirectoryDeltaHeader {
        version: 1,
        entries: ops,
        target_tree_sha256: compute_tree_digest(&tree_sigs),
    };
    let header_json =
        serde_json::to_vec(&header).map_err(|e| DeltaError::Malformed(e.to_string()))?;

    let mut out = Vec::with_capacity(8 + 8 + header_json.len() + arena.len());
    out.extend_from_slice(MAGIC_DIR_DELTA);
    out.extend_from_slice(&(header_json.len() as u64).to_le_bytes());
    out.extend_from_slice(&header_json);
    out.extend_from_slice(&arena);
    Ok(out)
}

fn slice_arena(arena: &[u8], offset: u64, len: u64) -> Result<&[u8], DeltaError> {
    let start = usize::try_from(offset)
        .map_err(|_| DeltaError::Malformed("arena offset overflow".to_string()))?;
    let end = usize::try_from(len)
        .ok()
        .and_then(|l| start.checked_add(l))
        .filter(|&e| e <= arena.len())
        .ok_or_else(|| DeltaError::Malformed("arena slice out of bounds".to_string()))?;
    Ok(&arena[start..end])
}

#[cfg(unix)]
fn apply_executable_bit(path: &Path, executable: bool) -> Result<(), DeltaError> {
    use std::os::unix::fs::PermissionsExt;
    let mode = if executable { 0o755 } else { 0o644 };
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
        .map_err(|e| DeltaError::Io(e.to_string()))
}

#[cfg(not(unix))]
fn apply_executable_bit(_path: &Path, _executable: bool) -> Result<(), DeltaError> {
    Ok(())
}

/// Apply an `RCFDLT1\0` per-file directory delta against `old_dir`, materialising the verified
/// target tree into `out_dir` (which is recreated cleanly). Verifies SHA-256 of every source file
/// before patching, every written file after patching, and the overall `target_tree_sha256`.
pub fn apply_directory_delta(
    old_dir: &Path,
    delta_bytes: &[u8],
    out_dir: &Path,
) -> Result<FileDeltaSummary, DeltaError> {
    if delta_bytes.len() < 16 || &delta_bytes[..8] != MAGIC_DIR_DELTA {
        return Err(DeltaError::Malformed("missing RCFDLT1 header".to_string()));
    }
    let mut cursor = 8usize;
    let header_len = read_u64(delta_bytes, &mut cursor)?;
    if header_len > MAX_DIR_MANIFEST_LEN {
        return Err(DeltaError::Malformed(
            "directory delta manifest exceeds size limit".to_string(),
        ));
    }
    let header_end = usize::try_from(header_len)
        .ok()
        .and_then(|l| cursor.checked_add(l))
        .filter(|&e| e <= delta_bytes.len())
        .ok_or_else(|| DeltaError::Malformed("truncated directory delta manifest".to_string()))?;
    let header: DirectoryDeltaHeader = serde_json::from_slice(&delta_bytes[cursor..header_end])
        .map_err(|e| DeltaError::Malformed(format!("invalid directory delta manifest: {e}")))?;
    if header.version != 1 {
        return Err(DeltaError::Malformed(format!(
            "unsupported directory delta version {}",
            header.version
        )));
    }
    let arena = &delta_bytes[header_end..];

    if out_dir.exists() {
        std::fs::remove_dir_all(out_dir).map_err(|e| DeltaError::Io(e.to_string()))?;
    }
    std::fs::create_dir_all(out_dir).map_err(|e| DeltaError::Io(e.to_string()))?;

    let mut summary = FileDeltaSummary::default();
    let mut tree_sigs: BTreeMap<String, String> = BTreeMap::new();
    let mut deferred_symlinks: Vec<(&str, PathBuf, &str)> = Vec::new();

    for op in &header.entries {
        match op {
            FileDeltaOp::Unchanged {
                path,
                sha256: expected_hash,
                size,
                executable,
            } => {
                let rel = validate_rel_posix_path(path)?;
                let src = old_dir.join(&rel);
                let bytes = std::fs::read(&src).map_err(|_| DeltaError::SourceMismatch)?;
                if bytes.len() as u64 != *size || !sha256_hex(&bytes).eq_ignore_ascii_case(expected_hash) {
                    return Err(DeltaError::SourceMismatch);
                }
                ensure_no_symlink_components(out_dir, &rel)?;
                let dst = out_dir.join(&rel);
                if let Some(parent) = dst.parent() {
                    std::fs::create_dir_all(parent).map_err(|e| DeltaError::Io(e.to_string()))?;
                }
                std::fs::write(&dst, &bytes).map_err(|e| DeltaError::Io(e.to_string()))?;
                apply_executable_bit(&dst, *executable)?;
                tree_sigs.insert(path.clone(), format!("F:{}", expected_hash.to_ascii_lowercase()));
                summary.unchanged += 1;
            }
            FileDeltaOp::Add {
                path,
                sha256: expected_hash,
                size,
                payload_offset,
                payload_len,
                executable,
            } => {
                let rel = validate_rel_posix_path(path)?;
                let payload = slice_arena(arena, *payload_offset, *payload_len)?;
                if payload.len() as u64 != *size
                    || !sha256_hex(payload).eq_ignore_ascii_case(expected_hash)
                {
                    return Err(DeltaError::TargetMismatch);
                }
                ensure_no_symlink_components(out_dir, &rel)?;
                let dst = out_dir.join(&rel);
                if let Some(parent) = dst.parent() {
                    std::fs::create_dir_all(parent).map_err(|e| DeltaError::Io(e.to_string()))?;
                }
                std::fs::write(&dst, payload).map_err(|e| DeltaError::Io(e.to_string()))?;
                apply_executable_bit(&dst, *executable)?;
                tree_sigs.insert(path.clone(), format!("F:{}", expected_hash.to_ascii_lowercase()));
                summary.added += 1;
            }
            FileDeltaOp::Patch {
                path,
                source_sha256,
                target_sha256,
                target_size,
                payload_offset,
                payload_len,
                executable,
            } => {
                let rel = validate_rel_posix_path(path)?;
                let src = old_dir.join(&rel);
                let old_bytes = std::fs::read(&src).map_err(|_| DeltaError::SourceMismatch)?;
                if !sha256_hex(&old_bytes).eq_ignore_ascii_case(source_sha256) {
                    return Err(DeltaError::SourceMismatch);
                }
                let patch_bytes = slice_arena(arena, *payload_offset, *payload_len)?;
                let new_bytes = apply_delta(&old_bytes, patch_bytes)?;
                if new_bytes.len() as u64 != *target_size
                    || !sha256_hex(&new_bytes).eq_ignore_ascii_case(target_sha256)
                {
                    return Err(DeltaError::TargetMismatch);
                }
                ensure_no_symlink_components(out_dir, &rel)?;
                let dst = out_dir.join(&rel);
                if let Some(parent) = dst.parent() {
                    std::fs::create_dir_all(parent).map_err(|e| DeltaError::Io(e.to_string()))?;
                }
                std::fs::write(&dst, &new_bytes).map_err(|e| DeltaError::Io(e.to_string()))?;
                apply_executable_bit(&dst, *executable)?;
                tree_sigs.insert(path.clone(), format!("F:{}", target_sha256.to_ascii_lowercase()));
                summary.patched += 1;
            }
            FileDeltaOp::Symlink { path, target } => {
                let rel = validate_rel_posix_path(path)?;
                if target.contains('\0') {
                    return Err(DeltaError::Malformed("symlink target contains NUL".to_string()));
                }
                deferred_symlinks.push((path.as_str(), rel, target.as_str()));
            }
            FileDeltaOp::Remove { path } => {
                let _ = validate_rel_posix_path(path)?;
                summary.removed += 1;
            }
        }
    }

    // Create symlinks only after all regular files are materialized so earlier symlink
    // entries cannot redirect subsequent writes outside `out_dir`.
    for (path, rel, target) in deferred_symlinks {
        ensure_no_symlink_components(out_dir, &rel)?;
        let dst = out_dir.join(&rel);
        if std::fs::symlink_metadata(&dst).is_ok() {
            return Err(DeltaError::Malformed(format!(
                "symlink path collides with existing entry: {path}"
            )));
        }
        if let Some(parent) = dst.parent() {
            std::fs::create_dir_all(parent).map_err(|e| DeltaError::Io(e.to_string()))?;
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, &dst)
            .map_err(|e| DeltaError::Io(e.to_string()))?;
        #[cfg(windows)]
        std::os::windows::fs::symlink_file(target, &dst)
            .map_err(|e| DeltaError::Io(e.to_string()))?;
        tree_sigs.insert(path.to_string(), format!("L:{target}"));
        summary.symlinks += 1;
    }

    let actual_tree = compute_tree_digest(&tree_sigs);
    if !actual_tree.eq_ignore_ascii_case(&header.target_tree_sha256) {
        let _ = std::fs::remove_dir_all(out_dir);
        return Err(DeltaError::TargetMismatch);
    }
    Ok(summary)
}

fn ensure_no_symlink_components(root: &Path, rel: &Path) -> Result<(), DeltaError> {
    let mut cursor = root.to_path_buf();
    for component in rel.components() {
        cursor.push(component);
        if let Ok(meta) = std::fs::symlink_metadata(&cursor) {
            if meta.file_type().is_symlink() {
                return Err(DeltaError::Malformed(format!(
                    "refusing to traverse or overwrite symlink component: {}",
                    rel.display()
                )));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn pseudo_random(len: usize, seed: u64) -> Vec<u8> {
        let mut state = seed.max(1);
        (0..len)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                (state & 0xff) as u8
            })
            .collect()
    }

    #[test]
    fn round_trips_random_and_empty_inputs_compressed_and_uncompressed() {
        for (source, target) in [
            (Vec::new(), Vec::new()),
            (Vec::new(), b"brand new".to_vec()),
            (b"old contents".to_vec(), Vec::new()),
            (pseudo_random(10_000, 1), pseudo_random(12_345, 2)),
            (b"short".to_vec(), b"tiny".to_vec()),
        ] {
            let compressed = make_delta(&source, &target);
            assert!(!is_uncompressed_delta(&compressed));
            assert_eq!(apply_delta(&source, &compressed).unwrap(), target);

            let raw = make_uncompressed_delta(&source, &target);
            assert!(is_uncompressed_delta(&raw));
            assert_eq!(apply_delta(&source, &raw).unwrap(), target);
        }
    }

    #[test]
    fn similar_inputs_produce_a_small_delta() {
        let source = pseudo_random(256 * 1024, 7);
        let mut target = source.clone();
        target[100_000..100_016].copy_from_slice(b"PATCHED-SECTION!");
        target.drain(150_000..151_000);
        target.extend_from_slice(b"appended trailer bytes");
        for mode in [DeltaCompression::Deflate, DeltaCompression::None] {
            let delta = make_delta_with_compression(&source, &target, mode);
            assert_eq!(apply_delta(&source, &delta).unwrap(), target);
            assert!(
                delta.len() < target.len() / 20,
                "mode {mode:?}: delta {} bytes for a {}-byte target",
                delta.len(),
                target.len()
            );
        }
    }

    #[test]
    fn per_file_directory_delta_round_trips_and_verifies_hashes() {
        let tmp = tempdir().unwrap();
        let old_dir = tmp.path().join("old");
        let new_dir = tmp.path().join("new");
        let out_dir = tmp.path().join("out");
        std::fs::create_dir_all(old_dir.join("bin")).unwrap();
        std::fs::create_dir_all(old_dir.join("resources")).unwrap();
        std::fs::create_dir_all(new_dir.join("bin")).unwrap();
        std::fs::create_dir_all(new_dir.join("resources")).unwrap();

        let big_bin_old = pseudo_random(64 * 1024, 99);
        let mut big_bin_new = big_bin_old.clone();
        big_bin_new[4096..4112].copy_from_slice(b"NEW-RUSTCODE-BIN");

        std::fs::write(old_dir.join("bin/rustcode"), &big_bin_old).unwrap();
        std::fs::write(old_dir.join("resources/same.txt"), b"unchanged asset").unwrap();
        std::fs::write(old_dir.join("resources/obsolete.txt"), b"remove me").unwrap();

        std::fs::write(new_dir.join("bin/rustcode"), &big_bin_new).unwrap();
        std::fs::write(new_dir.join("resources/same.txt"), b"unchanged asset").unwrap();
        std::fs::write(new_dir.join("resources/added.txt"), b"brand new file").unwrap();

        let bundle = make_directory_delta(&old_dir, &new_dir, DeltaCompression::None).unwrap();
        assert!(is_directory_delta(&bundle));
        assert!(bundle.len() < big_bin_new.len() / 4);

        let summary = apply_directory_delta(&old_dir, &bundle, &out_dir).unwrap();
        assert_eq!(
            summary,
            FileDeltaSummary {
                unchanged: 1,
                added: 1,
                patched: 1,
                symlinks: 0,
                removed: 1,
            }
        );
        assert_eq!(std::fs::read(out_dir.join("bin/rustcode")).unwrap(), big_bin_new);
        assert_eq!(
            std::fs::read(out_dir.join("resources/same.txt")).unwrap(),
            b"unchanged asset"
        );
        assert_eq!(
            std::fs::read(out_dir.join("resources/added.txt")).unwrap(),
            b"brand new file"
        );
        assert!(!out_dir.join("resources/obsolete.txt").exists());

        // Tampering with source file fails with SourceMismatch before installing.
        std::fs::write(old_dir.join("resources/same.txt"), b"tampered").unwrap();
        assert_eq!(
            apply_directory_delta(&old_dir, &bundle, &out_dir),
            Err(DeltaError::SourceMismatch)
        );
    }

    #[test]
    fn rejects_wrong_source_and_corrupted_deltas() {
        let source = pseudo_random(64 * 1024, 11);
        let mut target = source.clone();
        target[10] ^= 0xff;
        let delta = make_delta(&source, &target);

        let mut other_source = source.clone();
        other_source[0] ^= 1;
        assert_eq!(
            apply_delta(&other_source, &delta),
            Err(DeltaError::SourceMismatch)
        );

        let mut bad_magic = delta.clone();
        bad_magic[0] = b'X';
        assert!(matches!(
            apply_delta(&source, &bad_magic),
            Err(DeltaError::Malformed(_))
        ));

        let mut bad_target_hash = delta.clone();
        bad_target_hash[60] ^= 0xff;
        assert_eq!(
            apply_delta(&source, &bad_target_hash),
            Err(DeltaError::TargetMismatch)
        );

        let truncated = &delta[..delta.len() - 4];
        assert!(apply_delta(&source, truncated).is_err());

        // Directory delta rejects path traversal segments.
        assert!(validate_rel_posix_path("../escape").is_err());
        assert!(validate_rel_posix_path("/abs/path").is_err());
        assert!(validate_rel_posix_path("a\\b").is_err());
        assert!(validate_rel_posix_path("C:/win").is_err());
    }

    #[test]
    fn sha256_hex_matches_known_vector() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
