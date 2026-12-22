//! Signed, delta-capable auto-updater (Phase 12 M3 / hardened in M8.3).
//!
//! Feed layout (see `docs/release.md`): each channel publishes `manifest-<channel>.json` and a
//! detached Ed25519 signature `manifest-<channel>.json.sig` (base64 of the 64-byte signature
//! over the exact manifest bytes). Distinct channel feed URLs serve `stable` (`DEFAULT_FEED_URL`)
//! and `insiders` (`DEFAULT_INSIDERS_FEED_URL`).
//!
//! Supports:
//! - Full package archives (`.zip` / `.tar.gz`)
//! - Compressed (`RCDELTA1`) and uncompressed (`RCDELTA2`) single-blob binary deltas
//! - Per-file directory deltas (`RCFDLT1\0`) applied directly against the installed bundle with
//!   SHA-256 verification before and after patching
//! - Safe macOS `.app` bundle atomic self-update (stages into a sibling directory preserving
//!   symlinks & executable permissions, validates `Contents/MacOS` + `Contents/Info.plist`,
//!   swaps atomically on the same filesystem, rolls back cleanly on failure)
//! - Graceful Windows/cross-platform `.old` / `.staging` leftover cleanup on startup and rollback.

pub mod delta;

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Base64 Ed25519 public key embedded at build time; empty for builds without a release key.
const EMBEDDED_PUBLIC_KEY: &str = include_str!("../../../../resources/update-public-key.txt");

/// Interval between automatic checks in `update.mode = "default"`.
pub const AUTO_CHECK_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);

/// Default `stable` feed: assets attached to the latest stable GitHub release.
pub const DEFAULT_FEED_URL: &str =
    "https://github.com/revelino01/vscode-in-rust/releases/latest/download";

/// Default `insiders` feed: assets published under the rolling `insiders` prerelease tag.
pub const DEFAULT_INSIDERS_FEED_URL: &str =
    "https://github.com/revelino01/vscode-in-rust/releases/download/insiders";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateError {
    Network(String),
    Signature(String),
    Manifest(String),
    Integrity(String),
    Io(String),
    Unsupported(String),
}

impl std::fmt::Display for UpdateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Network(m) => write!(f, "network error: {m}"),
            Self::Signature(m) => write!(f, "signature verification failed: {m}"),
            Self::Manifest(m) => write!(f, "invalid update manifest: {m}"),
            Self::Integrity(m) => write!(f, "download integrity check failed: {m}"),
            Self::Io(m) => write!(f, "update I/O error: {m}"),
            Self::Unsupported(m) => write!(f, "{m}"),
        }
    }
}

impl std::error::Error for UpdateError {}

fn io_err(context: &str, err: std::io::Error) -> UpdateError {
    UpdateError::Io(format!("{context}: {err}"))
}

/// `update.mode` (VS Code semantics).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UpdateMode {
    /// Never check.
    None,
    /// Only when the user runs "Check for Updates".
    Manual,
    /// Check once at startup.
    Start,
    /// Check at startup and every [`AUTO_CHECK_INTERVAL`].
    #[default]
    Default,
}

impl UpdateMode {
    pub fn parse(value: &str) -> Self {
        match value.trim() {
            "none" => Self::None,
            "manual" => Self::Manual,
            "start" => Self::Start,
            _ => Self::Default,
        }
    }
}

/// `update.channel`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UpdateChannel {
    #[default]
    Stable,
    Insiders,
}

impl UpdateChannel {
    pub fn parse(value: &str) -> Self {
        if value.trim().eq_ignore_ascii_case("insiders") {
            Self::Insiders
        } else {
            Self::Stable
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stable => "stable",
            Self::Insiders => "insiders",
        }
    }

    /// Canonical default release feed base URL for this channel.
    pub fn default_feed_url(self) -> &'static str {
        match self {
            Self::Stable => DEFAULT_FEED_URL,
            Self::Insiders => DEFAULT_INSIDERS_FEED_URL,
        }
    }
}

/// A downloadable package or delta.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactRef {
    pub url: String,
    pub sha256: String,
    pub size: u64,
}

/// Per-platform entry of the manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlatformRelease {
    /// Full package archive (`.zip` on Windows, `.tar.gz` elsewhere).
    #[serde(flatten)]
    pub package: ArtifactRef,
    /// Deltas keyed by the version they upgrade from (supports `RCDELTA1` compressed,
    /// `RCDELTA2` uncompressed, and `RCFDLT1\0` per-file directory deltas).
    #[serde(default)]
    pub deltas: BTreeMap<String, ArtifactRef>,
}

/// Signed update manifest for one channel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateManifest {
    pub version: String,
    pub pub_date: String,
    #[serde(default)]
    pub notes: String,
    pub platforms: BTreeMap<String, PlatformRelease>,
}

/// Parse a base64 Ed25519 public key (32 bytes). Empty input means "no key".
pub fn parse_public_key(raw: &str) -> Result<Option<VerifyingKey>, UpdateError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let bytes = BASE64
        .decode(trimmed)
        .map_err(|e| UpdateError::Signature(format!("public key is not base64: {e}")))?;
    let arr: [u8; 32] = bytes.as_slice().try_into().map_err(|_| {
        UpdateError::Signature(format!("public key must be 32 bytes, got {}", bytes.len()))
    })?;
    VerifyingKey::from_bytes(&arr)
        .map(Some)
        .map_err(|e| UpdateError::Signature(format!("invalid public key: {e}")))
}

/// The release public key compiled into this build, if any.
pub fn embedded_public_key() -> Option<VerifyingKey> {
    parse_public_key(EMBEDDED_PUBLIC_KEY).ok().flatten()
}

/// Verify `signature_b64` over the exact `manifest_bytes`, then parse the manifest.
pub fn verify_manifest(
    manifest_bytes: &[u8],
    signature_b64: &str,
    key: &VerifyingKey,
) -> Result<UpdateManifest, UpdateError> {
    let sig_bytes = BASE64
        .decode(signature_b64.trim())
        .map_err(|e| UpdateError::Signature(format!("signature is not base64: {e}")))?;
    let signature = Signature::from_slice(&sig_bytes)
        .map_err(|e| UpdateError::Signature(format!("malformed signature: {e}")))?;
    key.verify(manifest_bytes, &signature).map_err(|_| {
        UpdateError::Signature("manifest signature does not match the release key".to_string())
    })?;
    serde_json::from_slice(manifest_bytes).map_err(|e| UpdateError::Manifest(e.to_string()))
}

/// Platform key for the running build (`win32-x64`, `linux-arm64`, `darwin-arm64`, ...).
pub fn current_platform_key() -> String {
    platform_key(std::env::consts::OS, std::env::consts::ARCH)
}

pub fn platform_key(os: &str, arch: &str) -> String {
    let os = match os {
        "windows" => "win32",
        "macos" => "darwin",
        other => other,
    };
    let arch = match arch {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        other => other,
    };
    format!("{os}-{arch}")
}

fn parse_semver(v: &str) -> Result<semver::Version, UpdateError> {
    semver::Version::parse(v.trim().trim_start_matches('v'))
        .map_err(|e| UpdateError::Manifest(format!("invalid version '{v}': {e}")))
}

/// `true` when `candidate` is a strictly newer semantic version than `current`.
pub fn is_newer_version(candidate: &str, current: &str) -> Result<bool, UpdateError> {
    Ok(parse_semver(candidate)? > parse_semver(current)?)
}

/// Validate that `candidate` is permitted for `channel` (rejects prerelease builds such as
/// `1.2.0-insider.1` on the `Stable` channel) and compare against `current`.
pub fn is_newer_version_for_channel(
    candidate: &str,
    current: &str,
    channel: UpdateChannel,
) -> Result<bool, UpdateError> {
    let cand = parse_semver(candidate)?;
    let curr = parse_semver(current)?;
    if channel == UpdateChannel::Stable && !cand.pre.is_empty() {
        return Err(UpdateError::Manifest(format!(
            "prerelease version '{candidate}' is not valid for the stable update channel"
        )));
    }
    Ok(cand > curr)
}

