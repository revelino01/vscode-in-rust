//! TLS transport helpers, RFC 5280 self-signed Ed25519 X.509 v3 certificate generation,
//! and CSPRNG connection tokens with constant-time comparison.

#![forbid(unsafe_code)]

use crate::authority::hex_encode;
use crate::protocol::RemoteError;
use base64::engine::general_purpose::{STANDARD as B64_STD, URL_SAFE_NO_PAD as B64_URL};
use base64::Engine;
use ed25519_dalek::{Signer, SigningKey};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{verify_tls12_signature, verify_tls13_signature, CryptoProvider};
use rustls::{DigitallySignedStruct, Error as RustlsError, RootCertStore, SignatureScheme};
use rustls_pki_types::{
    CertificateDer, PrivateKeyDer, PrivatePkcs1KeyDer, PrivatePkcs8KeyDer, PrivateSec1KeyDer,
    ServerName, UnixTime,
};
use sha2::{Digest, Sha256};
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use subtle::ConstantTimeEq;
use tokio_rustls::{TlsAcceptor, TlsConnector};

/// Generate a 256-bit CSPRNG connection token encoded as 64 lowercase hex characters.
pub fn generate_connection_token() -> Result<String, RemoteError> {
    let mut bytes = [0u8; 32];
    getrandom::getrandom(&mut bytes).map_err(|e| {
        RemoteError::internal(format!("CSPRNG failure generating connection token: {e}"))
    })?;
    Ok(hex_encode(&bytes))
}

/// Generate a 256-bit CSPRNG connection token encoded as unpadded base64url (43 chars).
pub fn generate_connection_token_base64url() -> Result<String, RemoteError> {
    let mut bytes = [0u8; 32];
    getrandom::getrandom(&mut bytes).map_err(|e| {
        RemoteError::internal(format!("CSPRNG failure generating connection token: {e}"))
    })?;
    Ok(B64_URL.encode(bytes))
}

/// Constant-time comparison for authentication tokens and SHA-256 digests.
pub fn constant_time_eq_bytes(a: &[u8], b: &[u8]) -> bool {
    bool::from(a.ct_eq(b))
}

/// Constant-time string comparison for connection tokens.
pub fn constant_time_token_eq(offered: &str, expected: &str) -> bool {
    constant_time_eq_bytes(offered.as_bytes(), expected.as_bytes())
}

/// Lowercase 64-character hex SHA-256 digest of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    hex_encode(&digest)
}

/// Normalize a user-supplied SHA-256 fingerprint (strips optional `sha256:` prefix and `:` / spaces)
/// and validates it is exactly 64 hex digits.
pub fn normalize_sha256_fingerprint(raw: &str) -> Result<String, RemoteError> {
    let stripped = raw
        .trim()
        .strip_prefix("sha256:")
        .or_else(|| raw.trim().strip_prefix("SHA256:"))
        .unwrap_or(raw.trim());
    let cleaned: String = stripped
        .chars()
        .filter(|c| *c != ':' && !c.is_whitespace())
        .map(|c| c.to_ascii_lowercase())
        .collect();
    if cleaned.len() != 64 || !cleaned.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(RemoteError::invalid_params(format!(
            "invalid SHA-256 fingerprint '{raw}': expected 64 hex characters"
        )));
    }
    Ok(cleaned)
}

