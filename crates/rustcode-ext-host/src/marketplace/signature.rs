//! Cryptographic VSIX publisher signature verification using Ed25519 + SHA-256.
//!
//! Supports:
//! - JSON manifest signature envelopes (`{ algorithm, keyId, publisher, sha256, signature }`)
//! - Open VSX-style `.sigzip` archives containing `signature.json` or `signature.sig` (+ `signature.sha256`)
//! - Raw 64-byte / base64 Ed25519 signatures over the VSIX SHA-256 digest
//! - Trusted publisher keyring with per-publisher keys, revocation flags, and optional `"*"` registry root keys
//! - Configurable `extensions.verifySignature` policy (`off` / `warn` / `strict`)

use super::types::MarketplaceError;
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use rustcode_platform::configuration::ConfigurationService;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::Path;

/// Maximum `.sigzip` archive size accepted during verification (2 MiB).
pub const MAX_SIGZIP_BYTES: usize = 2 * 1024 * 1024;
/// Maximum entry count inside a `.sigzip` archive.
pub const MAX_SIGZIP_ENTRIES: usize = 16;
/// Maximum uncompressed size of a single entry inside `.sigzip` (256 KiB).
pub const MAX_SIGZIP_ENTRY_BYTES: u64 = 256 * 1024;

/// Signature verification policy mapped from `extensions.verifySignature`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SignatureVerificationPolicy {
    /// Do not enforce publisher signatures (SHA-256 digest is still computed and reported).
    Off,
    /// Verify when a signature is present (reject invalid/tampered signatures); allow unsigned with warning.
    #[default]
    Warn,
    /// Require a valid cryptographic Ed25519 signature from a non-revoked trusted publisher key.
    Strict,
}

impl SignatureVerificationPolicy {
    pub fn from_configuration(config: &ConfigurationService) -> Self {
        match config.get_value("extensions.verifySignature") {
            Some(serde_json::Value::Bool(true)) => Self::Strict,
            Some(serde_json::Value::Bool(false)) => Self::Off,
            Some(serde_json::Value::String(s)) => match s.trim().to_ascii_lowercase().as_str() {
                "strict" | "true" | "require" | "on" => Self::Strict,
                "off" | "false" | "none" => Self::Off,
                _ => Self::Warn,
            },
            _ => Self::Warn,
        }
    }
}

/// Trusted Ed25519 public key bound to a publisher namespace (or `"*"` for a trusted registry root).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrustedPublisherKey {
    pub publisher: String,
    pub key_id: String,
    pub public_key_base64: String,
    #[serde(default)]
    pub revoked: bool,
}

impl TrustedPublisherKey {
    pub fn from_raw_bytes(
        publisher: impl Into<String>,
        key_id: impl Into<String>,
        public_key: &[u8; 32],
    ) -> Self {
        Self {
            publisher: publisher.into(),
            key_id: key_id.into(),
            public_key_base64: BASE64.encode(public_key),
            revoked: false,
        }
    }

    pub fn verifying_key(&self) -> Result<VerifyingKey, MarketplaceError> {
        let decoded = BASE64.decode(self.public_key_base64.trim()).map_err(|e| {
            MarketplaceError::SignatureInvalid(format!(
                "Invalid base64 public key for '{}': {}",
                self.key_id, e
            ))
        })?;
        let arr: [u8; 32] = decoded.try_into().map_err(|_| {
            MarketplaceError::SignatureInvalid(format!(
                "Ed25519 public key '{}' must be exactly 32 bytes",
                self.key_id
            ))
        })?;
        VerifyingKey::from_bytes(&arr).map_err(|e| {
            MarketplaceError::SignatureInvalid(format!(
                "Malformed Ed25519 public key '{}': {}",
                self.key_id, e
            ))
        })
    }
}

/// Collection of trusted publisher Ed25519 keys with optional disk persistence.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PublisherKeyring {
    #[serde(default)]
    pub keys: Vec<TrustedPublisherKey>,
}