fn looks_like_directory_delta_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    let without_query = lower.split(['?', '#']).next().unwrap_or(&lower);
    without_query.ends_with(".dirdelta")
        || without_query.ends_with(".fdelta")
        || without_query.ends_with(".rcfdlt")
}

/// What to download for an update.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DownloadPlan {
    Full(ArtifactRef),
    /// Delta from the cached package (or installed bundle for per-file `RCFDLT1` deltas) of
    /// `from_version`; `package` describes the full fallback / expected archive.
    Delta {
        from_version: String,
        delta: ArtifactRef,
        package: ArtifactRef,
    },
}

/// Pick a delta when one exists for `current_version` and its package is cached (or the delta
/// URL names a per-file directory delta bundle), else the full package.
/// `None` when the manifest has no entry for `platform`.
pub fn select_download(
    manifest: &UpdateManifest,
    platform: &str,
    current_version: &str,
    has_cached_current_package: bool,
) -> Option<DownloadPlan> {
    let release = manifest.platforms.get(platform)?;
    if let Some(delta) = release.deltas.get(current_version) {
        if has_cached_current_package || looks_like_directory_delta_url(&delta.url) {
            return Some(DownloadPlan::Delta {
                from_version: current_version.to_string(),
                delta: delta.clone(),
                package: release.package.clone(),
            });
        }
    }
    Some(DownloadPlan::Full(release.package.clone()))
}

/// Verify size and SHA-256 of downloaded bytes.
pub fn verify_artifact(bytes: &[u8], artifact: &ArtifactRef) -> Result<(), UpdateError> {
    if bytes.len() as u64 != artifact.size {
        return Err(UpdateError::Integrity(format!(
            "expected {} bytes from {}, got {}",
            artifact.size,
            artifact.url,
            bytes.len()
        )));
    }
    let actual = delta::sha256_hex(bytes);
    if !actual.eq_ignore_ascii_case(artifact.sha256.trim()) {
        return Err(UpdateError::Integrity(format!(
            "SHA-256 mismatch for {}: expected {}, got {actual}",
            artifact.url, artifact.sha256
        )));
    }
    Ok(())
}

/// How RustCode was installed, which decides whether it may replace itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallKind {
    /// Archive / per-user / app-bundle install the user can write to.
    SelfManaged { install_root: PathBuf },
    /// Installed by a package manager or sandbox (deb/rpm, Flatpak, AppImage, winget/MSI per-machine).
    Managed { reason: String },
    /// The install root is not writable by this user.
    ReadOnly { install_root: PathBuf },
}

impl InstallKind {
    pub fn can_self_update(&self) -> bool {
        matches!(self, Self::SelfManaged { .. })
    }
}

/// Install root for an executable at `<root>/bin/rustcode[.exe]` or
/// `RustCode.app/Contents/MacOS/rustcode` (the root is then `RustCode.app`).
pub fn install_root_for_exe(exe: &Path) -> Option<PathBuf> {
    let dir = exe.parent()?;
    let dir_name = dir.file_name()?.to_string_lossy().to_string();
    if dir_name == "MacOS" {
        let contents = dir.parent()?;
        return contents.parent().map(Path::to_path_buf);
    }
    if dir_name.eq_ignore_ascii_case("bin") {
        return dir.parent().map(Path::to_path_buf);
    }
    None
}

/// Returns `true` when `dir` is shaped like a macOS `.app` bundle.
pub fn is_macos_app_bundle(dir: &Path) -> bool {
    dir.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("app"))
        || dir.join("Contents").join("MacOS").is_dir()
}

/// Validate that `bundle_dir` is a complete macOS `.app` bundle (preventing replacing a working
/// `.app` with an incomplete/broken half-bundle).
pub fn validate_macos_app_bundle(bundle_dir: &Path) -> Result<(), UpdateError> {
    let contents = bundle_dir.join("Contents");
    let macos_dir = contents.join("MacOS");
    if !contents.is_dir() || !macos_dir.is_dir() {
        return Err(UpdateError::Manifest(format!(
            "staged macOS app bundle '{}' is missing Contents/MacOS/",
            bundle_dir.display()
        )));
    }
    if !contents.join("Info.plist").is_file() {
        return Err(UpdateError::Manifest(format!(
            "staged macOS app bundle '{}' is missing Contents/Info.plist",
            bundle_dir.display()
        )));
    }
    let has_exec = std::fs::read_dir(&macos_dir)
        .map_err(|e| io_err("read staged Contents/MacOS", e))?
        .flatten()
        .any(|e| e.path().is_file());
    if !has_exec {
        return Err(UpdateError::Manifest(format!(
            "staged macOS app bundle '{}' has no executable in Contents/MacOS/",
            bundle_dir.display()
        )));
    }
    Ok(())
}

/// Classify the install from the executable path and environment (`FLATPAK_ID`, `APPIMAGE`).
pub fn detect_install_kind(exe: &Path, env: &dyn Fn(&str) -> Option<String>) -> InstallKind {
    if env("FLATPAK_ID").is_some() {
        return InstallKind::Managed {
            reason: "Flatpak installs are updated by Flatpak".to_string(),
        };
    }
    if env("APPIMAGE").is_some() {
        return InstallKind::Managed {
            reason: "AppImage builds are replaced by downloading a new AppImage".to_string(),
        };
    }
    let Some(root) = install_root_for_exe(exe) else {
        return InstallKind::Managed {
            reason: "not running from a packaged RustCode bundle".to_string(),
        };
    };
    let root_str = root.to_string_lossy().replace('\\', "/");
    if cfg!(target_os = "linux")
        && (root_str.starts_with("/usr/") || root_str.starts_with("/opt/"))
    {
        return InstallKind::Managed {
            reason: "installed by the system package manager (deb/rpm)".to_string(),
        };
    }
    // For macOS `.app` bundles, swapping the bundle requires write permission on its parent dir
    // (e.g. `/Applications` or `~/Applications`) as well as inside the bundle.
    let swap_writable = if is_macos_app_bundle(&root) {
        root.parent().is_some_and(is_writable_dir) && is_writable_dir(&root)
    } else {
        is_writable_dir(&root)
    };
    if swap_writable {
        InstallKind::SelfManaged { install_root: root }
    } else {
        InstallKind::ReadOnly { install_root: root }
    }
}