/// Whether a `--listen <host:port>` bind string targets loopback only (`127.0.0.0/8`, `::1`, or
/// `localhost`). Any wildcard (`0.0.0.0`, `::`), LAN address, or external hostname returns `false`.
pub fn is_loopback_bind_addr(addr: &str) -> bool {
    let trimmed = addr.trim();
    if let Ok(sock) = trimmed.parse::<SocketAddr>() {
        return sock.ip().is_loopback();
    }
    let host = if let Some(rest) = trimmed.strip_prefix('[') {
        match rest.split_once(']') {
            Some((h, _)) => h,
            None => return false,
        }
    } else {
        match trimmed.rsplit_once(':') {
            Some((h, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => h,
            _ => trimmed,
        }
    };
    if let Ok(ip) = host.parse::<IpAddr>() {
        return ip.is_loopback();
    }
    host.eq_ignore_ascii_case("localhost")
}

/// Extract the host portion of a `<host:port>` bind address for SAN inclusion.
pub fn extract_bind_host(addr: &str) -> Option<String> {
    let trimmed = addr.trim();
    if let Ok(sock) = trimmed.parse::<SocketAddr>() {
        let ip = sock.ip();
        if !ip.is_unspecified() {
            return Some(ip.to_string());
        }
        return None;
    }
    let host = if let Some(rest) = trimmed.strip_prefix('[') {
        rest.split_once(']')?.0
    } else {
        trimmed.rsplit_once(':')?.0
    };
    let host = host.trim();
    if host.is_empty() || host == "0.0.0.0" || host == "::" {
        None
    } else {
        Some(host.to_string())
    }
}

/// Server-side TLS configuration for `rustcode-server --listen`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TlsServerConfig {
    /// Load PEM-encoded certificate chain and private key from disk.
    PemFiles {
        cert_path: PathBuf,
        key_path: PathBuf,
    },
    /// Load PEM-encoded certificate chain and private key from memory.
    PemBytes { cert_pem: String, key_pem: String },
    /// Generate an ephemeral self-signed Ed25519 X.509 v3 certificate for the given SANs
    /// (`localhost`, `127.0.0.1`, and `::1` are always included).
    SelfSigned { sans: Vec<String> },
}

/// Client-side TLS verification configuration.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TlsClientConfig {
    /// Optional path to a PEM-encoded CA certificate bundle.
    pub ca_cert_path: Option<PathBuf>,
    /// Optional in-memory PEM-encoded CA certificate bundle.
    pub ca_cert_pem: Option<String>,
    /// Optional pinned leaf certificate SHA-256 fingerprint (64 hex chars, optional `:` separators).
    /// When set, the server leaf cert digest MUST match in constant time while still verifying
    /// the TLS handshake signature cryptographically.
    pub pinned_sha256: Option<String>,
    /// Optional TLS SNI / verification hostname override.
    pub server_name_override: Option<String>,
}

/// Ephemeral self-signed certificate bundle.
#[derive(Debug, Clone)]
pub struct GeneratedSelfSignedCert {
    pub cert_pem: String,
    pub key_pem: String,
    pub cert_der: Vec<u8>,
    pub sha256_fingerprint: String,
}

/// Decode all PEM blocks `(label, der_bytes)` from `pem`.
pub fn decode_pem_blocks(pem: &str) -> Result<Vec<(String, Vec<u8>)>, RemoteError> {
    let mut blocks = Vec::new();
    let mut current_label: Option<String> = None;
    let mut b64 = String::new();
    for raw_line in pem.lines() {
        let line = raw_line.trim();
        if let Some(label) = line
            .strip_prefix("-----BEGIN ")
            .and_then(|rest| rest.strip_suffix("-----"))
        {
            if current_label.is_some() {
                return Err(RemoteError::invalid_params("nested PEM BEGIN marker"));
            }
            current_label = Some(label.trim().to_string());
            b64.clear();
            continue;
        }
        if let Some(label) = line
            .strip_prefix("-----END ")
            .and_then(|rest| rest.strip_suffix("-----"))
        {
            let Some(expected) = current_label.take() else {
                return Err(RemoteError::invalid_params("unexpected PEM END marker"));
            };
            if expected != label.trim() {
                return Err(RemoteError::invalid_params(format!(
                    "mismatched PEM marker: BEGIN {expected} vs END {}",
                    label.trim()
                )));
            }
            let der = B64_STD.decode(&b64).map_err(|e| {
                RemoteError::invalid_params(format!("invalid base64 in PEM {expected}: {e}"))
            })?;
            blocks.push((expected, der));
            b64.clear();
            continue;
        }
        if current_label.is_some() && !line.is_empty() {
            b64.push_str(line);
        }
    }
    if let Some(unclosed) = current_label {
        return Err(RemoteError::invalid_params(format!(
            "unterminated PEM block '{unclosed}'"
        )));
    }
    Ok(blocks)
}