impl PublisherKeyring {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add_key(&mut self, key: TrustedPublisherKey) {
        self.keys.retain(|k| {
            !(k.publisher.eq_ignore_ascii_case(&key.publisher) && k.key_id == key.key_id)
        });
        self.keys.push(key);
    }

    pub fn revoke_key(&mut self, publisher: &str, key_id: &str) -> bool {
        let mut found = false;
        for key in &mut self.keys {
            if key.publisher.eq_ignore_ascii_case(publisher) && key.key_id == key_id {
                key.revoked = true;
                found = true;
            }
        }
        found
    }

    pub fn remove_key(&mut self, publisher: &str, key_id: &str) -> bool {
        let before = self.keys.len();
        self.keys
            .retain(|k| !(k.publisher.eq_ignore_ascii_case(publisher) && k.key_id == key_id));
        self.keys.len() != before
    }

    pub fn load_from_file(path: &Path) -> Result<Self, MarketplaceError> {
        match std::fs::read_to_string(path) {
            Ok(raw) => serde_json::from_str(&raw)
                .map_err(|e| MarketplaceError::Serialization(format!("Invalid keyring JSON: {}", e))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e.into()),
        }
    }

    pub fn save_to_file(&self, path: &Path) -> Result<(), MarketplaceError> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| MarketplaceError::Serialization(e.to_string()))?;
        std::fs::write(path, json)?;
        Ok(())
    }

    fn candidate_keys<'a>(
        &'a self,
        publisher: &str,
        key_id: Option<&str>,
    ) -> Result<Vec<&'a TrustedPublisherKey>, MarketplaceError> {
        let matching: Vec<&TrustedPublisherKey> = self
            .keys
            .iter()
            .filter(|k| {
                (k.publisher.eq_ignore_ascii_case(publisher) || k.publisher == "*")
                    && key_id.is_none_or(|kid| k.key_id == kid)
            })
            .collect();
        if matching.is_empty() {
            return Err(MarketplaceError::SignatureInvalid(format!(
                "No trusted key registered for publisher '{}'{}",
                publisher,
                key_id
                    .map(|k| format!(" (keyId: '{}')", k))
                    .unwrap_or_default()
            )));
        }
        let active: Vec<&TrustedPublisherKey> = matching.into_iter().filter(|k| !k.revoked).collect();
        if active.is_empty() {
            return Err(MarketplaceError::SignatureInvalid(format!(
                "Trusted key for publisher '{}' has been revoked",
                publisher
            )));
        }
        Ok(active)
    }
}

/// JSON signature envelope for VSIX packages (stored directly or inside `.sigzip` as `signature.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VsixSignatureEnvelope {
    pub algorithm: String,
    pub publisher: String,
    pub key_id: String,
    pub sha256: String,
    pub signature: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_key: Option<String>,
}

/// Outcome returned by [`verify_vsix_signature`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "camelCase")]
pub enum SignatureVerificationResult {
    Verified {
        publisher: String,
        key_id: String,
        sha256_hex: String,
    },
    UnsignedAllowed {
        sha256_hex: String,
        warning: String,
    },
    Skipped {
        sha256_hex: String,
    },
}

fn canonical_signing_message(publisher: &str, sha256_hex: &str) -> Vec<u8> {
    format!(
        "rustcode-vsix-sig-v1\n{}\n{}\n",
        publisher.trim().to_ascii_lowercase(),
        sha256_hex.trim().to_ascii_lowercase()
    )
    .into_bytes()
}

/// Extract the 32-byte key from an Ed25519 SubjectPublicKeyInfo PEM, as served by Open VSX.
pub fn parse_ed25519_public_key_pem(pem: &[u8]) -> Result<[u8; 32], MarketplaceError> {
    const SPKI_PREFIX: [u8; 12] = [
        0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
    ];
    let body: String = String::from_utf8_lossy(pem)
        .lines()
        .map(str::trim)
        .filter(|line| !line.starts_with("-----"))
        .collect();
    BASE64
        .decode(body)
        .ok()
        .and_then(|der| der.strip_prefix(&SPKI_PREFIX)?.try_into().ok())
        .ok_or_else(|| {
            MarketplaceError::SignatureInvalid("Invalid Ed25519 public key PEM".to_string())
        })
}

