//! Managed Node.js discovery/version checking and Extension Host unresponsive watchdog.

use crate::provider::LanguageFeatureBridge;
use crate::rpc::{resolve_node_binary, NodeExtHostConfig, NodeExtHostProcess};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::watch;
use tokio::task::JoinHandle;

pub const MINIMUM_NODE_MAJOR: u32 = 18;
pub const DEFAULT_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(5);
pub const DEFAULT_UNRESPONSIVE_THRESHOLD: Duration = Duration::from_secs(15);
pub const DEFAULT_MAX_AUTO_RESTARTS: u32 = 2;
pub const DEFAULT_INITIAL_RESTART_BACKOFF: Duration = Duration::from_millis(500);
pub const DEFAULT_MAX_RESTART_BACKOFF: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct NodeVersion {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
}

impl std::fmt::Display for NodeVersion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

pub fn parse_node_version(raw: &str) -> Option<NodeVersion> {
    let trimmed = raw.trim().trim_start_matches(['v', 'V']);
    let core = trimmed.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u32>().ok()?;
    let minor = parts.next().unwrap_or("0").parse::<u32>().ok()?;
    let patch = parts.next().unwrap_or("0").parse::<u32>().ok()?;
    Some(NodeVersion {
        major,
        minor,
        patch,
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManagedNodeStatus {
    pub binary_path: Option<PathBuf>,
    pub version: Option<NodeVersion>,
    pub meets_minimum: bool,
    pub minimum_required_major: u32,
    pub discovery_source: String,
    pub error: Option<String>,
}

/// Inspect managed/system Node.js runtime location and enforce Node >= 18.
pub fn inspect_node_runtime(
    override_path: Option<&Path>,
    managed_dir: Option<&Path>,
) -> ManagedNodeStatus {
    let (candidate, source) = if let Some(ov) = override_path {
        match resolve_node_binary(Some(ov)) {
            Ok(p) => (p, "override".to_string()),
            Err(e) => {
                return ManagedNodeStatus {
                    binary_path: None,
                    version: None,
                    meets_minimum: false,
                    minimum_required_major: MINIMUM_NODE_MAJOR,
                    discovery_source: "override".to_string(),
                    error: Some(e),
                };
            }
        }
    } else if let Some(mdir) = managed_dir {
        #[cfg(windows)]
        let rels = ["node/node.exe", "node/bin/node.exe", "node.exe"];
        #[cfg(not(windows))]
        let rels = ["node/bin/node", "node/node", "node"];
        let managed = rels.iter().map(|r| mdir.join(r)).find(|p| p.is_file());
        if let Some(p) = managed {
            (p, "managed".to_string())
        } else {
            match resolve_node_binary(None) {
                Ok(p) => (p, "system".to_string()),
                Err(e) => {
                    return ManagedNodeStatus {
                        binary_path: None,
                        version: None,
                        meets_minimum: false,
                        minimum_required_major: MINIMUM_NODE_MAJOR,
                        discovery_source: "none".to_string(),
                        error: Some(e),
                    };
                }
            }
        }
    } else {
        match resolve_node_binary(None) {
            Ok(p) => (p, "system".to_string()),
            Err(e) => {
                return ManagedNodeStatus {
                    binary_path: None,
                    version: None,
                    meets_minimum: false,
                    minimum_required_major: MINIMUM_NODE_MAJOR,
                    discovery_source: "none".to_string(),
                    error: Some(e),
                };
            }
        }
    };

    let mut version_cmd = Command::new(&candidate);
    version_cmd.arg("--version");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        version_cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let output = version_cmd.output();
    match output {
        Ok(out) if out.status.success() => {
            let stdout = String::from_utf8_lossy(&out.stdout);
            if let Some(ver) = parse_node_version(&stdout) {
                let ok = ver.major >= MINIMUM_NODE_MAJOR;
                ManagedNodeStatus {
                    binary_path: Some(candidate),
                    version: Some(ver),
                    meets_minimum: ok,
                    minimum_required_major: MINIMUM_NODE_MAJOR,
                    discovery_source: source,
                    error: if ok {
                        None
                    } else {
                        Some(format!(
                            "Node.js {} is below minimum required v{}.0.0",
                            ver, MINIMUM_NODE_MAJOR
                        ))
                    },
                }
            } else {
                ManagedNodeStatus {
                    binary_path: Some(candidate),
                    version: None,
                    meets_minimum: false,
                    minimum_required_major: MINIMUM_NODE_MAJOR,
                    discovery_source: source,
                    error: Some(format!("Unparseable Node.js version string: '{}'", stdout.trim())),
                }
            }
        }
        Ok(out) => ManagedNodeStatus {
            binary_path: Some(candidate),
            version: None,
            meets_minimum: false,
            minimum_required_major: MINIMUM_NODE_MAJOR,
            discovery_source: source,
            error: Some(format!(
                "Node.js exited with status {:?} during --version check",
                out.status.code()
            )),
        },
        Err(err) => ManagedNodeStatus {
            binary_path: Some(candidate),
            version: None,
            meets_minimum: false,
            minimum_required_major: MINIMUM_NODE_MAJOR,
            discovery_source: source,
            error: Some(format!("Failed executing Node.js: {}", err)),
        },
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "camelCase")]
pub enum WatchdogHealth {
    Healthy {
        last_latency_ms: Option<u64>,
        restarts: u32,
    },
    Unresponsive {
        elapsed_ms: u64,
        consecutive_misses: u32,
        can_auto_restart: bool,
        restarts: u32,
    },
    RestartLimitReached {
        elapsed_ms: u64,
        restarts: u32,
    },
}

/// Monitors Extension Host heartbeat responsiveness and tracks restart attempts,
/// exponential backoff, and the user auto-restart opt-out flag.
#[derive(Debug, Clone)]
pub struct ExtHostWatchdog {
    heartbeat_interval: Duration,
    unresponsive_threshold: Duration,
    max_auto_restarts: u32,
    auto_restart_enabled: bool,
    initial_backoff: Duration,
    max_backoff: Duration,
    last_ack_at: Instant,
    pending_ping_since: Option<Instant>,
    last_restart_at: Option<Instant>,
    consecutive_misses: u32,
    restarts: u32,
    last_latency_ms: Option<u64>,
}

impl Default for ExtHostWatchdog {
    fn default() -> Self {
        Self::new(
            DEFAULT_HEARTBEAT_INTERVAL,
            DEFAULT_UNRESPONSIVE_THRESHOLD,
            DEFAULT_MAX_AUTO_RESTARTS,
        )
    }
}

impl ExtHostWatchdog {
    pub fn new(
        heartbeat_interval: Duration,
        unresponsive_threshold: Duration,
        max_auto_restarts: u32,
    ) -> Self {
        Self {
            heartbeat_interval,
            unresponsive_threshold,
            max_auto_restarts,
            auto_restart_enabled: true,
            initial_backoff: DEFAULT_INITIAL_RESTART_BACKOFF,
            max_backoff: DEFAULT_MAX_RESTART_BACKOFF,
            last_ack_at: Instant::now(),
            pending_ping_since: None,
            last_restart_at: None,
            consecutive_misses: 0,
            restarts: 0,
            last_latency_ms: None,
        }
    }

    pub fn with_auto_restart_enabled(mut self, enabled: bool) -> Self {
        self.auto_restart_enabled = enabled;
        self
    }

    pub fn set_auto_restart_enabled(&mut self, enabled: bool) {
        self.auto_restart_enabled = enabled;
    }

    pub fn is_auto_restart_enabled(&self) -> bool {
        self.auto_restart_enabled
    }

    pub fn with_backoff(mut self, initial: Duration, max: Duration) -> Self {
        self.initial_backoff = initial;
        self.max_backoff = max.max(initial);
        self
    }

    pub fn heartbeat_interval(&self) -> Duration {
        self.heartbeat_interval
    }

    pub fn unresponsive_threshold(&self) -> Duration {
        self.unresponsive_threshold
    }

    pub fn max_auto_restarts(&self) -> u32 {
        self.max_auto_restarts
    }

    pub fn restarts(&self) -> u32 {
        self.restarts
    }

    pub fn last_latency_ms(&self) -> Option<u64> {
        self.last_latency_ms
    }

    pub fn last_restart_at(&self) -> Option<Instant> {
        self.last_restart_at
    }

    /// Compute exponential backoff delay for the upcoming restart attempt (`initial * 2^restarts`, capped at `max_backoff`).
    pub fn next_restart_backoff(&self) -> Duration {
        let shift = self.restarts.min(16);
        let factor = 1u32.checked_shl(shift).unwrap_or(u32::MAX);
        self.initial_backoff
            .saturating_mul(factor)
            .min(self.max_backoff)
    }

    /// Remaining backoff wait before another restart should occur relative to `now`.
    pub fn remaining_backoff(&self, now: Instant) -> Duration {
        let Some(last) = self.last_restart_at else {
            return Duration::ZERO;
        };
        let required = self.next_restart_backoff();
        let elapsed = now.saturating_duration_since(last);
        required.saturating_sub(elapsed)
    }

    pub fn can_restart_now(&self, now: Instant) -> bool {
        self.auto_restart_enabled
            && self.restarts < self.max_auto_restarts
            && self.remaining_backoff(now).is_zero()
    }

    pub fn should_send_heartbeat(&self, now: Instant) -> bool {
        self.pending_ping_since.is_none()
            && now.saturating_duration_since(self.last_ack_at) >= self.heartbeat_interval
    }

    pub fn mark_ping_sent(&mut self, now: Instant) {
        if self.pending_ping_since.is_none() {
            self.pending_ping_since = Some(now);
        }
    }

    pub fn record_ack(&mut self, now: Instant, latency_ms: u64) {
        self.last_ack_at = now;
        self.pending_ping_since = None;
        self.consecutive_misses = 0;
        self.last_latency_ms = Some(latency_ms);
    }

    pub fn record_miss(&mut self) {
        self.consecutive_misses = self.consecutive_misses.saturating_add(1);
    }

    pub fn check_health(&self, now: Instant) -> WatchdogHealth {
        let elapsed = self
            .pending_ping_since
            .map(|t| now.saturating_duration_since(t))
            .unwrap_or_else(|| now.saturating_duration_since(self.last_ack_at));
        if elapsed >= self.unresponsive_threshold || self.consecutive_misses >= 3 {
            let elapsed_ms = elapsed.as_millis() as u64;
            if !self.auto_restart_enabled {
                WatchdogHealth::Unresponsive {
                    elapsed_ms,
                    consecutive_misses: self.consecutive_misses,
                    can_auto_restart: false,
                    restarts: self.restarts,
                }
            } else if self.restarts < self.max_auto_restarts {
                WatchdogHealth::Unresponsive {
                    elapsed_ms,
                    consecutive_misses: self.consecutive_misses,
                    can_auto_restart: true,
                    restarts: self.restarts,
                }
            } else {
                WatchdogHealth::RestartLimitReached {
                    elapsed_ms,
                    restarts: self.restarts,
                }
            }
        } else {
            WatchdogHealth::Healthy {
                last_latency_ms: self.last_latency_ms,
                restarts: self.restarts,
            }
        }
    }

    pub fn record_restart(&mut self, now: Instant) {
        self.restarts = self.restarts.saturating_add(1);
        self.last_ack_at = now;
        self.last_restart_at = Some(now);
        self.pending_ping_since = None;
        self.consecutive_misses = 0;
    }

    pub fn reset_restart_budget(&mut self, now: Instant) {
        self.restarts = 0;
        self.last_ack_at = now;
        self.last_restart_at = None;
        self.pending_ping_since = None;
        self.consecutive_misses = 0;
    }
}

/// Outcome of a single watchdog probe & recovery cycle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "camelCase")]
pub enum WatchdogRecoveryOutcome {
    Healthy {
        latency_ms: u64,
    },
    UnresponsiveAutoRestartDisabled {
        elapsed_ms: u64,
    },
    RestartLimitReached {
        restarts: u32,
    },
    Restarted {
        attempt: u32,
        backoff_ms: u64,
        old_pid: Option<u32>,
        new_pid: Option<u32>,
        rehydrated_extensions: Vec<String>,
        failed_extensions: Vec<(String, String)>,
    },
    RestartFailed {
        attempt: u32,
        error: String,
    },
}

/// Active supervisor managing a live `NodeExtHostProcess` with heartbeat probing,
/// hung-process termination, exponential backoff restarts, and active-extension re-hydration.
pub struct ExtHostSupervisor {
    bridge: Arc<LanguageFeatureBridge>,
    config: NodeExtHostConfig,
    process: Option<NodeExtHostProcess>,
    watchdog: ExtHostWatchdog,
    ping_timeout: Duration,
    recovery_history: Vec<WatchdogRecoveryOutcome>,
}

impl ExtHostSupervisor {
    pub fn new(
        bridge: Arc<LanguageFeatureBridge>,
        config: NodeExtHostConfig,
        mut watchdog: ExtHostWatchdog,
    ) -> Self {
        if !config.auto_restart_on_hang {
            watchdog.set_auto_restart_enabled(false);
        }
        let ping_timeout = watchdog
            .unresponsive_threshold()
            .min(Duration::from_secs(5))
            .max(Duration::from_millis(50));
        Self {
            bridge,
            config,
            process: None,
            watchdog,
            ping_timeout,
            recovery_history: Vec::new(),
        }
    }

    pub fn with_ping_timeout(mut self, timeout: Duration) -> Self {
        self.ping_timeout = timeout;
        self
    }

    pub fn start(&mut self) -> Result<(), String> {
        let proc = NodeExtHostProcess::spawn(Arc::clone(&self.bridge), self.config.clone())?;
        self.process = Some(proc);
        self.bridge.push_initial_state();
        self.watchdog.record_ack(Instant::now(), 0);
        Ok(())
    }

    pub fn bridge(&self) -> &Arc<LanguageFeatureBridge> {
        &self.bridge
    }

    pub fn process(&self) -> Option<&NodeExtHostProcess> {
        self.process.as_ref()
    }

    pub fn process_mut(&mut self) -> Option<&mut NodeExtHostProcess> {
        self.process.as_mut()
    }

    pub fn watchdog(&self) -> &ExtHostWatchdog {
        &self.watchdog
    }

    pub fn watchdog_mut(&mut self) -> &mut ExtHostWatchdog {
        &mut self.watchdog
    }

    pub fn set_auto_restart_enabled(&mut self, enabled: bool) {
        self.config.auto_restart_on_hang = enabled;
        self.watchdog.set_auto_restart_enabled(enabled);
    }

    pub fn is_auto_restart_enabled(&self) -> bool {
        self.watchdog.is_auto_restart_enabled()
    }

    pub fn recovery_history(&self) -> &[WatchdogRecoveryOutcome] {
        &self.recovery_history
    }

    /// Probe the live extension host with a heartbeat ping. If unresponsive or dead,
    /// kill the hung host, wait exponential backoff, respawn, re-push state, and re-activate
    /// all previously active extensions (unless disabled by user opt-out or restart limit).
    pub async fn poll_and_recover(&mut self) -> WatchdogRecoveryOutcome {
        let start = Instant::now();
        self.watchdog.mark_ping_sent(start);

        let alive = self.process.as_ref().is_some_and(NodeExtHostProcess::is_running);
        if alive {
            let ping_res = self
                .bridge
                .rpc_bridge
                .request("extHost.ping", serde_json::json!({}), self.ping_timeout)
                .await;
            if ping_res.is_ok() {
                let latency_ms = start.elapsed().as_millis() as u64;
                self.watchdog.record_ack(Instant::now(), latency_ms);
                return WatchdogRecoveryOutcome::Healthy { latency_ms };
            }
        }

        // Unresponsive or exited unexpectedly
        self.watchdog.record_miss();
        let elapsed_ms = start.elapsed().as_millis() as u64;

        if !self.watchdog.is_auto_restart_enabled() {
            let outcome = WatchdogRecoveryOutcome::UnresponsiveAutoRestartDisabled { elapsed_ms };
            self.recovery_history.push(outcome.clone());
            return outcome;
        }

        if self.watchdog.restarts() >= self.watchdog.max_auto_restarts() {
            let outcome = WatchdogRecoveryOutcome::RestartLimitReached {
                restarts: self.watchdog.restarts(),
            };
            self.recovery_history.push(outcome.clone());
            return outcome;
        }

        self.restart_and_rehydrate_internal(true, &[]).await
    }

    /// Force-kill any current process and immediately restart + re-hydrate previously active extensions.
    pub async fn force_restart_and_rehydrate(&mut self) -> WatchdogRecoveryOutcome {
        self.restart_and_rehydrate_internal(false, &[]).await
    }

    /// Force-kill any current process and immediately restart + re-hydrate previously active
    /// extensions together with any caller-snapshotted `extra_extension_ids` (e.g., captured
    /// before a graceful `deactivate_all_extensions("reload")` call).
    pub async fn force_restart_and_rehydrate_with_ids(
        &mut self,
        extra_extension_ids: &[String],
    ) -> WatchdogRecoveryOutcome {
        self.restart_and_rehydrate_internal(false, extra_extension_ids)
            .await
    }

    async fn restart_and_rehydrate_internal(
        &mut self,
        use_backoff: bool,
        extra_extension_ids: &[String],
    ) -> WatchdogRecoveryOutcome {
        // Snapshot active extensions before tearing down the hung host, merged with any
        // caller-snapshotted extension IDs (preserving order, deduplicating case-insensitively).
        let mut previously_active = self.bridge.active_extension_ids();
        for ext_id in extra_extension_ids {
            if !previously_active
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(ext_id))
            {
                previously_active.push(ext_id.clone());
            }
        }

        let old_pid = self.process.as_ref().and_then(NodeExtHostProcess::pid);
        if let Some(mut proc) = self.process.take() {
            proc.force_kill().await;
        }

        let backoff = if use_backoff {
            self.watchdog.next_restart_backoff()
        } else {
            Duration::ZERO
        };
        if !backoff.is_zero() {
            tokio::time::sleep(backoff).await;
        }

        // Clear stale provider registrations and active flags so restarted host re-hydrates cleanly
        self.bridge.reset_for_host_restart();

        let attempt = self.watchdog.restarts().saturating_add(1);
        match NodeExtHostProcess::spawn(Arc::clone(&self.bridge), self.config.clone()) {
            Ok(proc) => {
                let new_pid = proc.pid();
                self.process = Some(proc);
                self.bridge.push_initial_state();
                self.watchdog.record_restart(Instant::now());

                let mut rehydrated = Vec::new();
                let mut failed = Vec::new();
                for ext_id in previously_active {
                    match self
                        .bridge
                        .activate_extension_for_event(&ext_id, Some("onRestart"))
                        .await
                    {
                        Ok(_) => rehydrated.push(ext_id),
                        Err(err) => failed.push((ext_id, err.to_string())),
                    }
                }
                self.bridge.rpc_bridge.sync_incoming_notifications().await;

                let outcome = WatchdogRecoveryOutcome::Restarted {
                    attempt,
                    backoff_ms: backoff.as_millis() as u64,
                    old_pid,
                    new_pid,
                    rehydrated_extensions: rehydrated,
                    failed_extensions: failed,
                };
                self.recovery_history.push(outcome.clone());
                outcome
            }
            Err(error) => {
                self.watchdog.record_restart(Instant::now());
                let outcome = WatchdogRecoveryOutcome::RestartFailed { attempt, error };
                self.recovery_history.push(outcome.clone());
                outcome
            }
        }
    }

    /// Gracefully shut down the supervised extension host (running `deactivate()` hooks first).
    pub async fn shutdown(
        &mut self,
        deactivate_timeout: Duration,
    ) -> Result<Option<std::process::ExitStatus>, String> {
        if let Some(mut proc) = self.process.take() {
            let res = proc.shutdown_graceful(deactivate_timeout).await;
            self.bridge.mark_all_extensions_inactive();
            res
        } else {
            Ok(None)
        }
    }

    /// Spawn a background Tokio task polling `supervisor` every `poll_interval` until the returned
    /// `watch::Sender<bool>` sends `true`.
    pub fn spawn_background_loop(
        supervisor: Arc<tokio::sync::Mutex<Self>>,
        poll_interval: Duration,
    ) -> (watch::Sender<bool>, JoinHandle<()>) {
        let (stop_tx, mut stop_rx) = watch::channel(false);
        let handle = tokio::spawn(async move {
            let mut ticker = tokio::time::interval(poll_interval);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    _ = ticker.tick() => {
                        let mut guard = supervisor.lock().await;
                        let _ = guard.poll_and_recover().await;
                    }
                    changed = stop_rx.changed() => {
                        if changed.is_err() || *stop_rx.borrow() {
                            break;
                        }
                    }
                }
            }
        });
        (stop_tx, handle)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_node_version_and_watchdog_state_machine() {
        assert_eq!(
            parse_node_version("v20.11.1\n"),
            Some(NodeVersion {
                major: 20,
                minor: 11,
                patch: 1
            })
        );
        assert_eq!(
            parse_node_version("v18.0.0-nightly"),
            Some(NodeVersion {
                major: 18,
                minor: 0,
                patch: 0
            })
        );
        assert!(parse_node_version("not-a-version").is_none());

        let t0 = Instant::now();
        let mut wd = ExtHostWatchdog::new(Duration::from_millis(50), Duration::from_millis(150), 1);
        assert!(!wd.should_send_heartbeat(t0));
        let t1 = t0 + Duration::from_millis(60);
        assert!(wd.should_send_heartbeat(t1));
        wd.mark_ping_sent(t1);
        assert!(matches!(
            wd.check_health(t1 + Duration::from_millis(40)),
            WatchdogHealth::Healthy { .. }
        ));
        assert!(matches!(
            wd.check_health(t1 + Duration::from_millis(200)),
            WatchdogHealth::Unresponsive {
                can_auto_restart: true,
                restarts: 0,
                ..
            }
        ));
        wd.record_restart(t1 + Duration::from_millis(200));
        assert_eq!(wd.restarts(), 1);
        wd.mark_ping_sent(t1 + Duration::from_millis(210));
        assert!(matches!(
            wd.check_health(t1 + Duration::from_millis(400)),
            WatchdogHealth::RestartLimitReached { restarts: 1, .. }
        ));
    }
}