fn encode_pem(label: &str, der: &[u8]) -> String {
    let encoded = B64_STD.encode(der);
    let mut out = format!("-----BEGIN {label}-----\n");
    for chunk in encoded.as_bytes().chunks(64) {
        if let Ok(s) = std::str::from_utf8(chunk) {
            out.push_str(s);
            out.push('\n');
        }
    }
    out.push_str(&format!("-----END {label}-----\n"));
    out
}

/// Parse one or more X.509 certificates from PEM text.
pub fn load_certs_from_pem(pem: &str) -> Result<Vec<CertificateDer<'static>>, RemoteError> {
    let blocks = decode_pem_blocks(pem)?;
    let certs: Vec<CertificateDer<'static>> = blocks
        .into_iter()
        .filter(|(label, _)| label == "CERTIFICATE")
        .map(|(_, der)| CertificateDer::from(der))
        .collect();
    if certs.is_empty() {
        return Err(RemoteError::invalid_params(
            "no CERTIFICATE block found in PEM input",
        ));
    }
    Ok(certs)
}

/// Parse a private key (`PRIVATE KEY`, `RSA PRIVATE KEY`, or `EC PRIVATE KEY`) from PEM text.
pub fn load_private_key_from_pem(pem: &str) -> Result<PrivateKeyDer<'static>, RemoteError> {
    let blocks = decode_pem_blocks(pem)?;
    for (label, der) in blocks {
        match label.as_str() {
            "PRIVATE KEY" => return Ok(PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(der))),
            "RSA PRIVATE KEY" => return Ok(PrivateKeyDer::Pkcs1(PrivatePkcs1KeyDer::from(der))),
            "EC PRIVATE KEY" => return Ok(PrivateKeyDer::Sec1(PrivateSec1KeyDer::from(der))),
            _ => {}
        }
    }
    Err(RemoteError::invalid_params(
        "no PRIVATE KEY block found in PEM input",
    ))
}

#[allow(deprecated)] // rustls 0.23.48 marks ring deprecated; ring is required for windows-gnu portability
fn ring_provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// Build a [`TlsAcceptor`] and return `(acceptor, leaf_sha256_fingerprint_hex)`.
pub fn build_tls_acceptor(config: &TlsServerConfig) -> Result<(TlsAcceptor, String), RemoteError> {
    let (certs, key) = match config {
        TlsServerConfig::PemFiles {
            cert_path,
            key_path,
        } => {
            let cert_pem = read_pem_file(cert_path, "TLS certificate")?;
            let key_pem = read_pem_file(key_path, "TLS private key")?;
            (
                load_certs_from_pem(&cert_pem)?,
                load_private_key_from_pem(&key_pem)?,
            )
        }
        TlsServerConfig::PemBytes { cert_pem, key_pem } => (
            load_certs_from_pem(cert_pem)?,
            load_private_key_from_pem(key_pem)?,
        ),
        TlsServerConfig::SelfSigned { sans } => {
            let generated = generate_self_signed_cert(sans)?;
            (
                load_certs_from_pem(&generated.cert_pem)?,
                load_private_key_from_pem(&generated.key_pem)?,
            )
        }
    };
    let fingerprint = sha256_hex(certs[0].as_ref());
    let server_cfg = rustls::ServerConfig::builder_with_provider(ring_provider())
        .with_safe_default_protocol_versions()
        .map_err(|e| RemoteError::internal(format!("TLS protocol init failed: {e}")))?
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .map_err(|e| RemoteError::invalid_params(format!("invalid TLS cert/key: {e}")))?;
    Ok((TlsAcceptor::from(Arc::new(server_cfg)), fingerprint))
}

fn read_pem_file(path: &Path, label: &str) -> Result<String, RemoteError> {
    std::fs::read_to_string(path).map_err(|e| {
        RemoteError::from_io(&e, &format!("read {label} '{}'", path.display()))
    })
}

