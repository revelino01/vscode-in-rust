//! SemVer 2.0 extension auto-update checker, applier, and periodic scheduler
//! (`extensions.autoUpdate` / `extensions.autoCheckUpdates`) powered by the verified
//! `marketplace_query` SemVer engine, respecting rollback-pinned versions and backoff.

use super::installer::ExtensionInstaller;
use super::marketplace_query::{
    cmp_semver_versions, parse_semver as parse_strict_semver, select_target_version,
    SemverVersion as LiftedSemver,
};
use super::types::MarketplaceError;
use rustcode_platform::configuration::ConfigurationService;
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Default interval between scheduled extension update checks (6 hours).
pub const DEFAULT_UPDATE_CHECK_INTERVAL_SECS: u64 = 6 * 60 * 60;
/// Minimum exponential backoff after a failed update check cycle (60 seconds).
pub const DEFAULT_UPDATE_MIN_BACKOFF_SECS: u64 = 60;
/// Maximum exponential backoff cap (6 hours).
pub const DEFAULT_UPDATE_MAX_BACKOFF_SECS: u64 = 6 * 60 * 60;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemverVersion {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub pre: Option<String>,
}

impl SemverVersion {
    /// Parse a SemVer 2.0 string (tolerating optional leading `v`/`V` or 1-2 core components,
    /// delegating strict 3-part SemVer 2.0 parsing and ordering to lifted `marketplace_query`).
    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim().trim_start_matches(['v', 'V']);
        if let Some(strict) = parse_strict_semver(trimmed) {
            return Some(Self {
                major: strict.major,
                minor: strict.minor,
                patch: strict.patch,
                pre: if strict.prerelease.is_empty() {
                    None
                } else {
                    Some(strict.prerelease.join("."))
                },
            });
        }
        if trimmed.is_empty() {
            return None;
        }
        let no_build = trimmed.split('+').next()?;
        let (core, pre) = match no_build.split_once('-') {
            Some((c, p)) => (c, Some(p.to_string())),
            None => (no_build, None),
        };
        let mut parts = core.split('.');
        let major = parts.next()?.parse::<u64>().ok()?;
        let minor = parts.next().unwrap_or("0").parse::<u64>().ok()?;
        let patch = parts.next().unwrap_or("0").parse::<u64>().ok()?;
        Some(Self {
            major,
            minor,
            patch,
            pre,
        })
    }

    fn to_lifted(&self) -> LiftedSemver {
        LiftedSemver {
            major: self.major,
            minor: self.minor,
            patch: self.patch,
            prerelease: self
                .pre
                .as_deref()
                .map(|p| p.split('.').map(str::to_string).collect())
                .unwrap_or_default(),
            build: Vec::new(),
        }
    }
}

impl PartialOrd for SemverVersion {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for SemverVersion {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        cmp_semver_versions(&self.to_lifted(), &other.to_lifted())
    }
}

/// Returns `true` when `available` is strictly newer than `installed` per SemVer 2.0 §11.
pub fn is_newer_version(installed: &str, available: &str) -> bool {
    if let (Some(cur), Some(cand)) = (
        parse_strict_semver(installed.trim().trim_start_matches(['v', 'V'])),
        parse_strict_semver(available.trim().trim_start_matches(['v', 'V'])),
    ) {
        return cmp_semver_versions(&cand, &cur) == std::cmp::Ordering::Greater;
    }
    match (SemverVersion::parse(installed), SemverVersion::parse(available)) {
        (Some(cur), Some(cand)) => cand > cur,
        _ => installed.trim() != available.trim() && !available.trim().is_empty(),
    }
}

