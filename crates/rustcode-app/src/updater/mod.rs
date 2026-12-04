//! Signed, delta-capable auto-updater (Phase 12 M3).
//!
//! Feed layout (see `docs/release.md`): each channel publishes `manifest-<channel>.json` and a
//! detached Ed25519 signature `manifest-<channel>.json.sig` (base64 of the 64-byte signature
//! over the exact manifest bytes). The manifest lists, per platform key (`win32-x64`,
//! `linux-x64`, `darwin-arm64`, ...), the full package archive (the `scripts/package.*` bundle)
//! and optional deltas keyed by the version they apply to.
//!
//! Flow: fetch + verify the manifest against the public key compiled in from
//! `resources/update-public-key.txt`, compare versions, then (only for self-updatable installs)
//! download the delta when the current version's package is cached, otherwise the full package,
//! verify size and SHA-256, extract into `<user data>/updates/<version>/`, and apply on restart by
//! swapping the install root with rollback. Builds without an embedded key, package-manager
//! installs (deb/rpm, Flatpak, AppImage) and read-only installs only notify.
//!
//! Network, archive extraction and process launching sit behind [`UpdateTransport`] and
//! [`ArchiveExtractor`] so the logic is tested without I/O beyond temp dirs.

pub mod delta;

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Base64 Ed25519 public key embedded at build time; empty for builds without a release key.
const EMBEDDED_PUBLIC_KEY: &str = include_str!("../../../../resources/update-public-key.txt");

/// Interval between automatic checks in `update.mode = "default"`.
pub const AUTO_CHECK_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);

/// Default feed: assets attached to the latest GitHub release.
pub const DEFAULT_FEED_URL: &str =
    "https://github.com/revelino01/vscode-in-rust/releases/latest/download";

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
    /// Deltas keyed by the version they upgrade from.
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
    let arr: [u8; 32] = bytes
        .as_slice()
        .try_into()
        .map_err(|_| UpdateError::Signature(format!("public key must be 32 bytes, got {}", bytes.len())))?;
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
    key.verify(manifest_bytes, &signature)
        .map_err(|_| UpdateError::Signature("manifest signature does not match the release key".to_string()))?;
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

/// `true` when `candidate` is a strictly newer semantic version than `current`.
pub fn is_newer_version(candidate: &str, current: &str) -> Result<bool, UpdateError> {
    let parse = |v: &str| {
        semver::Version::parse(v.trim().trim_start_matches('v'))
            .map_err(|e| UpdateError::Manifest(format!("invalid version '{v}': {e}")))
    };
    Ok(parse(candidate)? > parse(current)?)
}

/// What to download for an update.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DownloadPlan {
    Full(ArtifactRef),
    /// Delta from the cached package of `from_version`; `package` describes the result.
    Delta {
        from_version: String,
        delta: ArtifactRef,
        package: ArtifactRef,
    },
}