/// Build a [`TlsConnector`] from [`TlsClientConfig`].
pub fn build_tls_connector(config: &TlsClientConfig) -> Result<TlsConnector, RemoteError> {
    let provider = ring_provider();
    let builder = rustls::ClientConfig::builder_with_provider(Arc::clone(&provider))
        .with_safe_default_protocol_versions()
        .map_err(|e| RemoteError::internal(format!("TLS protocol init failed: {e}")))?;

    let client_cfg = if let Some(pin) = &config.pinned_sha256 {
        let normalized = normalize_sha256_fingerprint(pin)?;
        let verifier = PinnedFingerprintVerifier {
            expected_sha256_hex: normalized,
            provider,
        };
        builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(verifier))
            .with_no_client_auth()
    } else {
        let mut roots = RootCertStore::empty();
        if let Some(ca_path) = &config.ca_cert_path {
            let pem = read_pem_file(ca_path, "TLS CA certificate")?;
            for cert in load_certs_from_pem(&pem)? {
                roots.add(cert).map_err(|e| {
                    RemoteError::invalid_params(format!("invalid CA certificate: {e}"))
                })?;
            }
        } else if let Some(ca_pem) = &config.ca_cert_pem {
            for cert in load_certs_from_pem(ca_pem)? {
                roots.add(cert).map_err(|e| {
                    RemoteError::invalid_params(format!("invalid CA certificate: {e}"))
                })?;
            }
        } else {
            roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        }
        builder.with_root_certificates(roots).with_no_client_auth()
    };

    Ok(TlsConnector::from(Arc::new(client_cfg)))
}

/// Resolve the [`ServerName`] for a TLS connection.
pub fn resolve_server_name(
    host: &str,
    override_name: Option<&str>,
) -> Result<ServerName<'static>, RemoteError> {
    let target = override_name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(host)
        .trim_start_matches('[')
        .trim_end_matches(']');
    ServerName::try_from(target.to_string()).map_err(|e| {
        RemoteError::invalid_params(format!("invalid TLS server name '{target}': {e}"))
    })
}