/// Compute lowercase hex SHA-256 digest of `data` using audited `sha2::Sha256`.
pub fn compute_sha256_hex(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    let mut out = String::with_capacity(64);
    for b in digest {
        out.push_str(&format!("{:02x}", b));
    }
    out
}

/// Sign `.vsix` bytes with an Ed25519 private key and return a JSON [`VsixSignatureEnvelope`].
pub fn sign_vsix_ed25519(
    vsix_bytes: &[u8],
    publisher: &str,
    key_id: &str,
    signing_key_bytes: &[u8; 32],
) -> Result<Vec<u8>, MarketplaceError> {
    let signing_key = SigningKey::from_bytes(signing_key_bytes);
    let sha256_hex = compute_sha256_hex(vsix_bytes);
    let msg = canonical_signing_message(publisher, &sha256_hex);
    let sig = signing_key.sign(&msg);
    let envelope = VsixSignatureEnvelope {
        algorithm: "ed25519".to_string(),
        publisher: publisher.trim().to_string(),
        key_id: key_id.trim().to_string(),
        sha256: sha256_hex,
        signature: BASE64.encode(sig.to_bytes()),
        public_key: Some(BASE64.encode(signing_key.verifying_key().to_bytes())),
    };
    serde_json::to_vec_pretty(&envelope)
        .map_err(|e| MarketplaceError::Serialization(e.to_string()))
}

/// Sign `.vsix` bytes and package the JSON signature envelope into a `.sigzip` ZIP archive.
pub fn sign_vsix_sigzip(
    vsix_bytes: &[u8],
    publisher: &str,
    key_id: &str,
    signing_key_bytes: &[u8; 32],
) -> Result<Vec<u8>, MarketplaceError> {
    use std::io::Write;
    let envelope_bytes = sign_vsix_ed25519(vsix_bytes, publisher, key_id, signing_key_bytes)?;
    let sha256_hex = compute_sha256_hex(vsix_bytes);
    let mut cursor = std::io::Cursor::new(Vec::new());
    {
        let mut zw = zip::ZipWriter::new(&mut cursor);
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        zw.start_file("signature.json", opts)
            .map_err(|e| MarketplaceError::Archive(e.to_string()))?;
        zw.write_all(&envelope_bytes)?;
        zw.start_file("signature.sha256", opts)
            .map_err(|e| MarketplaceError::Archive(e.to_string()))?;
        zw.write_all(sha256_hex.as_bytes())?;
        zw.finish()
            .map_err(|e| MarketplaceError::Archive(e.to_string()))?;
    }
    Ok(cursor.into_inner())
}