/// Pick a delta when one exists for `current_version` and its package is cached, else the full
/// package. `None` when the manifest has no entry for `platform`.
pub fn select_download(
    manifest: &UpdateManifest,
    platform: &str,
    current_version: &str,
    has_cached_current_package: bool,
) -> Option<DownloadPlan> {
    let release = manifest.platforms.get(platform)?;
    if has_cached_current_package {
        if let Some(delta) = release.deltas.get(current_version) {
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

/// Classify the install from the executable path and environment (`FLATPAK_ID`, `APPIMAGE`).
pub fn detect_install_kind(
    exe: &Path,
    env: &dyn Fn(&str) -> Option<String>,
) -> InstallKind {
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
    if cfg!(target_os = "linux") && (root_str.starts_with("/usr/") || root_str.starts_with("/opt/")) {
        return InstallKind::Managed {
            reason: "installed by the system package manager (deb/rpm)".to_string(),
        };
    }
    if is_writable_dir(&root) {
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

/// `curl` subprocess transport, matching the marketplace client (no HTTP crate dependency).
#[derive(Debug, Default, Clone)]
pub struct CurlTransport;

impl UpdateTransport for CurlTransport {
    fn fetch(&self, url: &str) -> Result<Vec<u8>, UpdateError> {
        let output = std::process::Command::new("curl")
            .args(["-fsSL", "--max-time", "600", "--retry", "2", url])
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
        let status = std::process::Command::new("tar")
            .arg("-xf")
            .arg(archive)
            .arg("-C")
            .arg(dest)
            .status()
            .map_err(|e| UpdateError::Io(format!("failed to run tar: {e}")))?;
        if status.success() {
            Ok(())
        } else {
            Err(UpdateError::Io(format!("tar exited with {:?}", status.code())))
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
    fn manifest_url(&self) -> String {
        format!(
            "{}/manifest-{}.json",
            self.feed_url.trim_end_matches('/'),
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
    AvailableNotifyOnly { version: String, notes: String, reason: String },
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
        // Without a release key nothing can be trusted enough to install; parse only to tell the
        // user a newer version exists.
        let manifest: UpdateManifest = serde_json::from_slice(&manifest_bytes)
            .map_err(|e| UpdateError::Manifest(e.to_string()))?;
        if !is_newer_version(&manifest.version, &config.current_version)? {
            return Ok(UpdateOutcome::UpToDate { latest: manifest.version });
        }
        return Ok(UpdateOutcome::AvailableNotifyOnly {
            version: manifest.version,
            notes: manifest.notes,
            reason: "this build has no embedded update signing key, so it cannot install updates".to_string(),
        });
    };
    let manifest = verify_manifest(&manifest_bytes, &signature, key)?;
    if !is_newer_version(&manifest.version, &config.current_version)? {
        return Ok(UpdateOutcome::UpToDate { latest: manifest.version });
    }
    match &config.install_kind {
        InstallKind::SelfManaged { .. } => {}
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
    }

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

    let (package_bytes, used_delta) = match plan {
        DownloadPlan::Full(package) => {
            let bytes = transport.fetch(&package.url)?;
            verify_artifact(&bytes, &package)?;
            (bytes, false)
        }
        DownloadPlan::Delta { delta: delta_ref, package, .. } => {
            let delta_bytes = transport.fetch(&delta_ref.url)?;
            verify_artifact(&delta_bytes, &delta_ref)?;
            let source = std::fs::read(&cached_current).map_err(|e| io_err("read cached package", e))?;
            match delta::apply_delta(&source, &delta_bytes) {
                Ok(bytes) => {
                    verify_artifact(&bytes, &package)?;
                    (bytes, true)
                }
                // A stale or corrupted cache must not block updating: fall back to the full package.
                Err(_) => {
                    let bytes = transport.fetch(&package.url)?;
                    verify_artifact(&bytes, &package)?;
                    (bytes, false)
                }
            }
        }
    };

    let version_dir = config.updates_dir.join(&manifest.version);
    if version_dir.exists() {
        std::fs::remove_dir_all(&version_dir).map_err(|e| io_err("clear staging dir", e))?;
    }
    std::fs::create_dir_all(&version_dir).map_err(|e| io_err("create staging dir", e))?;
    let archive_path = version_dir.join(format!("package.{}", config.package_extension()));
    std::fs::write(&archive_path, &package_bytes).map_err(|e| io_err("write package", e))?;
    let extract_dir = version_dir.join("extracted");
    extractor.extract(&archive_path, &extract_dir)?;
    let staged_root = find_package_root(&extract_dir)?;

    // Keep the package so the next update can be a delta from it.
    let cache_path = config.cached_package_path(&manifest.version);
    if let Some(parent) = cache_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| io_err("create package cache", e))?;
    }
    std::fs::write(&cache_path, &package_bytes).map_err(|e| io_err("cache package", e))?;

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
    let entries = std::fs::read_dir(extract_dir).map_err(|e| io_err("read extracted package", e))?;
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

/// Replace `install_root` with `staged_root`, keeping the old install as `<root>.old` until the
/// swap succeeds and restoring it on failure. Retries while the old process still holds files
/// (Windows), up to `wait`.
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
    let file_name = install_root
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "rustcode".to_string());
    let backup = install_root.with_file_name(format!("{file_name}.old"));
    if backup.exists() {
        std::fs::remove_dir_all(&backup).map_err(|e| io_err("remove previous backup", e))?;
    }

    let deadline = std::time::Instant::now() + wait;
    loop {
        match std::fs::rename(install_root, &backup) {
            Ok(()) => break,
            Err(_) if std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(250));
            }
            Err(err) => return Err(io_err("move current install aside", err)),
        }
    }

    let moved = std::fs::rename(staged_root, install_root)
        .or_else(|_| copy_dir_recursive(staged_root, install_root));
    if let Err(err) = moved {
        // Roll back: put the previous install back where it was.
        let _ = std::fs::remove_dir_all(install_root);
        std::fs::rename(&backup, install_root).map_err(|e| io_err("roll back install", e))?;
        return Err(io_err("install staged update", err));
    }
    let _ = std::fs::remove_dir_all(&backup);
    Ok(())
}

fn copy_dir_recursive(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let src = entry.path();
        let dst = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir_recursive(&src, &dst)?;
        } else {
            std::fs::copy(&src, &dst)?;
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
// The helper must outlive this process (it replaces our files after we exit), so it is
// deliberately not waited on.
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
// The relaunched editor is detached on purpose; the helper exits right after starting it.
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
            eprintln!("RustCode update failed: {err}");
            1
        }
    };
    Some(code)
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
    pub fn next_auto_check_at(&self, mode: UpdateMode, now: std::time::Instant) -> Option<std::time::Instant> {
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

    /// Build the config for the running executable from settings values.
    pub fn config_for(&self, mode: UpdateMode, channel: UpdateChannel, feed_url: &str) -> Option<UpdateConfig> {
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
                DEFAULT_FEED_URL.to_string()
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
            let _ = tx.send(check_and_stage(&config, transport.as_ref(), extractor.as_ref()));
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

    /// Test "archive": the package bytes are written as `<dest>/pkg/bin/rustcode.bin`.
    struct FakeExtractor;

    impl ArchiveExtractor for FakeExtractor {
        fn extract(&self, archive: &Path, dest: &Path) -> Result<(), UpdateError> {
            let bytes = std::fs::read(archive).map_err(|e| io_err("read", e))?;
            let bin = dest.join("pkg").join("bin");
            std::fs::create_dir_all(&bin).map_err(|e| io_err("mkdir", e))?;
            std::fs::write(bin.join("rustcode.bin"), bytes).map_err(|e| io_err("write", e))
        }
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rustcode-updater-{tag}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn manifest_with(version: &str, package: &[u8], deltas: BTreeMap<String, ArtifactRef>) -> UpdateManifest {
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
        assert_eq!(select_download(&manifest, "darwin-arm64", "1.0.0", true), None);
    }

    #[test]
    fn install_kind_detection() {
        let no_env = |_: &str| None;
        let root = temp_dir("kind");
        let exe = root.join("bin").join("rustcode");
        assert_eq!(
            detect_install_kind(&exe, &no_env),
            InstallKind::SelfManaged { install_root: root.clone() }
        );
        let flatpak = |k: &str| (k == "FLATPAK_ID").then(|| "dev.rustcode.RustCode".to_string());
        assert!(!detect_install_kind(&exe, &flatpak).can_self_update());
        let appimage = |k: &str| (k == "APPIMAGE").then(|| "/tmp/RustCode.AppImage".to_string());
        assert!(!detect_install_kind(&exe, &appimage).can_self_update());
        assert!(!detect_install_kind(Path::new("/somewhere/rustcode"), &no_env).can_self_update());
        assert_eq!(
            install_root_for_exe(Path::new("/Applications/RustCode.app/Contents/MacOS/rustcode")),
            Some(PathBuf::from("/Applications/RustCode.app"))
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn full_then_delta_update_staging_and_tamper_rejection() {
        let updates = temp_dir("stage");
        let install = updates.join("install");
        let kind = InstallKind::SelfManaged { install_root: install };
        let cfg = config(updates.clone(), kind);

        // 1. Full download (nothing cached yet).
        let pkg_110 = b"rustcode 1.1.0 package bytes".repeat(64);
        let manifest = manifest_with("1.1.0", &pkg_110, BTreeMap::new());
        let manifest_bytes = serde_json::to_vec(&manifest).unwrap();
        let transport = FakeTransport::new();
        transport.put("https://feed.test/manifest-stable.json", manifest_bytes.clone());
        transport.put("https://feed.test/manifest-stable.json.sig", sign(&manifest_bytes).into_bytes());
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

        // 2. Next release ships a delta from 1.1.0; with 1.1.0 cached it is used.
        let cfg_110 = UpdateConfig {
            current_version: "1.1.0".to_string(),
            ..cfg.clone()
        };
        let mut pkg_120 = pkg_110.clone();
        pkg_120.extend_from_slice(b" + 1.2.0 changes");
        let delta_bytes = delta::make_delta(&pkg_110, &pkg_120);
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
        transport.put("https://feed.test/manifest-stable.json.sig", sign(&manifest_bytes).into_bytes());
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

        // 3. Tampered package is rejected; tampered signature is rejected.
        let manifest = manifest_with("1.3.0", b"good", BTreeMap::new());
        let manifest_bytes = serde_json::to_vec(&manifest).unwrap();
        let transport = FakeTransport::new();
        transport.put("https://feed.test/manifest-stable.json", manifest_bytes.clone());
        transport.put("https://feed.test/manifest-stable.json.sig", sign(&manifest_bytes).into_bytes());
        transport.put("https://feed.test/rustcode-1.3.0.tar.gz", b"evil".to_vec());
        assert!(matches!(
            check_and_stage(&cfg, &transport, &FakeExtractor),
            Err(UpdateError::Integrity(_))
        ));
        transport.put("https://feed.test/manifest-stable.json.sig", sign(b"other").into_bytes());
        assert!(matches!(
            check_and_stage(&cfg, &transport, &FakeExtractor),
            Err(UpdateError::Signature(_))
        ));

        // 4. Managed installs and keyless builds only notify.
        let managed = UpdateConfig {
            install_kind: InstallKind::Managed { reason: "deb".to_string() },
            ..cfg.clone()
        };
        transport.put("https://feed.test/manifest-stable.json.sig", sign(&manifest_bytes).into_bytes());
        assert!(matches!(
            check_and_stage(&managed, &transport, &FakeExtractor).unwrap(),
            UpdateOutcome::AvailableNotifyOnly { .. }
        ));
        let keyless = UpdateConfig { public_key: None, ..cfg.clone() };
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

        let _ = std::fs::remove_dir_all(&updates);
    }

    #[test]
    fn controller_schedules_and_collects_background_checks() {
        let updates = temp_dir("controller");
        let mut controller = UpdateController::new().with_auto_checks(true);
        let now = std::time::Instant::now();
        // No updates dir yet: never auto-check.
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
        transport.put("https://feed.test/manifest-stable.json.sig", sign(&bytes).into_bytes());
        let cfg = config(updates.clone(), InstallKind::Managed { reason: "test".to_string() });
        controller.start_check(cfg, true, std::sync::Arc::new(transport), std::sync::Arc::new(FakeExtractor));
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
        assert!(matches!(result.outcome, Ok(UpdateOutcome::AvailableNotifyOnly { .. })));
        assert_eq!(controller.latest_notes().map(|(v, _)| v.as_str()), Some("9.9.9"));
        assert!(!controller.is_checking());
        // Start mode checks once; Default waits for the interval.
        assert!(!controller.wants_auto_check(UpdateMode::Start, std::time::Instant::now()));
        assert!(!controller.wants_auto_check(UpdateMode::Default, std::time::Instant::now()));
        let _ = std::fs::remove_dir_all(&updates);
    }

    #[test]
    fn apply_swaps_install_and_rolls_back_on_missing_stage() {
        let base = temp_dir("apply");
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

        // Missing staged dir: nothing changes.
        assert!(apply_staged_update(&base.join("missing"), &install, Duration::from_secs(1)).is_err());
        assert_eq!(
            std::fs::read_to_string(install.join("bin").join("version.txt")).unwrap(),
            "1.1.0"
        );
        // The package root is found one level down (archives contain a single top folder).
        assert_eq!(find_package_root(&base).unwrap(), install);
        assert_eq!(find_package_root(&install).unwrap(), install);
        assert!(find_package_root(&install.join("bin")).is_err());
        let _ = std::fs::remove_dir_all(&base);
    }
}