fn is_writable_dir(dir: &Path) -> bool {
    let probe = dir.join(format!(".rustcode-write-probe-{}", std::process::id()));
    match std::fs::write(&probe, b"") {
        Ok(()) => {
            let _ = std::fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

/// Fetches bytes over the network.
pub trait UpdateTransport: Send + Sync {
    fn fetch(&self, url: &str) -> Result<Vec<u8>, UpdateError>;
}

/// The app has no console of its own on Windows; keep helper tools from opening one.
fn hide_console_window(cmd: &mut std::process::Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    let _ = cmd;
}

/// `curl` subprocess transport.
#[derive(Debug, Default, Clone)]
pub struct CurlTransport;

impl UpdateTransport for CurlTransport {
    fn fetch(&self, url: &str) -> Result<Vec<u8>, UpdateError> {
        let mut curl = std::process::Command::new("curl");
        curl.args(["-fsSL", "--max-time", "600", "--retry", "2", url]);
        hide_console_window(&mut curl);
        let output = curl
            .output()
            .map_err(|e| UpdateError::Network(format!("failed to run curl: {e}")))?;
        if output.status.success() {
            Ok(output.stdout)
        } else {
            Err(UpdateError::Network(format!(
                "curl exited with {:?} for {url}: {}",
                output.status.code(),
                String::from_utf8_lossy(&output.stderr).trim()
            )))
        }
    }
}

/// Unpacks a package archive into a directory.
pub trait ArchiveExtractor: Send + Sync {
    fn extract(&self, archive: &Path, dest: &Path) -> Result<(), UpdateError>;
}

/// Uses the system `tar` (bsdtar on Windows 10+/macOS, GNU tar on Linux), which reads both the
/// `.zip` and `.tar.gz` packages.
#[derive(Debug, Default, Clone)]
pub struct TarExtractor;

impl ArchiveExtractor for TarExtractor {
    fn extract(&self, archive: &Path, dest: &Path) -> Result<(), UpdateError> {
        std::fs::create_dir_all(dest).map_err(|e| io_err("create extraction dir", e))?;
        let mut tar = std::process::Command::new("tar");
        tar.arg("-xf").arg(archive).arg("-C").arg(dest);
        hide_console_window(&mut tar);
        let status = tar
            .status()
            .map_err(|e| UpdateError::Io(format!("failed to run tar: {e}")))?;
        if status.success() {
            Ok(())
        } else {
            Err(UpdateError::Io(format!(
                "tar exited with {:?}",
                status.code()
            )))
        }
    }
}

/// Settings and identity of the running build.
#[derive(Debug, Clone)]
pub struct UpdateConfig {
    pub mode: UpdateMode,
    pub channel: UpdateChannel,
    pub feed_url: String,
    pub current_version: String,
    pub platform: String,
    pub public_key: Option<VerifyingKey>,
    /// `<user data>/updates`
    pub updates_dir: PathBuf,
    pub install_kind: InstallKind,
}

impl UpdateConfig {
    /// Fully qualified signed manifest URL for this config's feed and channel.
    pub fn manifest_url(&self) -> String {
        let base = if self.feed_url.trim().is_empty() {
            self.channel.default_feed_url()
        } else {
            self.feed_url.trim()
        };
        format!(
            "{}/manifest-{}.json",
            base.trim_end_matches('/'),
            self.channel.as_str()
        )
    }

    fn package_extension(&self) -> &'static str {
        if self.platform.starts_with("win32") {
            "zip"
        } else {
            "tar.gz"
        }
    }

    fn cached_package_path(&self, version: &str) -> PathBuf {
        self.updates_dir
            .join("cache")
            .join(format!("{version}.{}", self.package_extension()))
    }
}

/// Result of a check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateOutcome {
    UpToDate { latest: String },
    /// Newer version exists but this install cannot update itself (managed, read-only, or no key).
    AvailableNotifyOnly {
        version: String,
        notes: String,
        reason: String,
    },
    /// Downloaded, verified and staged; applied on restart.
    Ready(StagedUpdate),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedUpdate {
    pub version: String,
    pub notes: String,
    /// Extracted package root (contains `bin/`, `resources/`, `ext-host-js/`, or an `.app`).
    pub staged_root: PathBuf,
    pub used_delta: bool,
}

/// Fetch, verify and stage an update. Blocking; run it off the UI thread.
pub fn check_and_stage(
    config: &UpdateConfig,
    transport: &dyn UpdateTransport,
    extractor: &dyn ArchiveExtractor,
) -> Result<UpdateOutcome, UpdateError> {
    let manifest_url = config.manifest_url();
    let manifest_bytes = transport.fetch(&manifest_url)?;
    let signature = transport.fetch(&format!("{manifest_url}.sig"))?;
    let signature = String::from_utf8(signature)
        .map_err(|_| UpdateError::Signature("signature file is not UTF-8".to_string()))?;

    let Some(key) = config.public_key.as_ref() else {
        let manifest: UpdateManifest = serde_json::from_slice(&manifest_bytes)
            .map_err(|e| UpdateError::Manifest(e.to_string()))?;
        if !is_newer_version_for_channel(&manifest.version, &config.current_version, config.channel)?
        {
            return Ok(UpdateOutcome::UpToDate {
                latest: manifest.version,
            });
        }
        return Ok(UpdateOutcome::AvailableNotifyOnly {
            version: manifest.version,
            notes: manifest.notes,
            reason:
                "this build has no embedded update signing key, so it cannot install updates"
                    .to_string(),
        });
    };
    let manifest = verify_manifest(&manifest_bytes, &signature, key)?;
    if !is_newer_version_for_channel(&manifest.version, &config.current_version, config.channel)? {
        return Ok(UpdateOutcome::UpToDate {
            latest: manifest.version,
        });
    }
    let install_root = match &config.install_kind {
        InstallKind::SelfManaged { install_root } => install_root.clone(),
        InstallKind::Managed { reason } => {
            return Ok(UpdateOutcome::AvailableNotifyOnly {
                version: manifest.version.clone(),
                notes: manifest.notes.clone(),
                reason: reason.clone(),
            });
        }
        InstallKind::ReadOnly { install_root } => {
            return Ok(UpdateOutcome::AvailableNotifyOnly {
                version: manifest.version.clone(),
                notes: manifest.notes.clone(),
                reason: format!("{} is not writable by this user", install_root.display()),
            });
        }
    };

    let cached_current = config.cached_package_path(&config.current_version);
    let plan = select_download(
        &manifest,
        &config.platform,
        &config.current_version,
        cached_current.is_file(),
    )
    .ok_or_else(|| {
        UpdateError::Unsupported(format!(
            "release {} has no package for platform {}",
            manifest.version, config.platform
        ))
    })?;

    let version_dir = config.updates_dir.join(&manifest.version);
    if version_dir.exists() {
        let _ = std::fs::remove_dir_all(&version_dir);
    }
    std::fs::create_dir_all(&version_dir).map_err(|e| io_err("create staging dir", e))?;
    let extract_dir = version_dir.join("extracted");

    let mut direct_staged_root: Option<PathBuf> = None;
    let mut fetched_package: Option<(Vec<u8>, bool)> = None;

    match plan {
        DownloadPlan::Full(package) => {
            let bytes = transport.fetch(&package.url)?;
            verify_artifact(&bytes, &package)?;
            fetched_package = Some((bytes, false));
        }
        DownloadPlan::Delta {
            delta: delta_ref,
            package,
            ..
        } => {
            let delta_bytes = transport.fetch(&delta_ref.url)?;
            verify_artifact(&delta_bytes, &delta_ref)?;
            if delta::is_directory_delta(&delta_bytes) {
                let target_bundle_dir = if is_macos_app_bundle(&install_root) {
                    let app_name = install_root
                        .file_name()
                        .unwrap_or_else(|| std::ffi::OsStr::new("RustCode.app"));
                    extract_dir.join(app_name)
                } else {
                    extract_dir.clone()
                };
                match delta::apply_directory_delta(&install_root, &delta_bytes, &target_bundle_dir) {
                    Ok(_) => {
                        direct_staged_root = Some(find_package_root(&extract_dir)?);
                    }
                    Err(_) => {
                        // Local install modified or missing file: fall back to verified full package.
                        let _ = std::fs::remove_dir_all(&extract_dir);
                        let bytes = transport.fetch(&package.url)?;
                        verify_artifact(&bytes, &package)?;
                        fetched_package = Some((bytes, false));
                    }
                }
            } else if cached_current.is_file() {
                let source =
                    std::fs::read(&cached_current).map_err(|e| io_err("read cached package", e))?;
                match delta::apply_delta(&source, &delta_bytes) {
                    Ok(bytes) => {
                        verify_artifact(&bytes, &package)?;
                        fetched_package = Some((bytes, true));
                    }
                    Err(_) => {
                        let bytes = transport.fetch(&package.url)?;
                        verify_artifact(&bytes, &package)?;
                        fetched_package = Some((bytes, false));
                    }
                }
            } else {
                let bytes = transport.fetch(&package.url)?;
                verify_artifact(&bytes, &package)?;
                fetched_package = Some((bytes, false));
            }
        }
    }

    let (staged_root, used_delta) = if let Some(root) = direct_staged_root {
        (root, true)
    } else {
        let (package_bytes, used_delta) = fetched_package.expect("package bytes populated");
        let archive_path = version_dir.join(format!("package.{}", config.package_extension()));
        std::fs::write(&archive_path, &package_bytes).map_err(|e| io_err("write package", e))?;
        extractor.extract(&archive_path, &extract_dir)?;
        let staged_root = find_package_root(&extract_dir)?;

        // Keep the package so the next update can be a single-blob delta from it.
        let cache_path = config.cached_package_path(&manifest.version);
        if let Some(parent) = cache_path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| io_err("create package cache", e))?;
        }
        std::fs::write(&cache_path, &package_bytes).map_err(|e| io_err("cache package", e))?;
        (staged_root, used_delta)
    };

    if is_macos_app_bundle(&install_root) {
        validate_macos_app_bundle(&staged_root)?;
    }

    Ok(UpdateOutcome::Ready(StagedUpdate {
        version: manifest.version,
        notes: manifest.notes,
        staged_root,
        used_delta,
    }))
}