fn unpack_sigzip(bytes: &[u8]) -> Result<(Vec<u8>, Option<String>), MarketplaceError> {
    if bytes.len() > MAX_SIGZIP_BYTES {
        return Err(MarketplaceError::SignatureInvalid(format!(
            ".sigzip archive exceeds maximum size ({} bytes)",
            MAX_SIGZIP_BYTES
        )));
    }
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes))
        .map_err(|e| MarketplaceError::SignatureInvalid(format!("Invalid .sigzip archive: {}", e)))?;
    if archive.len() > MAX_SIGZIP_ENTRIES {
        return Err(MarketplaceError::SignatureInvalid(format!(
            ".sigzip archive entry count {} exceeds limit {}",
            archive.len(),
            MAX_SIGZIP_ENTRIES
        )));
    }
    let mut sig_json: Option<Vec<u8>> = None;
    let mut raw_sig: Option<Vec<u8>> = None;
    let mut sha_file: Option<String> = None;

    for i in 0..archive.len() {
        let mut entry = archive
            .by_index(i)
            .map_err(|e| MarketplaceError::SignatureInvalid(e.to_string()))?;
        let name = entry
            .name()
            .map(|n| n.into_owned())
            .map_err(|e| MarketplaceError::SignatureInvalid(e.to_string()))?;
        if entry.is_dir() || name.contains("..") || name.contains('\\') || name.starts_with('/') {
            continue;
        }
        let mut buf = Vec::new();
        (&mut entry)
            .take(MAX_SIGZIP_ENTRY_BYTES + 1)
            .read_to_end(&mut buf)?;
        if buf.len() as u64 > MAX_SIGZIP_ENTRY_BYTES {
            return Err(MarketplaceError::SignatureInvalid(format!(
                ".sigzip entry '{}' exceeds size limit",
                name
            )));
        }
        let base = name.rsplit('/').next().unwrap_or(&name).to_ascii_lowercase();
        if base == "signature.json" || base == ".signature.json" {
            sig_json = Some(buf);
        } else if base == "signature.sig" || base == ".signature.sig" {
            raw_sig = Some(buf);
        } else if base == "signature.sha256" {
            sha_file = Some(
                String::from_utf8_lossy(&buf)
                    .split_whitespace()
                    .next()
                    .unwrap_or("")
                    .trim()
                    .to_ascii_lowercase(),
            );
        }
    }

    if let Some(json_bytes) = sig_json {
        Ok((json_bytes, sha_file))
    } else if let Some(sig_bytes) = raw_sig {
        Ok((sig_bytes, sha_file))
    } else {
        Err(MarketplaceError::SignatureInvalid(
            ".sigzip archive did not contain signature.json or signature.sig".to_string(),
        ))
    }
}

fn parse_ed25519_sig(raw: &[u8]) -> Result<Signature, MarketplaceError> {
    if raw.len() == 64 {
        let arr: [u8; 64] = raw.try_into().map_err(|_| {
            MarketplaceError::SignatureInvalid("Invalid 64-byte signature".to_string())
        })?;
        return Ok(Signature::from_bytes(&arr));
    }
    let as_str = std::str::from_utf8(raw).map_err(|_| {
        MarketplaceError::SignatureInvalid("Signature is neither 64 raw bytes nor base64".to_string())
    })?;
    let decoded = BASE64.decode(as_str.trim()).map_err(|e| {
        MarketplaceError::SignatureInvalid(format!("Invalid base64 signature: {}", e))
    })?;
    let arr: [u8; 64] = decoded.try_into().map_err(|_| {
        MarketplaceError::SignatureInvalid("Decoded Ed25519 signature must be 64 bytes".to_string())
    })?;
    Ok(Signature::from_bytes(&arr))
}