#[derive(Debug)]
struct PinnedFingerprintVerifier {
    expected_sha256_hex: String,
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for PinnedFingerprintVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, RustlsError> {
        let actual = sha256_hex(end_entity.as_ref());
        if constant_time_token_eq(&actual, &self.expected_sha256_hex) {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(RustlsError::General(format!(
                "TLS certificate SHA-256 fingerprint mismatch (got {actual})"
            )))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, RustlsError> {
        verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, RustlsError> {
        verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

// ---------------------------------------------------------------------------
// Minimal RFC 5280 / RFC 8410 Ed25519 self-signed X.509 v3 generator
// ---------------------------------------------------------------------------

fn der_tlv(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(1 + 5 + content.len());
    out.push(tag);
    let len = content.len();
    if len < 0x80 {
        out.push(len as u8);
    } else if len <= 0xFF {
        out.push(0x81);
        out.push(len as u8);
    } else if len <= 0xFFFF {
        out.push(0x82);
        out.extend_from_slice(&(len as u16).to_be_bytes());
    } else {
        out.push(0x84);
        out.extend_from_slice(&(len as u32).to_be_bytes());
    }
    out.extend_from_slice(content);
    out
}

fn der_sequence(parts: &[&[u8]]) -> Vec<u8> {
    let total: usize = parts.iter().map(|p| p.len()).sum();
    let mut body = Vec::with_capacity(total);
    for p in parts {
        body.extend_from_slice(p);
    }
    der_tlv(0x30, &body)
}

fn der_positive_integer(raw: &[u8]) -> Vec<u8> {
    if raw.is_empty() {
        return der_tlv(0x02, &[0]);
    }
    let mut start = 0;
    while start + 1 < raw.len() && raw[start] == 0 {
        start += 1;
    }
    let slice = &raw[start..];
    if slice[0] & 0x80 != 0 {
        let mut body = Vec::with_capacity(slice.len() + 1);
        body.push(0x00);
        body.extend_from_slice(slice);
        der_tlv(0x02, &body)
    } else {
        der_tlv(0x02, slice)
    }
}

fn der_bit_string(bytes: &[u8], unused_bits: u8) -> Vec<u8> {
    let mut body = Vec::with_capacity(bytes.len() + 1);
    body.push(unused_bits);
    body.extend_from_slice(bytes);
    der_tlv(0x03, &body)
}

/// Convert Unix epoch seconds (UTC) into `(year, month, day, hour, minute, second)`.
/// Uses Howard Hinnant's civil-from-days algorithm.
fn unix_to_utc(secs: u64) -> (i32, u32, u32, u32, u32, u32) {
    let days = (secs / 86_400) as i64;
    let rem = (secs % 86_400) as u32;
    let hour = rem / 3600;
    let minute = (rem % 3600) / 60;
    let second = rem % 60;

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = (y + i64::from(m <= 2)) as i32;
    (year, m as u32, d as u32, hour, minute, second)
}

fn der_x509_time(unix_secs: u64) -> Vec<u8> {
    let (y, m, d, hh, mm, ss) = unix_to_utc(unix_secs);
    if (1950..=2049).contains(&y) {
        let s = format!("{:02}{:02}{:02}{:02}{:02}{:02}Z", y % 100, m, d, hh, mm, ss);
        der_tlv(0x17, s.as_bytes())
    } else {
        let s = format!("{y:04}{m:02}{d:02}{hh:02}{mm:02}{ss:02}Z");
        der_tlv(0x18, s.as_bytes())
    }
}

fn der_extension(oid_der: &[u8], critical: bool, value_der: &[u8]) -> Vec<u8> {
    let extn_val = der_tlv(0x04, value_der);
    if critical {
        let crit = [0x01u8, 0x01, 0xFF];
        der_sequence(&[oid_der, &crit, &extn_val])
    } else {
        der_sequence(&[oid_der, &extn_val])
    }
}

/// Generate an ephemeral self-signed Ed25519 X.509 v3 certificate valid for 365 days.
/// Always includes `localhost`, `127.0.0.1`, and `::1` in Subject Alternative Names alongside
/// any additional valid DNS names or IP literals supplied in `extra_sans`.
pub fn generate_self_signed_cert(
    extra_sans: &[String],
) -> Result<GeneratedSelfSignedCert, RemoteError> {
    let mut seed = [0u8; 32];
    getrandom::getrandom(&mut seed)
        .map_err(|e| RemoteError::internal(format!("CSPRNG failure generating TLS key: {e}")))?;
    let mut serial = [0u8; 16];
    getrandom::getrandom(&mut serial)
        .map_err(|e| RemoteError::internal(format!("CSPRNG failure generating cert serial: {e}")))?;
    serial[0] &= 0x7F;
    if serial.iter().all(|&b| b == 0) {
        serial[15] = 1;
    }

    let signing_key = SigningKey::from_bytes(&seed);
    let verifying_key = signing_key.verifying_key();

    // OID 1.3.101.112 (id-Ed25519) AlgorithmIdentifier (no NULL params per RFC 8410)
    const ED25519_ALG_ID: &[u8] = &[0x30, 0x05, 0x06, 0x03, 0x2B, 0x65, 0x70];
    // v3 = [0] EXPLICIT INTEGER 2
    const VERSION_V3: &[u8] = &[0xA0, 0x03, 0x02, 0x01, 0x02];
    let serial_der = der_positive_integer(&serial);

    // CN=rustcode-server
    const OID_CN: &[u8] = &[0x06, 0x03, 0x55, 0x04, 0x03];
    let cn_val = der_tlv(0x0C, b"rustcode-server");
    let atv = der_sequence(&[OID_CN, &cn_val]);
    let rdn = der_tlv(0x31, &atv);
    let name_der = der_sequence(&[&rdn]);

    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(1_700_000_000);
    let not_before = der_x509_time(now_secs.saturating_sub(300));
    let not_after = der_x509_time(now_secs.saturating_add(365 * 86_400));
    let validity = der_sequence(&[&not_before, &not_after]);

    let pubkey_bits = der_bit_string(verifying_key.as_bytes(), 0);
    let spki = der_sequence(&[ED25519_ALG_ID, &pubkey_bits]);

    // Extensions: BasicConstraints (CA:FALSE per RFC 5280 / rustls-webpki end-entity rules),
    // KeyUsage (digitalSignature), ExtKeyUsage (serverAuth), SubjectAltName.
    const OID_BASIC_CONSTRAINTS: &[u8] = &[0x06, 0x03, 0x55, 0x1D, 0x13];
    let bc_val = der_sequence(&[]); // CA:FALSE default
    let ext_bc = der_extension(OID_BASIC_CONSTRAINTS, true, &bc_val);

    const OID_KEY_USAGE: &[u8] = &[0x06, 0x03, 0x55, 0x1D, 0x0F];
    // bit 0 = digitalSignature (0x80), 7 unused trailing bits
    let ku_val = der_bit_string(&[0x80], 7);
    let ext_ku = der_extension(OID_KEY_USAGE, true, &ku_val);

    const OID_EXT_KEY_USAGE: &[u8] = &[0x06, 0x03, 0x55, 0x1D, 0x25];
    const OID_SERVER_AUTH: &[u8] = &[0x06, 0x08, 0x2B, 0x06, 0x01, 0x05, 0x05, 0x07, 0x03, 0x01];
    let eku_val = der_sequence(&[OID_SERVER_AUTH]);
    let ext_eku = der_extension(OID_EXT_KEY_USAGE, false, &eku_val);

    const OID_SAN: &[u8] = &[0x06, 0x03, 0x55, 0x1D, 0x11];
    let mut san_names: Vec<String> = vec![
        "localhost".to_string(),
        "127.0.0.1".to_string(),
        "::1".to_string(),
    ];
    for s in extra_sans {
        let trimmed = s.trim().trim_start_matches('[').trim_end_matches(']');
        if !trimmed.is_empty() && !san_names.iter().any(|x| x.eq_ignore_ascii_case(trimmed)) {
            san_names.push(trimmed.to_string());
        }
    }
    let mut san_body = Vec::new();
    for entry in &san_names {
        if let Ok(ip) = entry.parse::<IpAddr>() {
            match ip {
                IpAddr::V4(v4) => san_body.extend_from_slice(&der_tlv(0x87, &v4.octets())),
                IpAddr::V6(v6) => san_body.extend_from_slice(&der_tlv(0x87, &v6.octets())),
            }
        } else if entry.is_ascii()
            && entry
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'*'))
        {
            san_body.extend_from_slice(&der_tlv(0x82, entry.as_bytes()));
        }
    }
    let san_seq = der_tlv(0x30, &san_body);
    let ext_san = der_extension(OID_SAN, false, &san_seq);

    let exts_seq = der_sequence(&[&ext_bc, &ext_ku, &ext_eku, &ext_san]);
    let exts_tagged = der_tlv(0xA3, &exts_seq);

    let tbs = der_sequence(&[
        VERSION_V3,
        &serial_der,
        ED25519_ALG_ID,
        &name_der,
        &validity,
        &name_der,
        &spki,
        &exts_tagged,
    ]);

    let sig = signing_key.sign(&tbs);
    let sig_bits = der_bit_string(&sig.to_bytes(), 0);
    let cert_der = der_sequence(&[&tbs, ED25519_ALG_ID, &sig_bits]);

    // PKCS#8 v1 Ed25519 private key (RFC 8410 §7)
    let mut pkcs8_der = Vec::with_capacity(48);
    pkcs8_der.extend_from_slice(&[
        0x30, 0x2E, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2B, 0x65, 0x70, 0x04, 0x22, 0x04,
        0x20,
    ]);
    pkcs8_der.extend_from_slice(&seed);

    let sha256_fingerprint = sha256_hex(&cert_der);
    let cert_pem = encode_pem("CERTIFICATE", &cert_der);
    let key_pem = encode_pem("PRIVATE KEY", &pkcs8_der);

    Ok(GeneratedSelfSignedCert {
        cert_pem,
        key_pem,
        cert_der,
        sha256_fingerprint,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn csprng_tokens_have_256_bit_length_and_constant_time_compare() {
        let a = generate_connection_token().unwrap();
        let b = generate_connection_token().unwrap();
        assert_eq!(a.len(), 64);
        assert!(a.bytes().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, b);
        assert!(constant_time_token_eq(&a, &a));
        assert!(!constant_time_token_eq(&a, &b));
        assert!(!constant_time_token_eq(&a, &a[..63]));

        let b64 = generate_connection_token_base64url().unwrap();
        assert_eq!(b64.len(), 43);
        assert!(!b64.contains(['+', '/', '=']));
    }

    #[test]
    fn loopback_bind_addr_classification() {
        assert!(is_loopback_bind_addr("127.0.0.1:0"));
        assert!(is_loopback_bind_addr("127.0.0.5:8080"));
        assert!(is_loopback_bind_addr("[::1]:8443"));
        assert!(is_loopback_bind_addr("localhost:3000"));
        assert!(!is_loopback_bind_addr("0.0.0.0:8080"));
        assert!(!is_loopback_bind_addr("[::]:8080"));
        assert!(!is_loopback_bind_addr("192.168.1.10:8080"));
        assert!(!is_loopback_bind_addr("remote.example.com:8080"));
    }

    #[test]
    fn fingerprint_normalization_validates_hex_length() {
        let raw = "SHA256:AA:BB:CC:DD:00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99:AA:BB";
        let norm = normalize_sha256_fingerprint(raw).unwrap();
        assert_eq!(norm.len(), 64);
        assert!(norm.starts_with("aabbccdd"));
        assert!(normalize_sha256_fingerprint("too-short").is_err());
        assert!(normalize_sha256_fingerprint(&"z".repeat(64)).is_err());
    }

    #[tokio::test]
    async fn self_signed_ed25519_tls_handshake_with_ca_and_fingerprint_pin() {
        let generated = generate_self_signed_cert(&["dev.local".into()]).unwrap();
        let (acceptor, fp) = build_tls_acceptor(&TlsServerConfig::PemBytes {
            cert_pem: generated.cert_pem.clone(),
            key_pem: generated.key_pem.clone(),
        })
        .unwrap();
        assert_eq!(fp, generated.sha256_fingerprint);

        // 1. Verify using pinned SHA-256 fingerprint.
        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        let acc1 = acceptor.clone();
        let srv = tokio::spawn(async move {
            let mut tls = acc1.accept(server_io).await.unwrap();
            let mut buf = [0u8; 5];
            tls.read_exact(&mut buf).await.unwrap();
            tls.write_all(&buf).await.unwrap();
            tls.shutdown().await.unwrap();
        });
        let conn_pin = build_tls_connector(&TlsClientConfig {
            pinned_sha256: Some(fp.clone()),
            ..Default::default()
        })
        .unwrap();
        let mut cli = conn_pin
            .connect(resolve_server_name("127.0.0.1", None).unwrap(), client_io)
            .await
            .unwrap();
        cli.write_all(b"hello").await.unwrap();
        let mut reply = [0u8; 5];
        cli.read_exact(&mut reply).await.unwrap();
        assert_eq!(&reply, b"hello");
        srv.await.unwrap();

        // 2. Wrong fingerprint is rejected!
        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        let acc2 = acceptor.clone();
        tokio::spawn(async move {
            let _ = acc2.accept(server_io).await;
        });
        let conn_bad = build_tls_connector(&TlsClientConfig {
            pinned_sha256: Some("0".repeat(64)),
            ..Default::default()
        })
        .unwrap();
        assert!(conn_bad
            .connect(resolve_server_name("127.0.0.1", None).unwrap(), client_io)
            .await
            .is_err());

        // 3. Standard WebPKI verification using the self-signed cert as trusted CA PEM.
        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        let acc3 = acceptor;
        let srv3 = tokio::spawn(async move {
            let mut tls = acc3.accept(server_io).await.unwrap();
            let mut buf = [0u8; 2];
            tls.read_exact(&mut buf).await.unwrap();
            tls.write_all(&buf).await.unwrap();
        });
        let conn_ca = build_tls_connector(&TlsClientConfig {
            ca_cert_pem: Some(generated.cert_pem),
            ..Default::default()
        })
        .unwrap();
        let mut cli3 = conn_ca
            .connect(resolve_server_name("localhost", None).unwrap(), client_io)
            .await
            .unwrap();
        cli3.write_all(b"ok").await.unwrap();
        let mut reply3 = [0u8; 2];
        cli3.read_exact(&mut reply3).await.unwrap();
        assert_eq!(&reply3, b"ok");
        srv3.await.unwrap();
    }
}