/// The extracted archive contains one top-level folder (`rustcode-<ver>-<os>-<arch>/` or
/// `RustCode.app/`); return it, or the extraction dir itself when files sit at the top.
pub fn find_package_root(extract_dir: &Path) -> Result<PathBuf, UpdateError> {
    let looks_like_root =
        |dir: &Path| dir.join("bin").is_dir() || dir.join("Contents").join("MacOS").is_dir();
    if looks_like_root(extract_dir) {
        return Ok(extract_dir.to_path_buf());
    }
    let entries =
        std::fs::read_dir(extract_dir).map_err(|e| io_err("read extracted package", e))?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() && looks_like_root(&path) {
            return Ok(path);
        }
    }
    Err(UpdateError::Manifest(
        "package archive does not contain a RustCode bundle (bin/ or Contents/MacOS/)".to_string(),
    ))
}

fn unique_sibling_path(install_root: &Path, suffix: &str) -> PathBuf {
    let file_name = install_root
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "rustcode".to_string());
    let base = install_root.with_file_name(format!("{file_name}.{suffix}"));
    if !base.exists() {
        return base;
    }
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    install_root.with_file_name(format!("{file_name}.{suffix}.{}.{ts}", std::process::id()))
}

/// Replace `install_root` with `staged_root` safely:
/// 1. For macOS `.app` bundles, validates `Contents/MacOS` and `Contents/Info.plist` first so a
///    running bundle is never replaced with a broken half-bundle.
/// 2. Prepares a same-filesystem sibling `<root>.staging` (preserving symlinks and permissions
///    when copying across mounts) BEFORE moving `install_root` aside.
/// 3. Renames `install_root` -> `<root>.old` (retrying up to `wait` while the old process closes
///    files on Windows; picking a timestamped `.old.*` suffix if a previous `.old` is still locked).
/// 4. Atomically renames `<root>.staging` -> `install_root`, rolling back `<root>.old` ->
///    `install_root` and cleaning `<root>.staging` on any failure.
pub fn apply_staged_update(
    staged_root: &Path,
    install_root: &Path,
    wait: Duration,
) -> Result<(), UpdateError> {
    if !staged_root.is_dir() {
        return Err(UpdateError::Io(format!(
            "staged update {} is missing",
            staged_root.display()
        )));
    }
    let resolved_stage = if is_macos_app_bundle(install_root) {
        let root = find_package_root(staged_root)?;
        validate_macos_app_bundle(&root)?;
        root
    } else {
        staged_root.to_path_buf()
    };

    // Best-effort cleanup of stale `.old`/`.staging` directories without failing if Windows
    // still holds a lock on an older leftover.
    let _ = cleanup_staging_artifacts(install_root, None);

    // Stage into a sibling directory on the same filesystem BEFORE touching the running install.
    let sibling_stage = unique_sibling_path(install_root, "staging");
    let staged_via_rename = std::fs::rename(&resolved_stage, &sibling_stage).is_ok();
    if !staged_via_rename {
        if let Err(err) = copy_dir_preserving_metadata(&resolved_stage, &sibling_stage) {
            let _ = std::fs::remove_dir_all(&sibling_stage);
            return Err(io_err("prepare sibling staging dir", err));
        }
    }

    let backup = unique_sibling_path(install_root, "old");
    let deadline = std::time::Instant::now() + wait;
    loop {
        match std::fs::rename(install_root, &backup) {
            Ok(()) => break,
            Err(_) if std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(250));
            }
            Err(err) => {
                // Restore moved stage if possible, otherwise remove copied sibling stage.
                if staged_via_rename {
                    let _ = std::fs::rename(&sibling_stage, &resolved_stage);
                } else {
                    let _ = std::fs::remove_dir_all(&sibling_stage);
                }
                return Err(io_err("move current install aside", err));
            }
        }
    }

    if let Err(err) = std::fs::rename(&sibling_stage, install_root) {
        let _ = std::fs::remove_dir_all(install_root);
        let rollback = std::fs::rename(&backup, install_root);
        if staged_via_rename {
            let _ = std::fs::rename(&sibling_stage, &resolved_stage);
        } else {
            let _ = std::fs::remove_dir_all(&sibling_stage);
        }
        rollback.map_err(|e| io_err("roll back install", e))?;
        return Err(io_err("install staged update", err));
    }

    // Best-effort removal of old install and source staging tree (deferred to next startup if locked).
    let _ = std::fs::remove_dir_all(&backup);
    if !staged_via_rename {
        let _ = std::fs::remove_dir_all(&resolved_stage);
    }
    Ok(())
}

/// Summary of leftover `.old` / `.staging` artifact cleanup.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StagingCleanupReport {
    pub removed: Vec<PathBuf>,
    /// Leftovers that could not be deleted yet (e.g. Windows file locks) and will be retried on
    /// the next startup.
    pub deferred: Vec<PathBuf>,
}

/// Clean up leftover `<install>.old*` and `<install>.staging*` directories beside `install_root`,
/// plus incomplete `.staging` / `.tmp` leftovers inside `updates_dir` if provided.
/// Never fails if a file is currently locked on Windows; locked items are reported in `deferred`.
pub fn cleanup_staging_artifacts(
    install_root: &Path,
    updates_dir: Option<&Path>,
) -> StagingCleanupReport {
    let mut report = StagingCleanupReport::default();
    if let (Some(parent), Some(base_name)) = (
        install_root.parent(),
        install_root.file_name().and_then(|n| n.to_str()),
    ) {
        let old_exact = format!("{base_name}.old");
        let old_prefix = format!("{base_name}.old.");
        let stage_exact = format!("{base_name}.staging");
        let stage_prefix = format!("{base_name}.staging.");

        if let Ok(entries) = std::fs::read_dir(parent) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path == install_root {
                    continue;
                }
                let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                let is_leftover = name == old_exact
                    || name.starts_with(&old_prefix)
                    || name == stage_exact
                    || name.starts_with(&stage_prefix);
                if !is_leftover {
                    continue;
                }
                if remove_path_best_effort(&path) {
                    report.removed.push(path);
                } else {
                    report.deferred.push(path);
                }
            }
        }
    }

    if let Some(udir) = updates_dir {
        if let Ok(entries) = std::fs::read_dir(udir) {
            for entry in entries.flatten() {
                let path = entry.path();
                let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                if name == "cache" {
                    continue;
                }
                if name.ends_with(".tmp")
                    || name.ends_with(".staging")
                    || name.ends_with(".old")
                    || name.starts_with(".staging")
                {
                    if remove_path_best_effort(&path) {
                        report.removed.push(path);
                    } else {
                        report.deferred.push(path);
                    }
                }
            }
        }
    }

    report.removed.sort();
    report.deferred.sort();
    report
}

fn remove_path_best_effort(path: &Path) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return true;
    };
    let res = if meta.file_type().is_dir() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    };
    res.is_ok()
}