/// Select the best rollback version strictly older than `current` using lifted `marketplace_query`.
pub fn select_rollback_version(versions: &[String], current: &str) -> Option<String> {
    select_target_version(versions, "*", "rollback", current)
        .ok()
        .flatten()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionUpdateAvailable {
    pub id: String,
    pub namespace: String,
    pub name: String,
    pub installed_version: String,
    pub available_version: String,
    pub pre_release: bool,
}

/// Notification record produced for each extension processed by [`ExtensionAutoUpdater::apply_updates`]
/// or [`ExtensionUpdateScheduler::tick`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateNotification {
    pub id: String,
    pub from_version: String,
    pub to_version: String,
    pub applied: bool,
    pub skipped_pinned: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Summary report emitted by a single scheduled update cycle.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateRunReport {
    pub checked_at_epoch_secs: u64,
    pub updates_found: Vec<ExtensionUpdateAvailable>,
    pub updates_applied: Vec<ExtensionUpdateAvailable>,
    pub skipped_pinned_ids: Vec<String>,
    pub notifications: Vec<UpdateNotification>,
    pub consecutive_failures: u32,
    pub next_run_after_secs: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateSchedulerConfig {
    pub check_interval: Duration,
    pub min_backoff: Duration,
    pub max_backoff: Duration,
    pub only_enabled: bool,
}

impl Default for UpdateSchedulerConfig {
    fn default() -> Self {
        Self {
            check_interval: Duration::from_secs(DEFAULT_UPDATE_CHECK_INTERVAL_SECS),
            min_backoff: Duration::from_secs(DEFAULT_UPDATE_MIN_BACKOFF_SECS),
            max_backoff: Duration::from_secs(DEFAULT_UPDATE_MAX_BACKOFF_SECS),
            only_enabled: false,
        }
    }
}

impl UpdateSchedulerConfig {
    pub fn from_configuration(config: &ConfigurationService) -> Self {
        let only_enabled = match config.get_value("extensions.autoUpdate") {
            Some(serde_json::Value::String(s)) => {
                s.trim().eq_ignore_ascii_case("onlyEnabledExtensions")
            }
            _ => false,
        };
        let check_interval_secs = config
            .get::<u64>("extensions.autoCheckUpdatesIntervalSeconds")
            .filter(|&s| s >= 30)
            .unwrap_or(DEFAULT_UPDATE_CHECK_INTERVAL_SECS);
        Self {
            check_interval: Duration::from_secs(check_interval_secs),
            only_enabled,
            ..Self::default()
        }
    }
}

#[derive(Debug, Default, Clone)]
pub struct ExtensionAutoUpdater;

impl ExtensionAutoUpdater {
    pub fn should_auto_check(config: &ConfigurationService) -> bool {
        config
            .get::<bool>("extensions.autoCheckUpdates")
            .unwrap_or(true)
    }

    pub fn should_auto_update(config: &ConfigurationService) -> bool {
        match config.get_value("extensions.autoUpdate") {
            Some(serde_json::Value::Bool(b)) => b,
            Some(serde_json::Value::String(s)) => {
                let low = s.trim().to_ascii_lowercase();
                low == "true" || low == "all" || low == "onlyenabledextensions"
            }
            _ => true,
        }
    }

    pub fn auto_update_only_enabled(config: &ConfigurationService) -> bool {
        matches!(
            config.get_value("extensions.autoUpdate"),
            Some(serde_json::Value::String(ref s))
                if s.trim().eq_ignore_ascii_case("onlyEnabledExtensions")
        )
    }

    pub async fn check_for_updates(
        installer: &ExtensionInstaller,
        config: Option<&ConfigurationService>,
    ) -> Result<Vec<ExtensionUpdateAvailable>, MarketplaceError> {
        if let Some(cfg) = config {
            if !Self::should_auto_check(cfg) {
                return Ok(Vec::new());
            }
        }

        let installed = installer.list_installed();
        let mut updates = Vec::new();
        for ext in installed {
            if ext.manifest.publisher.trim().is_empty() {
                continue;
            }
            let pre_release = installer
                .read_installed_meta(&ext.root_dir)
                .map(|m| m.pre_release)
                .unwrap_or(false);
            let meta = if pre_release {
                installer
                    .client()
                    .get_prerelease_metadata(&ext.manifest.publisher, &ext.manifest.name)
                    .await
            } else {
                installer
                    .client()
                    .get_extension_metadata(&ext.manifest.publisher, &ext.manifest.name)
                    .await
            };
            let Ok(remote) = meta else {
                continue;
            };
            if is_newer_version(&ext.manifest.version, &remote.version) {
                updates.push(ExtensionUpdateAvailable {
                    id: ExtensionInstaller::extension_id(
                        &ext.manifest.publisher,
                        &ext.manifest.name,
                    ),
                    namespace: ext.manifest.publisher.clone(),
                    name: ext.manifest.name.clone(),
                    installed_version: ext.manifest.version.clone(),
                    available_version: remote.version,
                    pre_release,
                });
            }
        }
        Ok(updates)
    }

    pub async fn apply_update(
        installer: &ExtensionInstaller,
        update: &ExtensionUpdateAvailable,
    ) -> Result<crate::manifest::LoadedExtension, MarketplaceError> {
        installer
            .install_from_marketplace_with_options(
                &update.namespace,
                &update.name,
                Some(&update.available_version),
                update.pre_release,
            )
            .await
    }

    /// Apply a batch of available updates atomically via staging unpack, optionally skipping
    /// extensions pinned by "Install Specific Version" rollback and returning structured
    /// [`UpdateNotification`] entries.
    pub async fn apply_updates(
        installer: &ExtensionInstaller,
        updates: &[ExtensionUpdateAvailable],
        skip_pinned: bool,
        only_enabled: bool,
    ) -> (Vec<ExtensionUpdateAvailable>, Vec<UpdateNotification>) {
        let mut applied = Vec::new();
        let mut notifications = Vec::new();
        for upd in updates {
            if only_enabled && !installer.is_enabled(&upd.id) {
                continue;
            }
            if skip_pinned && installer.pinned_version(&upd.id).is_some() {
                notifications.push(UpdateNotification {
                    id: upd.id.clone(),
                    from_version: upd.installed_version.clone(),
                    to_version: upd.available_version.clone(),
                    applied: false,
                    skipped_pinned: true,
                    error: None,
                });
                continue;
            }
            match Self::apply_update(installer, upd).await {
                Ok(_) => {
                    applied.push(upd.clone());
                    notifications.push(UpdateNotification {
                        id: upd.id.clone(),
                        from_version: upd.installed_version.clone(),
                        to_version: upd.available_version.clone(),
                        applied: true,
                        skipped_pinned: false,
                        error: None,
                    });
                }
                Err(err) => {
                    notifications.push(UpdateNotification {
                        id: upd.id.clone(),
                        from_version: upd.installed_version.clone(),
                        to_version: upd.available_version.clone(),
                        applied: false,
                        skipped_pinned: false,
                        error: Some(err.to_string()),
                    });
                }
            }
        }
        (applied, notifications)
    }

    /// Check for updates and apply eligible ones, respecting `extensions.autoCheckUpdates`,
    /// `extensions.autoUpdate`, `"onlyEnabledExtensions"`, and rollback-pinned versions.
    pub async fn check_and_apply_auto_updates(
        installer: &ExtensionInstaller,
        config: &ConfigurationService,
    ) -> Result<Vec<ExtensionUpdateAvailable>, MarketplaceError> {
        let updates = Self::check_for_updates(installer, Some(config)).await?;
        if !Self::should_auto_update(config) {
            return Ok(Vec::new());
        }
        let only_enabled = Self::auto_update_only_enabled(config);
        let (applied, _) = Self::apply_updates(installer, &updates, true, only_enabled).await;
        Ok(applied)
    }
}

/// Stateful periodic extension update scheduler with exponential backoff and cancellation.
#[derive(Debug, Clone)]
pub struct ExtensionUpdateScheduler {
    config: UpdateSchedulerConfig,
    consecutive_failures: u32,
    next_run_at: Instant,
    last_report: Option<UpdateRunReport>,
    pending_notifications: Vec<UpdateNotification>,
}

impl ExtensionUpdateScheduler {
    pub fn new(config: UpdateSchedulerConfig) -> Self {
        Self {
            config,
            consecutive_failures: 0,
            next_run_at: Instant::now(),
            last_report: None,
            pending_notifications: Vec::new(),
        }
    }

    pub fn with_initial_delay(config: UpdateSchedulerConfig, delay: Duration) -> Self {
        Self {
            config,
            consecutive_failures: 0,
            next_run_at: Instant::now() + delay,
            last_report: None,
            pending_notifications: Vec::new(),
        }
    }

    pub fn is_due(&self, now: Instant) -> bool {
        now >= self.next_run_at
    }

    pub fn next_run_at(&self) -> Instant {
        self.next_run_at
    }

    pub fn consecutive_failures(&self) -> u32 {
        self.consecutive_failures
    }

    pub fn last_report(&self) -> Option<&UpdateRunReport> {
        self.last_report.as_ref()
    }

    pub fn drain_notifications(&mut self) -> Vec<UpdateNotification> {
        std::mem::take(&mut self.pending_notifications)
    }

    /// Compute exponential backoff delay for `failures` consecutive failed checks.
    pub fn compute_backoff(&self, failures: u32) -> Duration {
        if failures == 0 {
            return self.config.check_interval;
        }
        let shift = (failures - 1).min(16);
        let mult = 1u64.checked_shl(shift).unwrap_or(u64::MAX);
        let secs = self
            .config
            .min_backoff
            .as_secs()
            .saturating_mul(mult)
            .min(self.config.max_backoff.as_secs());
        Duration::from_secs(secs.max(1))
    }

    /// Execute one scheduled check (+ optional auto-apply) cycle immediately and schedule next tick.
    pub async fn tick(
        &mut self,
        installer: &ExtensionInstaller,
        settings: &ConfigurationService,
    ) -> UpdateRunReport {
        self.config = UpdateSchedulerConfig::from_configuration(settings);
        let checked_at_epoch_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);

        if !ExtensionAutoUpdater::should_auto_check(settings) {
            self.consecutive_failures = 0;
            let delay = self.config.check_interval;
            self.next_run_at = Instant::now() + delay;
            let report = UpdateRunReport {
                checked_at_epoch_secs,
                next_run_after_secs: delay.as_secs(),
                ..Default::default()
            };
            self.last_report = Some(report.clone());
            return report;
        }

        let updates_found = match ExtensionAutoUpdater::check_for_updates(installer, Some(settings))
            .await
        {
            Ok(u) => u,
            Err(_) => {
                self.consecutive_failures = self.consecutive_failures.saturating_add(1);
                let delay = self.compute_backoff(self.consecutive_failures);
                self.next_run_at = Instant::now() + delay;
                let report = UpdateRunReport {
                    checked_at_epoch_secs,
                    consecutive_failures: self.consecutive_failures,
                    next_run_after_secs: delay.as_secs(),
                    ..Default::default()
                };
                self.last_report = Some(report.clone());
                return report;
            }
        };

        let mut updates_applied = Vec::new();
        let mut notifications = Vec::new();
        let mut skipped_pinned_ids = Vec::new();
        let mut had_apply_error = false;

        if ExtensionAutoUpdater::should_auto_update(settings) {
            let (applied, notifs) = ExtensionAutoUpdater::apply_updates(
                installer,
                &updates_found,
                true,
                self.config.only_enabled,
            )
            .await;
            for n in &notifs {
                if n.skipped_pinned {
                    skipped_pinned_ids.push(n.id.clone());
                }
                if n.error.is_some() {
                    had_apply_error = true;
                }
            }
            updates_applied = applied;
            notifications = notifs;
        } else {
            // Auto-check enabled, auto-update disabled -> emit informational notifications.
            for upd in &updates_found {
                let pinned = installer.pinned_version(&upd.id).is_some();
                if pinned {
                    skipped_pinned_ids.push(upd.id.clone());
                }
                notifications.push(UpdateNotification {
                    id: upd.id.clone(),
                    from_version: upd.installed_version.clone(),
                    to_version: upd.available_version.clone(),
                    applied: false,
                    skipped_pinned: pinned,
                    error: None,
                });
            }
        }

        if had_apply_error {
            self.consecutive_failures = self.consecutive_failures.saturating_add(1);
        } else {
            self.consecutive_failures = 0;
        }
        let delay = self.compute_backoff(self.consecutive_failures);
        self.next_run_at = Instant::now() + delay;
        self.pending_notifications.extend(notifications.clone());

        let report = UpdateRunReport {
            checked_at_epoch_secs,
            updates_found,
            updates_applied,
            skipped_pinned_ids,
            notifications,
            consecutive_failures: self.consecutive_failures,
            next_run_after_secs: delay.as_secs(),
        };
        self.last_report = Some(report.clone());
        report
    }

    /// Spawn a cooperative cancellable background check flag (returned handle cancels loop).
    pub fn cancel_token() -> UpdateSchedulerCancelHandle {
        UpdateSchedulerCancelHandle {
            cancelled: Arc::new(AtomicBool::new(false)),
        }
    }
}

#[derive(Debug, Clone)]
pub struct UpdateSchedulerCancelHandle {
    cancelled: Arc<AtomicBool>,
}

impl UpdateSchedulerCancelHandle {
    pub fn cancel(&self) {
        self.cancelled.store(true, AtomicOrdering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(AtomicOrdering::SeqCst)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_semver_comparison_precedence() {
        assert!(is_newer_version("1.2.3", "1.2.4"));
        assert!(is_newer_version("1.2.3", "1.3.0"));
        assert!(is_newer_version("1.2.3-pre.1", "1.2.3"));
        assert!(is_newer_version("1.0.0-alpha.2", "1.0.0-alpha.10"));
        assert!(!is_newer_version("1.0.0+build.1", "1.0.0+build.2"));
        assert!(!is_newer_version("2.0.0", "1.9.9"));
        assert!(!is_newer_version("1.2.3", "1.2.3"));

        let versions: Vec<String> = ["1.0.0", "1.1.0", "1.2.0", "2.0.0"]
            .into_iter()
            .map(str::to_string)
            .collect();
        assert_eq!(
            select_rollback_version(&versions, "1.2.0").as_deref(),
            Some("1.1.0")
        );
    }

    #[test]
    fn test_update_scheduler_exponential_backoff() {
        let sched = ExtensionUpdateScheduler::new(UpdateSchedulerConfig {
            check_interval: Duration::from_secs(3600),
            min_backoff: Duration::from_secs(30),
            max_backoff: Duration::from_secs(200),
            only_enabled: false,
        });
        assert_eq!(sched.compute_backoff(0), Duration::from_secs(3600));
        assert_eq!(sched.compute_backoff(1), Duration::from_secs(30));
        assert_eq!(sched.compute_backoff(2), Duration::from_secs(60));
        assert_eq!(sched.compute_backoff(3), Duration::from_secs(120));
        assert_eq!(sched.compute_backoff(4), Duration::from_secs(200));
    }
}