/// Cryptographically verify a `.vsix` package signature against `keyring` under `policy`.
///
/// - Computes the SHA-256 digest of `vsix_bytes`.
/// - Under `Off`, returns `Skipped`.
/// - Under `Warn`, missing signature returns `UnsignedAllowed`; ANY supplied invalid/tampered
///   signature is STILL rejected with `MarketplaceError::SignatureInvalid`!
/// - Under `Strict`, missing signature is rejected, and valid Ed25519 signature from a non-revoked
///   trusted key matching `publisher` (or `"*"` registry root) is required.
pub fn verify_vsix_signature(
    vsix_bytes: &[u8],
    publisher: &str,
    signature_bytes: Option<&[u8]>,
    keyring: &PublisherKeyring,
    policy: SignatureVerificationPolicy,
) -> Result<SignatureVerificationResult, MarketplaceError> {
    let actual_sha256 = compute_sha256_hex(vsix_bytes);
    if policy == SignatureVerificationPolicy::Off {
        return Ok(SignatureVerificationResult::Skipped {
            sha256_hex: actual_sha256,
        });
    }

    let Some(sig_payload) = signature_bytes.filter(|b| !b.is_empty()) else {
        return match policy {
            SignatureVerificationPolicy::Off => Ok(SignatureVerificationResult::Skipped {
                sha256_hex: actual_sha256,
            }),
            SignatureVerificationPolicy::Warn => Ok(SignatureVerificationResult::UnsignedAllowed {
                sha256_hex: actual_sha256,
                warning: format!(
                    "Extension from publisher '{}' is unsigned (allowed under 'warn' policy)",
                    publisher
                ),
            }),
            SignatureVerificationPolicy::Strict => Err(MarketplaceError::SignatureInvalid(
                format!(
                    "Extension from publisher '{}' is missing a required cryptographic signature",
                    publisher
                ),
            )),
        };
    };

    // Unwrap `.sigzip` if payload starts with ZIP local header (`PK\x03\x04`).
    let (inner_bytes, sidecar_sha) = if sig_payload.starts_with(b"PK\x03\x04") {
        unpack_sigzip(sig_payload)?
    } else {
        (sig_payload.to_vec(), None)
    };

    if let Some(expected_sidecar) = sidecar_sha {
        if !expected_sidecar.is_empty() && expected_sidecar != actual_sha256 {
            return Err(MarketplaceError::SignatureInvalid(format!(
                ".sigzip SHA-256 mismatch: expected {}, got {}",
                expected_sidecar, actual_sha256
            )));
        }
    }

    // Try structured JSON signature envelope first.
    let trimmed_start = inner_bytes
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .unwrap_or(inner_bytes.len());
    if inner_bytes.get(trimmed_start) == Some(&b'{') {
        let envelope: VsixSignatureEnvelope =
            serde_json::from_slice(&inner_bytes).map_err(|e| {
                MarketplaceError::SignatureInvalid(format!("Invalid signature JSON envelope: {}", e))
            })?;
        if !envelope.algorithm.eq_ignore_ascii_case("ed25519") {
            return Err(MarketplaceError::SignatureInvalid(format!(
                "Unsupported signature algorithm '{}': expected 'ed25519'",
                envelope.algorithm
            )));
        }
        if !publisher.trim().is_empty()
            && !envelope.publisher.eq_ignore_ascii_case(publisher.trim())
        {
            return Err(MarketplaceError::SignatureInvalid(format!(
                "Signature publisher '{}' does not match extension publisher '{}'",
                envelope.publisher, publisher
            )));
        }
        let env_sha = envelope.sha256.trim().to_ascii_lowercase();
        if env_sha != actual_sha256 {
            return Err(MarketplaceError::SignatureInvalid(format!(
                "VSIX SHA-256 digest mismatch: envelope {}, actual {}",
                env_sha, actual_sha256
            )));
        }
        let sig = parse_ed25519_sig(envelope.signature.as_bytes())?;
        let target_pub = if publisher.trim().is_empty() {
            envelope.publisher.trim()
        } else {
            publisher.trim()
        };
        let candidates = keyring.candidate_keys(target_pub, Some(envelope.key_id.trim()))?;
        let msg = canonical_signing_message(&envelope.publisher, &actual_sha256);

        for trusted in candidates {
            // If envelope embedded a publicKey, it MUST match the pinned trusted key (no self-signed bypass).
            if let Some(embedded_pk) = envelope.public_key.as_deref().map(str::trim) {
                if !embedded_pk.is_empty() && embedded_pk != trusted.public_key_base64.trim() {
                    continue;
                }
            }
            let vk = trusted.verifying_key()?;
            if vk.verify_strict(&msg, &sig).is_ok() {
                return Ok(SignatureVerificationResult::Verified {
                    publisher: envelope.publisher,
                    key_id: trusted.key_id.clone(),
                    sha256_hex: actual_sha256,
                });
            }
        }
        return Err(MarketplaceError::SignatureInvalid(format!(
            "Ed25519 signature verification failed for publisher '{}' (keyId: '{}')",
            target_pub, envelope.key_id
        )));
    }

    // Raw 64-byte or base64 Ed25519 signature over SHA-256 digest bytes (or canonical message).
    let sig = parse_ed25519_sig(&inner_bytes)?;
    let candidates = keyring.candidate_keys(publisher.trim(), None)?;
    let digest_bytes = Sha256::digest(vsix_bytes);
    let canonical_msg = canonical_signing_message(publisher, &actual_sha256);
    for trusted in candidates {
        let vk = trusted.verifying_key()?;
        // Open VSX signs the raw `.vsix` bytes.
        if vk.verify_strict(vsix_bytes, &sig).is_ok()
            || vk.verify_strict(&digest_bytes, &sig).is_ok()
            || vk.verify_strict(&canonical_msg, &sig).is_ok()
        {
            return Ok(SignatureVerificationResult::Verified {
                publisher: publisher.trim().to_string(),
                key_id: trusted.key_id.clone(),
                sha256_hex: actual_sha256,
            });
        }
    }

    Err(MarketplaceError::SignatureInvalid(format!(
        "Raw Ed25519 signature rejected for publisher '{}'",
        publisher
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_ed25519_vsix_signature_verify_tamper_revoke_and_sigzip() {
        let secret: [u8; 32] = [0x42; 32];
        let sk = SigningKey::from_bytes(&secret);
        let pk = sk.verifying_key().to_bytes();

        let mut keyring = PublisherKeyring::new();
        keyring.add_key(TrustedPublisherKey::from_raw_bytes(
            "rust-lang",
            "key-2026",
            &pk,
        ));

        let vsix = b"PK\x03\x04dummy-vsix-payload-for-signing";
        let env_sig = sign_vsix_ed25519(vsix, "rust-lang", "key-2026", &secret).unwrap();

        let verified = verify_vsix_signature(
            vsix,
            "rust-lang",
            Some(&env_sig),
            &keyring,
            SignatureVerificationPolicy::Strict,
        )
        .unwrap();
        assert!(matches!(
            verified,
            SignatureVerificationResult::Verified { ref key_id, .. } if key_id == "key-2026"
        ));

        // `.sigzip` archive verifies identically
        let sigzip = sign_vsix_sigzip(vsix, "rust-lang", "key-2026", &secret).unwrap();
        assert!(verify_vsix_signature(
            vsix,
            "rust-lang",
            Some(&sigzip),
            &keyring,
            SignatureVerificationPolicy::Strict
        )
        .is_ok());

        // Tampered VSIX bytes rejected even under Warn policy!
        let mut tampered = vsix.to_vec();
        tampered[10] ^= 0xFF;
        assert!(verify_vsix_signature(
            &tampered,
            "rust-lang",
            Some(&env_sig),
            &keyring,
            SignatureVerificationPolicy::Warn
        )
        .is_err());

        // Wrong publisher rejected
        assert!(verify_vsix_signature(
            vsix,
            "evil-pub",
            Some(&env_sig),
            &keyring,
            SignatureVerificationPolicy::Strict
        )
        .is_err());

        // Untrusted self-signed key rejected even though publicKey is embedded
        let untrusted_secret = [0x99; 32];
        let self_signed =
            sign_vsix_ed25519(vsix, "rust-lang", "key-2026", &untrusted_secret).unwrap();
        assert!(verify_vsix_signature(
            vsix,
            "rust-lang",
            Some(&self_signed),
            &keyring,
            SignatureVerificationPolicy::Strict
        )
        .is_err());

        // Unsigned rejected in Strict, allowed with warning in Warn, skipped in Off
        assert!(verify_vsix_signature(
            vsix,
            "rust-lang",
            None,
            &keyring,
            SignatureVerificationPolicy::Strict
        )
        .is_err());
        assert!(matches!(
            verify_vsix_signature(
                vsix,
                "rust-lang",
                None,
                &keyring,
                SignatureVerificationPolicy::Warn
            )
            .unwrap(),
            SignatureVerificationResult::UnsignedAllowed { .. }
        ));
        assert!(matches!(
            verify_vsix_signature(
                vsix,
                "rust-lang",
                None,
                &keyring,
                SignatureVerificationPolicy::Off
            )
            .unwrap(),
            SignatureVerificationResult::Skipped { .. }
        ));

        // Revoked key rejected
        assert!(keyring.revoke_key("rust-lang", "key-2026"));
        assert!(verify_vsix_signature(
            vsix,
            "rust-lang",
            Some(&env_sig),
            &keyring,
            SignatureVerificationPolicy::Strict
        )
        .is_err());
    }
}