fn copy_dir_preserving_metadata(from: &Path, to: &Path) -> std::io::Result<()> {
    let root_meta = std::fs::symlink_metadata(from)?;
    std::fs::create_dir_all(to)?;
    #[cfg(unix)]
    {
        let _ = std::fs::set_permissions(to, root_meta.permissions());
    }
    #[cfg(not(unix))]
    let _ = root_meta;

    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let src = entry.path();
        let dst = to.join(entry.file_name());
        let meta = std::fs::symlink_metadata(&src)?;
        let ftype = meta.file_type();
        if ftype.is_symlink() {
            let link_target = std::fs::read_link(&src)?;
            #[cfg(unix)]
            std::os::unix::fs::symlink(&link_target, &dst)?;
            #[cfg(windows)]
            {
                if std::fs::metadata(&src).is_ok_and(|m| m.is_dir()) {
                    std::os::windows::fs::symlink_dir(&link_target, &dst)?;
                } else {
                    std::os::windows::fs::symlink_file(&link_target, &dst)?;
                }
            }
        } else if ftype.is_dir() {
            copy_dir_preserving_metadata(&src, &dst)?;
        } else {
            std::fs::copy(&src, &dst)?;
            #[cfg(unix)]
            {
                std::fs::set_permissions(&dst, meta.permissions())?;
            }
        }
    }
    Ok(())
}

/// Environment variables that turn a launch of the *staged* binary into the apply step.
pub const ENV_APPLY_FROM: &str = "RUSTCODE_APPLY_UPDATE_FROM";
pub const ENV_APPLY_TO: &str = "RUSTCODE_APPLY_UPDATE_TO";

/// Path of the RustCode executable inside a bundle root.
pub fn executable_in_root(root: &Path) -> PathBuf {
    if root.join("Contents").join("MacOS").is_dir() {
        root.join("Contents").join("MacOS").join("rustcode")
    } else {
        root.join("bin")
            .join(format!("rustcode{}", std::env::consts::EXE_SUFFIX))
    }
}

/// Start the staged binary in apply mode; the caller then exits so its files can be replaced.
#[allow(clippy::zombie_processes)]
pub fn spawn_apply_helper(staged: &StagedUpdate, install_root: &Path) -> Result<(), UpdateError> {
    let helper = executable_in_root(&staged.staged_root);
    std::process::Command::new(&helper)
        .env(ENV_APPLY_FROM, &staged.staged_root)
        .env(ENV_APPLY_TO, install_root)
        .spawn()
        .map(|_| ())
        .map_err(|e| UpdateError::Io(format!("failed to start {}: {e}", helper.display())))
}

/// Entry point for apply mode (`main` calls this first). Returns `None` when the process was
/// not launched as an apply helper; otherwise applies the update, relaunches the installed
/// RustCode and returns the exit code.
#[allow(clippy::zombie_processes)]
pub fn run_apply_helper_if_requested() -> Option<i32> {
    let from = std::env::var_os(ENV_APPLY_FROM)?;
    let to = std::env::var_os(ENV_APPLY_TO)?;
    let to = PathBuf::from(to);
    let code = match apply_staged_update(Path::new(&from), &to, Duration::from_secs(60)) {
        Ok(()) => {
            let _ = std::process::Command::new(executable_in_root(&to))
                .env_remove(ENV_APPLY_FROM)
                .env_remove(ENV_APPLY_TO)
                .spawn();
            0
        }
        Err(err) => {
            let _ = cleanup_staging_artifacts(&to, None);
            eprintln!("RustCode update failed: {err}");
            1
        }
    };
    Some(code)
}

/// Clean up any leftover `.old`/`.staging` directories for the currently running executable
/// (intended to be called once at startup from `main.rs` / `runtime.rs`).
pub fn cleanup_current_install_leftovers(updates_dir: Option<&Path>) -> StagingCleanupReport {
    match std::env::current_exe()
        .ok()
        .and_then(|exe| install_root_for_exe(&exe))
    {
        Some(root) => cleanup_staging_artifacts(&root, updates_dir),
        None => updates_dir
            .map(|u| cleanup_staging_artifacts(Path::new(""), Some(u)))
            .unwrap_or_default(),
    }
}

/// Drives checks on a background thread for the runtime loop and keeps the staged update.
pub struct UpdateController {
    updates_dir: Option<PathBuf>,
    auto_checks_enabled: bool,
    last_check: Option<std::time::Instant>,
    in_flight: Option<InFlightCheck>,
    staged: Option<StagedUpdate>,
    latest_notes: Option<(String, String)>,
}

struct InFlightCheck {
    manual: bool,
    rx: std::sync::mpsc::Receiver<Result<UpdateOutcome, UpdateError>>,
}

/// A finished check, for the UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckResult {
    /// Started by `update.checkForUpdate` (report "up to date" and errors) rather than a timer.
    pub manual: bool,
    pub outcome: Result<UpdateOutcome, UpdateError>,
}

impl Default for UpdateController {
    fn default() -> Self {
        Self::new()
    }
}

impl UpdateController {
    /// Automatic checks are off in debug builds (tests, `cargo run`) and when
    /// `RUSTCODE_DISABLE_UPDATES` is set; manual checks always run.
    pub fn new() -> Self {
        Self {
            updates_dir: None,
            auto_checks_enabled: !cfg!(debug_assertions)
                && std::env::var_os("RUSTCODE_DISABLE_UPDATES").is_none(),
            last_check: None,
            in_flight: None,
            staged: None,
            latest_notes: None,
        }
    }

    pub fn with_auto_checks(mut self, enabled: bool) -> Self {
        self.auto_checks_enabled = enabled;
        self
    }

    /// `<user data>/updates`; without it updates cannot be staged.
    pub fn set_updates_dir(&mut self, dir: PathBuf) {
        self.updates_dir = Some(dir);
    }

    pub fn updates_dir(&self) -> Option<&Path> {
        self.updates_dir.as_deref()
    }

    pub fn is_checking(&self) -> bool {
        self.in_flight.is_some()
    }

    pub fn staged(&self) -> Option<&StagedUpdate> {
        self.staged.as_ref()
    }

    /// `(version, notes)` of the newest release seen by a check.
    pub fn latest_notes(&self) -> Option<&(String, String)> {
        self.latest_notes.as_ref()
    }

    /// Whether `mode` calls for an automatic check at `now`.
    pub fn wants_auto_check(&self, mode: UpdateMode, now: std::time::Instant) -> bool {
        if !self.auto_checks_enabled
            || self.in_flight.is_some()
            || self.staged.is_some()
            || self.updates_dir.is_none()
        {
            return false;
        }
        match mode {
            UpdateMode::None | UpdateMode::Manual => false,
            UpdateMode::Start => self.last_check.is_none(),
            UpdateMode::Default => self
                .last_check
                .is_none_or(|last| now.duration_since(last) >= AUTO_CHECK_INTERVAL),
        }
    }

    /// Next instant at which an automatic update check becomes due, or `None` when none is scheduled.
    pub fn next_auto_check_at(
        &self,
        mode: UpdateMode,
        now: std::time::Instant,
    ) -> Option<std::time::Instant> {
        if !self.auto_checks_enabled
            || self.in_flight.is_some()
            || self.staged.is_some()
            || self.updates_dir.is_none()
        {
            return None;
        }
        match mode {
            UpdateMode::None | UpdateMode::Manual => None,
            UpdateMode::Start => self.last_check.is_none().then_some(now),
            UpdateMode::Default => Some(match self.last_check {
                None => now,
                Some(last) => last + AUTO_CHECK_INTERVAL,
            }),
        }
    }

