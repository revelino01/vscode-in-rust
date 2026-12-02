//! Self-contained binary delta format for update packages (`RCDELTA1`).
//!
//! Layout (all integers little-endian):
//!
//! ```text
//! magic          8 bytes  "RCDELTA1"
//! source_len     u64
//! target_len     u64
//! source_sha256  32 bytes
//! target_sha256  32 bytes
//! body           deflate stream of ops:
//!                  0x00 COPY   offset u64, len u64   (bytes from the source)
//!                  0x01 INSERT len u64, <len bytes>  (literal bytes)
//! ```
//!
//! [`make_delta`] indexes the source in fixed `BLOCK`-byte blocks by a polynomial rolling hash,
//! scans the target with the same rolling hash, verifies candidate matches byte for byte and
//! extends them forwards, emitting COPY for matched runs and INSERT for everything else. It
//! favours correctness and simplicity over the compression ratio of bsdiff-style suffix sorting.
//! [`apply_delta`] checks the source hash before applying and the target length and hash after.

use flate2::read::DeflateDecoder;
use flate2::write::DeflateEncoder;
use flate2::Compression;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::{Read, Write};

const MAGIC: &[u8; 8] = b"RCDELTA1";
const HEADER_LEN: usize = 8 + 8 + 8 + 32 + 32;
const BLOCK: usize = 32;
const HASH_BASE: u64 = 0x0100_0000_01b3;
const MAX_CANDIDATES_PER_HASH: usize = 8;
const OP_COPY: u8 = 0;
const OP_INSERT: u8 = 1;
/// Refuse to materialise outputs larger than this (guards against hostile headers).
const MAX_TARGET_LEN: u64 = 4 * 1024 * 1024 * 1024;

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
            Self::SourceMismatch => write!(f, "delta does not apply to this source (hash mismatch)"),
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

fn block_hash(window: &[u8]) -> u64 {
    window
        .iter()
        .fold(0u64, |h, &b| h.wrapping_mul(HASH_BASE).wrapping_add(u64::from(b) + 1))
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

/// Build a delta that turns `source` into `target`.
pub fn make_delta(source: &[u8], target: &[u8]) -> Vec<u8> {
    let mut index: HashMap<u64, Vec<usize>> = HashMap::new();
    if source.len() >= BLOCK {
        for start in (0..=source.len() - BLOCK).step_by(BLOCK) {
            let slot = index.entry(block_hash(&source[start..start + BLOCK])).or_default();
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

        // No match: emit one literal byte and roll the hash forward by one position.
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

    let mut out = Vec::with_capacity(HEADER_LEN + writer.ops.len() / 2);
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&(source.len() as u64).to_le_bytes());
    out.extend_from_slice(&(target.len() as u64).to_le_bytes());
    out.extend_from_slice(&sha256(source));
    out.extend_from_slice(&sha256(target));
    let mut encoder = DeflateEncoder::new(out, Compression::best());
    encoder
        .write_all(&writer.ops)
        .expect("writing to an in-memory buffer cannot fail");
    encoder
        .finish()
        .expect("finishing an in-memory deflate stream cannot fail")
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

/// Apply `delta` to `source`, returning the verified target bytes.
pub fn apply_delta(source: &[u8], delta: &[u8]) -> Result<Vec<u8>, DeltaError> {
    if delta.len() < HEADER_LEN || &delta[..8] != MAGIC {
        return Err(DeltaError::Malformed("missing RCDELTA1 header".to_string()));
    }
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

    let mut body = Vec::new();
    DeflateDecoder::new(&delta[HEADER_LEN..])
        .take(target_len.saturating_mul(2).saturating_add(1 << 20))
        .read_to_end(&mut body)
        .map_err(|e| DeltaError::Io(e.to_string()))?;

    let capacity = usize::try_from(target_len)
        .map_err(|_| DeltaError::Malformed("target length overflows usize".to_string()))?;
    let mut out = Vec::with_capacity(capacity);
    let mut cursor = 0usize;
    while cursor < body.len() {
        let op = body[cursor];
        cursor += 1;
        match op {
            OP_COPY => {
                let offset = read_u64(&body, &mut cursor)?;
                let len = read_u64(&body, &mut cursor)?;
                let start = usize::try_from(offset)
                    .map_err(|_| DeltaError::Malformed("copy offset overflow".to_string()))?;
                let end = usize::try_from(len)
                    .ok()
                    .and_then(|len| start.checked_add(len))
                    .filter(|&end| end <= source.len())
                    .ok_or_else(|| DeltaError::Malformed("copy range outside source".to_string()))?;
                out.extend_from_slice(&source[start..end]);
            }
            OP_INSERT => {
                let len = read_u64(&body, &mut cursor)?;
                let end = usize::try_from(len)
                    .ok()
                    .and_then(|len| cursor.checked_add(len))
                    .filter(|&end| end <= body.len())
                    .ok_or_else(|| DeltaError::Malformed("insert runs past end of delta".to_string()))?;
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Deterministic xorshift bytes so tests never depend on an RNG crate.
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
    fn round_trips_random_and_empty_inputs() {
        for (source, target) in [
            (Vec::new(), Vec::new()),
            (Vec::new(), b"brand new".to_vec()),
            (b"old contents".to_vec(), Vec::new()),
            (pseudo_random(10_000, 1), pseudo_random(12_345, 2)),
            (b"short".to_vec(), b"tiny".to_vec()),
        ] {
            let delta = make_delta(&source, &target);
            assert_eq!(apply_delta(&source, &delta).unwrap(), target);
        }
    }

    #[test]
    fn similar_inputs_produce_a_small_delta() {
        let source = pseudo_random(256 * 1024, 7);
        let mut target = source.clone();
        // Edit in the middle, delete a chunk, and append a tail, like a rebuilt binary.
        target[100_000..100_016].copy_from_slice(b"PATCHED-SECTION!");
        target.drain(150_000..151_000);
        target.extend_from_slice(b"appended trailer bytes");
        let delta = make_delta(&source, &target);
        assert_eq!(apply_delta(&source, &delta).unwrap(), target);
        assert!(
            delta.len() < target.len() / 20,
            "delta {} bytes for a {}-byte target",
            delta.len(),
            target.len()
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
    }

    #[test]
    fn sha256_hex_matches_known_vector() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