    /// Build the config for the running executable from settings values, selecting the
    /// channel-specific default feed (`DEFAULT_FEED_URL` vs `DEFAULT_INSIDERS_FEED_URL`)
    /// when `feed_url` is blank.
    pub fn config_for(
        &self,
        mode: UpdateMode,
        channel: UpdateChannel,
        feed_url: &str,
    ) -> Option<UpdateConfig> {
        let updates_dir = self.updates_dir.clone()?;
        let install_kind = match std::env::current_exe() {
            Ok(exe) => detect_install_kind(&exe, &|key| std::env::var(key).ok()),
            Err(err) => InstallKind::Managed {
                reason: format!("cannot locate the running executable: {err}"),
            },
        };
        Some(UpdateConfig {
            mode,
            channel,
            feed_url: if feed_url.trim().is_empty() {
                channel.default_feed_url().to_string()
            } else {
                feed_url.trim().to_string()
            },
            current_version: env!("CARGO_PKG_VERSION").to_string(),
            platform: current_platform_key(),
            public_key: embedded_public_key(),
            updates_dir,
            install_kind,
        })
    }

    /// Start a check on a background thread (no-op while one is running).
    pub fn start_check(
        &mut self,
        config: UpdateConfig,
        manual: bool,
        transport: std::sync::Arc<dyn UpdateTransport>,
        extractor: std::sync::Arc<dyn ArchiveExtractor>,
    ) {
        if self.in_flight.is_some() {
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(check_and_stage(
                &config,
                transport.as_ref(),
                extractor.as_ref(),
            ));
        });
        self.last_check = Some(std::time::Instant::now());
        self.in_flight = Some(InFlightCheck { manual, rx });
    }

    /// Collect a finished check, if any.
    pub fn poll(&mut self) -> Option<CheckResult> {
        let in_flight = self.in_flight.as_ref()?;
        let outcome = match in_flight.rx.try_recv() {
            Ok(outcome) => outcome,
            Err(std::sync::mpsc::TryRecvError::Empty) => return None,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => Err(UpdateError::Io(
                "update check thread stopped unexpectedly".to_string(),
            )),
        };
        let manual = in_flight.manual;
        self.in_flight = None;
        match &outcome {
            Ok(UpdateOutcome::Ready(staged)) => {
                self.latest_notes = Some((staged.version.clone(), staged.notes.clone()));
                self.staged = Some(staged.clone());
            }
            Ok(UpdateOutcome::AvailableNotifyOnly { version, notes, .. }) => {
                self.latest_notes = Some((version.clone(), notes.clone()));
            }
            Ok(UpdateOutcome::UpToDate { .. }) | Err(_) => {}
        }
        Some(CheckResult { manual, outcome })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};
    use std::collections::HashMap;
    use std::sync::Mutex;
    use tempfile::tempdir;

    fn signing_key() -> SigningKey {
        SigningKey::from_bytes(&[7u8; 32])
    }

    fn sign(bytes: &[u8]) -> String {
        BASE64.encode(signing_key().sign(bytes).to_bytes())
    }

    struct FakeTransport {
        files: Mutex<HashMap<String, Vec<u8>>>,
        fetched: Mutex<Vec<String>>,
    }

    impl FakeTransport {
        fn new() -> Self {
            Self {
                files: Mutex::new(HashMap::new()),
                fetched: Mutex::new(Vec::new()),
            }
        }

        fn put(&self, url: &str, bytes: Vec<u8>) {
            self.files.lock().unwrap().insert(url.to_string(), bytes);
        }
    }

    impl UpdateTransport for FakeTransport {
        fn fetch(&self, url: &str) -> Result<Vec<u8>, UpdateError> {
            self.fetched.lock().unwrap().push(url.to_string());
            self.files
                .lock()
                .unwrap()
                .get(url)
                .cloned()
                .ok_or_else(|| UpdateError::Network(format!("404 {url}")))
        }
    }

    struct FakeExtractor;

    impl ArchiveExtractor for FakeExtractor {
        fn extract(&self, archive: &Path, dest: &Path) -> Result<(), UpdateError> {
            let bytes = std::fs::read(archive).map_err(|e| io_err("read", e))?;
            let bin = dest.join("pkg").join("bin");
            std::fs::create_dir_all(&bin).map_err(|e| io_err("mkdir", e))?;
            std::fs::write(bin.join("rustcode.bin"), bytes).map_err(|e| io_err("write", e))
        }
    }

    fn manifest_with(
        version: &str,
        package: &[u8],
        deltas: BTreeMap<String, ArtifactRef>,
    ) -> UpdateManifest {
        let mut platforms = BTreeMap::new();
        platforms.insert(
            "linux-x64".to_string(),
            PlatformRelease {
                package: ArtifactRef {
                    url: format!("https://feed.test/rustcode-{version}.tar.gz"),
                    sha256: delta::sha256_hex(package),
                    size: package.len() as u64,
                },
                deltas,
            },
        );
        UpdateManifest {
            version: version.to_string(),
            pub_date: "2026-12-02".to_string(),
            notes: "notes".to_string(),
            platforms,
        }
    }

    fn config(updates_dir: PathBuf, install_kind: InstallKind) -> UpdateConfig {
        UpdateConfig {
            mode: UpdateMode::Default,
            channel: UpdateChannel::Stable,
            feed_url: "https://feed.test".to_string(),
            current_version: "1.0.0".to_string(),
            platform: "linux-x64".to_string(),
            public_key: Some(signing_key().verifying_key()),
            updates_dir,
            install_kind,
        }
    }

    #[test]
    fn insiders_and_stable_use_distinct_feeds_and_channel_version_validation() {
        assert_ne!(
            UpdateChannel::Stable.default_feed_url(),
            UpdateChannel::Insiders.default_feed_url()
        );
        let tmp = tempdir().unwrap();
        let mut ctrl = UpdateController::new();
        ctrl.set_updates_dir(tmp.path().to_path_buf());
        let stable_cfg = ctrl
            .config_for(UpdateMode::Default, UpdateChannel::Stable, "")
            .unwrap();
        let insiders_cfg = ctrl
            .config_for(UpdateMode::Default, UpdateChannel::Insiders, "")
            .unwrap();
        assert!(stable_cfg.manifest_url().ends_with("/manifest-stable.json"));
        assert!(insiders_cfg
            .manifest_url()
            .contains("/releases/download/insiders/manifest-insiders.json"));

        // Stable rejects prerelease manifests; Insiders accepts them.
        assert!(is_newer_version_for_channel(
            "1.1.0-insider.1",
            "1.0.0",
            UpdateChannel::Stable
        )
        .is_err());
        assert!(is_newer_version_for_channel(
            "1.1.0-insider.1",
            "1.0.0",
            UpdateChannel::Insiders
        )
        .unwrap());
    }

    #[test]
    fn macos_app_bundle_atomic_swap_validation_and_staging_cleanup() {
        let tmp = tempdir().unwrap();
        let apps = tmp.path().join("Applications");
        let app = apps.join("RustCode.app");
        std::fs::create_dir_all(app.join("Contents/MacOS")).unwrap();
        std::fs::write(app.join("Contents/Info.plist"), "<plist>1.0.0</plist>").unwrap();
        std::fs::write(app.join("Contents/MacOS/rustcode"), b"old-bin").unwrap();

        // Incomplete staged .app bundle (missing Info.plist) is rejected WITHOUT touching running .app.
        let bad_stage = tmp.path().join("bad/RustCode.app");
        std::fs::create_dir_all(bad_stage.join("Contents/MacOS")).unwrap();
        std::fs::write(bad_stage.join("Contents/MacOS/rustcode"), b"broken").unwrap();
        assert!(apply_staged_update(&bad_stage, &app, Duration::from_secs(1)).is_err());
        assert_eq!(
            std::fs::read(app.join("Contents/MacOS/rustcode")).unwrap(),
            b"old-bin"
        );

        // Valid staged .app bundle swaps cleanly and leaves zero leftover .old/.staging dirs.
        let good_stage = tmp.path().join("good/RustCode.app");
        std::fs::create_dir_all(good_stage.join("Contents/MacOS")).unwrap();
        std::fs::write(good_stage.join("Contents/Info.plist"), "<plist>2.0.0</plist>").unwrap();
        std::fs::write(good_stage.join("Contents/MacOS/rustcode"), b"new-bin").unwrap();
        // Pre-seed stale `.old` and `.staging.123` artifacts to verify Windows/macOS cleanup.
        let stale_old = apps.join("RustCode.app.old");
        let stale_stage = apps.join("RustCode.app.staging.9999");
        std::fs::create_dir_all(&stale_old).unwrap();
        std::fs::create_dir_all(&stale_stage).unwrap();

        apply_staged_update(&good_stage, &app, Duration::from_secs(1)).unwrap();
        assert_eq!(
            std::fs::read(app.join("Contents/MacOS/rustcode")).unwrap(),
            b"new-bin"
        );
        assert_eq!(
            std::fs::read_to_string(app.join("Contents/Info.plist")).unwrap(),
            "<plist>2.0.0</plist>"
        );
        assert!(!stale_old.exists());
        assert!(!stale_stage.exists());

        // Cleanup helper also removes `.staging`/`.tmp` inside updates_dir while preserving `cache/`.
        let updates_dir = tmp.path().join("updates");
        std::fs::create_dir_all(updates_dir.join("cache")).unwrap();
        std::fs::write(updates_dir.join("cache/2.0.0.zip"), b"keep").unwrap();
        std::fs::create_dir_all(updates_dir.join("2.0.1.staging")).unwrap();
        std::fs::write(updates_dir.join("partial.tmp"), b"drop").unwrap();
        let report = cleanup_staging_artifacts(&app, Some(&updates_dir));
        assert_eq!(report.removed.len(), 2);
        assert!(report.deferred.is_empty());
        assert!(updates_dir.join("cache/2.0.0.zip").is_file());
    }

    #[test]
    fn check_and_stage_applies_per_file_directory_delta_without_cached_archive() {
        let tmp = tempdir().unwrap();
        let updates = tmp.path().join("updates");
        let install = tmp.path().join("install");
        let next_tree = tmp.path().join("next_tree");
        std::fs::create_dir_all(install.join("bin")).unwrap();
        std::fs::create_dir_all(next_tree.join("bin")).unwrap();
        std::fs::write(install.join("bin/rustcode"), b"v1.0.0-binary-".repeat(256)).unwrap();
        let mut new_bin = b"v1.0.0-binary-".repeat(256);
        new_bin.extend_from_slice(b"PATCHED-1.1.0");
        std::fs::write(next_tree.join("bin/rustcode"), &new_bin).unwrap();

        let dir_delta =
            delta::make_directory_delta(&install, &next_tree, delta::DeltaCompression::None)
                .unwrap();
        let mut deltas = BTreeMap::new();
        deltas.insert(
            "1.0.0".to_string(),
            ArtifactRef {
                url: "https://feed.test/1.0.0-1.1.0.dirdelta".to_string(),
                sha256: delta::sha256_hex(&dir_delta),
                size: dir_delta.len() as u64,
            },
        );
        let manifest = manifest_with("1.1.0", b"unused-full-fallback", deltas);
        let manifest_bytes = serde_json::to_vec(&manifest).unwrap();
        let transport = FakeTransport::new();
        transport.put("https://feed.test/manifest-stable.json", manifest_bytes.clone());
        transport.put(
            "https://feed.test/manifest-stable.json.sig",
            sign(&manifest_bytes).into_bytes(),
        );
        transport.put("https://feed.test/1.0.0-1.1.0.dirdelta", dir_delta);

        let cfg = config(updates, InstallKind::SelfManaged { install_root: install });
        let UpdateOutcome::Ready(staged) =
            check_and_stage(&cfg, &transport, &FakeExtractor).unwrap()
        else {
            panic!("expected Ready");
        };
        assert!(staged.used_delta);
        assert_eq!(std::fs::read(staged.staged_root.join("bin/rustcode")).unwrap(), new_bin);
    }

    #[test]
    fn manifest_signature_valid_tampered_and_wrong_key() {
        let manifest = manifest_with("1.1.0", b"pkg", BTreeMap::new());
        let bytes = serde_json::to_vec(&manifest).unwrap();
        let sig = sign(&bytes);
        let key = signing_key().verifying_key();
        assert_eq!(verify_manifest(&bytes, &sig, &key).unwrap(), manifest);

        let mut tampered = bytes.clone();
        let last = tampered.len() - 2;
        tampered[last] ^= 0x01;
        assert!(matches!(
            verify_manifest(&tampered, &sig, &key),
            Err(UpdateError::Signature(_))
        ));

        let other_key = SigningKey::from_bytes(&[9u8; 32]).verifying_key();
        assert!(matches!(
            verify_manifest(&bytes, &sig, &other_key),
            Err(UpdateError::Signature(_))
        ));

        let encoded_key = BASE64.encode(key.to_bytes());
        assert_eq!(parse_public_key(&encoded_key).unwrap(), Some(key));
        assert_eq!(parse_public_key("  \n").unwrap(), None);
        assert!(parse_public_key("AAAA").is_err());
    }

    #[test]
    fn versions_platform_keys_and_selection() {
        assert!(is_newer_version("1.1.0", "1.0.0").unwrap());
        assert!(is_newer_version("v1.0.1", "1.0.0").unwrap());
        assert!(!is_newer_version("1.0.0", "1.0.0").unwrap());
        assert!(!is_newer_version("1.0.0-beta.1", "1.0.0").unwrap());
        assert!(is_newer_version("not-a-version", "1.0.0").is_err());

        assert_eq!(platform_key("windows", "x86_64"), "win32-x64");
        assert_eq!(platform_key("macos", "aarch64"), "darwin-arm64");
        assert_eq!(platform_key("linux", "x86_64"), "linux-x64");

        let mut deltas = BTreeMap::new();
        deltas.insert(
            "1.0.0".to_string(),
            ArtifactRef {
                url: "https://feed.test/delta".to_string(),
                sha256: "00".to_string(),
                size: 1,
            },
        );
        let manifest = manifest_with("1.1.0", b"pkg", deltas);
        assert!(matches!(
            select_download(&manifest, "linux-x64", "1.0.0", true),
            Some(DownloadPlan::Delta { .. })
        ));
        assert!(matches!(
            select_download(&manifest, "linux-x64", "1.0.0", false),
            Some(DownloadPlan::Full(_))
        ));
        assert!(matches!(
            select_download(&manifest, "linux-x64", "0.9.0", true),
            Some(DownloadPlan::Full(_))
        ));
        assert_eq!(
            select_download(&manifest, "darwin-arm64", "1.0.0", true),
            None
        );
    }

    #[test]
    fn install_kind_detection() {
        let no_env = |_: &str| None;
        let tmp = tempdir().unwrap();
        let root = tmp.path().to_path_buf();
        let exe = root.join("bin").join("rustcode");
        assert_eq!(
            detect_install_kind(&exe, &no_env),
            InstallKind::SelfManaged {
                install_root: root.clone()
            }
        );
        let flatpak = |k: &str| (k == "FLATPAK_ID").then(|| "dev.rustcode.RustCode".to_string());
        assert!(!detect_install_kind(&exe, &flatpak).can_self_update());
        let appimage = |k: &str| (k == "APPIMAGE").then(|| "/tmp/RustCode.AppImage".to_string());
        assert!(!detect_install_kind(&exe, &appimage).can_self_update());
        assert!(!detect_install_kind(Path::new("/somewhere/rustcode"), &no_env).can_self_update());
        assert_eq!(
            install_root_for_exe(Path::new(
                "/Applications/RustCode.app/Contents/MacOS/rustcode"
            )),
            Some(PathBuf::from("/Applications/RustCode.app"))
        );
    }

    #[test]
    fn full_then_delta_update_staging_and_tamper_rejection() {
        let tmp = tempdir().unwrap();
        let updates = tmp.path().to_path_buf();
        let install = updates.join("install");
        let kind = InstallKind::SelfManaged {
            install_root: install,
        };
        let cfg = config(updates.clone(), kind);

        let pkg_110 = b"rustcode 1.1.0 package bytes".repeat(64);
        let manifest = manifest_with("1.1.0", &pkg_110, BTreeMap::new());
        let manifest_bytes = serde_json::to_vec(&manifest).unwrap();
        let transport = FakeTransport::new();
        transport.put("https://feed.test/manifest-stable.json", manifest_bytes.clone());
        transport.put(
            "https://feed.test/manifest-stable.json.sig",
            sign(&manifest_bytes).into_bytes(),
        );
        transport.put("https://feed.test/rustcode-1.1.0.tar.gz", pkg_110.clone());
        let staged = match check_and_stage(&cfg, &transport, &FakeExtractor).unwrap() {
            UpdateOutcome::Ready(staged) => staged,
            other => panic!("expected a staged update, got {other:?}"),
        };
        assert!(!staged.used_delta);
        assert_eq!(
            std::fs::read(staged.staged_root.join("bin").join("rustcode.bin")).unwrap(),
            pkg_110
        );

        let cfg_110 = UpdateConfig {
            current_version: "1.1.0".to_string(),
            ..cfg.clone()
        };
        let mut pkg_120 = pkg_110.clone();
        pkg_120.extend_from_slice(b" + 1.2.0 changes");
        // Verify uncompressed RCDELTA2 works through check_and_stage too.
        let delta_bytes = delta::make_uncompressed_delta(&pkg_110, &pkg_120);
        let mut deltas = BTreeMap::new();
        deltas.insert(
            "1.1.0".to_string(),
            ArtifactRef {
                url: "https://feed.test/1.1.0-1.2.0.delta".to_string(),
                sha256: delta::sha256_hex(&delta_bytes),
                size: delta_bytes.len() as u64,
            },
        );
        let manifest = manifest_with("1.2.0", &pkg_120, deltas);
        let manifest_bytes = serde_json::to_vec(&manifest).unwrap();
        let transport = FakeTransport::new();
        transport.put("https://feed.test/manifest-stable.json", manifest_bytes.clone());
        transport.put(
            "https://feed.test/manifest-stable.json.sig",
            sign(&manifest_bytes).into_bytes(),
        );
        transport.put("https://feed.test/1.1.0-1.2.0.delta", delta_bytes);
        let staged = match check_and_stage(&cfg_110, &transport, &FakeExtractor).unwrap() {
            UpdateOutcome::Ready(staged) => staged,
            other => panic!("expected a staged update, got {other:?}"),
        };
        assert!(staged.used_delta);
        assert!(!transport
            .fetched
            .lock()
            .unwrap()
            .iter()
            .any(|u| u.ends_with("rustcode-1.2.0.tar.gz")));

        let manifest = manifest_with("1.3.0", b"good", BTreeMap::new());
        let manifest_bytes = serde_json::to_vec(&manifest).unwrap();
        let transport = FakeTransport::new();
        transport.put("https://feed.test/manifest-stable.json", manifest_bytes.clone());
        transport.put(
            "https://feed.test/manifest-stable.json.sig",
            sign(&manifest_bytes).into_bytes(),
        );
        transport.put("https://feed.test/rustcode-1.3.0.tar.gz", b"evil".to_vec());
        assert!(matches!(
            check_and_stage(&cfg, &transport, &FakeExtractor),
            Err(UpdateError::Integrity(_))
        ));
        transport.put(
            "https://feed.test/manifest-stable.json.sig",
            sign(b"other").into_bytes(),
        );
        assert!(matches!(
            check_and_stage(&cfg, &transport, &FakeExtractor),
            Err(UpdateError::Signature(_))
        ));

        let managed = UpdateConfig {
            install_kind: InstallKind::Managed {
                reason: "deb".to_string(),
            },
            ..cfg.clone()
        };
        transport.put(
            "https://feed.test/manifest-stable.json.sig",
            sign(&manifest_bytes).into_bytes(),
        );
        assert!(matches!(
            check_and_stage(&managed, &transport, &FakeExtractor).unwrap(),
            UpdateOutcome::AvailableNotifyOnly { .. }
        ));
        let keyless = UpdateConfig {
            public_key: None,
            ..cfg.clone()
        };
        assert!(matches!(
            check_and_stage(&keyless, &transport, &FakeExtractor).unwrap(),
            UpdateOutcome::AvailableNotifyOnly { .. }
        ));
        let current = UpdateConfig {
            current_version: "1.3.0".to_string(),
            ..cfg
        };
        assert!(matches!(
            check_and_stage(&current, &transport, &FakeExtractor).unwrap(),
            UpdateOutcome::UpToDate { .. }
        ));
    }

    #[test]
    fn controller_schedules_and_collects_background_checks() {
        let tmp = tempdir().unwrap();
        let updates = tmp.path().to_path_buf();
        let mut controller = UpdateController::new().with_auto_checks(true);
        let now = std::time::Instant::now();
        assert!(!controller.wants_auto_check(UpdateMode::Default, now));
        controller.set_updates_dir(updates.clone());
        assert!(controller.wants_auto_check(UpdateMode::Default, now));
        assert!(controller.wants_auto_check(UpdateMode::Start, now));
        assert!(!controller.wants_auto_check(UpdateMode::Manual, now));
        assert!(!controller.wants_auto_check(UpdateMode::None, now));

        let manifest = manifest_with("9.9.9", b"pkg", BTreeMap::new());
        let bytes = serde_json::to_vec(&manifest).unwrap();
        let transport = FakeTransport::new();
        transport.put("https://feed.test/manifest-stable.json", bytes.clone());
        transport.put(
            "https://feed.test/manifest-stable.json.sig",
            sign(&bytes).into_bytes(),
        );
        let cfg = config(
            updates,
            InstallKind::Managed {
                reason: "test".to_string(),
            },
        );
        controller.start_check(
            cfg,
            true,
            std::sync::Arc::new(transport),
            std::sync::Arc::new(FakeExtractor),
        );
        assert!(controller.is_checking());
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let result = loop {
            if let Some(result) = controller.poll() {
                break result;
            }
            assert!(std::time::Instant::now() < deadline, "check did not finish");
            std::thread::sleep(Duration::from_millis(10));
        };
        assert!(result.manual);
        assert!(matches!(
            result.outcome,
            Ok(UpdateOutcome::AvailableNotifyOnly { .. })
        ));
        assert_eq!(
            controller.latest_notes().map(|(v, _)| v.as_str()),
            Some("9.9.9")
        );
        assert!(!controller.is_checking());
        assert!(!controller.wants_auto_check(UpdateMode::Start, std::time::Instant::now()));
        assert!(!controller.wants_auto_check(UpdateMode::Default, std::time::Instant::now()));
    }

    #[test]
    fn apply_swaps_install_and_rolls_back_on_missing_stage() {
        let tmp = tempdir().unwrap();
        let base = tmp.path().to_path_buf();
        let install = base.join("RustCode");
        std::fs::create_dir_all(install.join("bin")).unwrap();
        std::fs::write(install.join("bin").join("version.txt"), "1.0.0").unwrap();
        let staged = base.join("staged");
        std::fs::create_dir_all(staged.join("bin")).unwrap();
        std::fs::write(staged.join("bin").join("version.txt"), "1.1.0").unwrap();

        apply_staged_update(&staged, &install, Duration::from_secs(1)).unwrap();
        assert_eq!(
            std::fs::read_to_string(install.join("bin").join("version.txt")).unwrap(),
            "1.1.0"
        );
        assert!(!base.join("RustCode.old").exists());

        assert!(apply_staged_update(&base.join("missing"), &install, Duration::from_secs(1)).is_err());
        assert_eq!(
            std::fs::read_to_string(install.join("bin").join("version.txt")).unwrap(),
            "1.1.0"
        );
        assert_eq!(find_package_root(&base).unwrap(), install);
        assert_eq!(find_package_root(&install).unwrap(), install);
        assert!(find_package_root(&install.join("bin")).is_err());
    }
}
