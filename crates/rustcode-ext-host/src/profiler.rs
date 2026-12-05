//! Extension Host activation, RPC latency, memory, and live V8 `.cpuprofile` CPU profiler
//! (`Developer: Show Running Extensions` / `Start Extension Host Profile`).

use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Hard cap on stored CPU profile samples to prevent unbounded memory growth during long sessions.
pub const MAX_CPU_PROFILE_SAMPLES: usize = 200_000;
/// Hard cap on ingested external `.cpuprofile` JSON payload size (32 MiB).
pub const MAX_CPU_PROFILE_JSON_BYTES: usize = 32 * 1024 * 1024;
/// Default CPU sampling interval in microseconds (1 ms).
pub const DEFAULT_CPU_SAMPLE_INTERVAL_US: u64 = 1_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionActivationProfile {
    pub extension_id: String,
    pub activation_event: String,
    pub duration_ms: u64,
    pub succeeded: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RpcMethodMetrics {
    pub method: String,
    pub call_count: u64,
    pub error_count: u64,
    pub total_us: u64,
    pub max_us: u64,
}

impl RpcMethodMetrics {
    pub fn avg_us(&self) -> u64 {
        self.total_us.checked_div(self.call_count).unwrap_or(0)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtHostMemoryStats {
    pub rss_bytes: u64,
    pub heap_total_bytes: u64,
    pub heap_used_bytes: u64,
    pub external_bytes: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtHostProfileSnapshot {
    pub activations: Vec<ExtensionActivationProfile>,
    pub rpc_methods: Vec<RpcMethodMetrics>,
    pub memory: Option<ExtHostMemoryStats>,
    pub total_rpc_calls: u64,
    pub total_rpc_errors: u64,
}

/// Chrome DevTools / V8 / VS Code `.cpuprofile` call frame entry.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CpuProfileCallFrame {
    #[serde(default)]
    pub function_name: String,
    #[serde(default)]
    pub script_id: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub line_number: i64,
    #[serde(default)]
    pub column_number: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extension_id: Option<String>,
}

/// Chrome DevTools / V8 `.cpuprofile` node entry.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CpuProfileNode {
    pub id: u32,
    pub call_frame: CpuProfileCallFrame,
    #[serde(default)]
    pub hit_count: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<u32>,
}

/// Standard `.cpuprofile` JSON payload compatible with VS Code and Chrome DevTools.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CpuProfile {
    #[serde(default)]
    pub nodes: Vec<CpuProfileNode>,
    #[serde(default)]
    pub start_time: u64,
    #[serde(default)]
    pub end_time: u64,
    #[serde(default)]
    pub samples: Vec<u32>,
    #[serde(default)]
    pub time_deltas: Vec<u64>,
}

impl CpuProfile {
    pub fn duration_us(&self) -> u64 {
        let wall = self.end_time.saturating_sub(self.start_time);
        if wall > 0 {
            wall
        } else {
            self.time_deltas.iter().copied().sum()
        }
    }

    /// Aggregate self-time and sample counts per extension ID, sorted by descending `self_time_us`.
    pub fn summarize_by_extension(&self, limit: usize) -> Vec<ExtensionCpuSummary> {
        let node_by_id: HashMap<u32, &CpuProfileNode> =
            self.nodes.iter().map(|n| (n.id, n)).collect();

        struct Acc {
            self_us: u64,
            samples: u64,
            fn_times: HashMap<String, u64>,
        }

        let mut per_ext: HashMap<String, Acc> = HashMap::new();
        let mut total_sampled_us: u64 = 0;

        if !self.samples.is_empty() {
            for (idx, &node_id) in self.samples.iter().enumerate() {
                let Some(node) = node_by_id.get(&node_id) else {
                    continue;
                };
                let delta = self
                    .time_deltas
                    .get(idx)
                    .copied()
                    .unwrap_or(DEFAULT_CPU_SAMPLE_INTERVAL_US)
                    .max(1);
                total_sampled_us = total_sampled_us.saturating_add(delta);

                let ext_key = resolve_extension_id_for_frame(&node.call_frame)
                    .unwrap_or_else(|| "(host)".to_string());
                let fn_name = if node.call_frame.function_name.trim().is_empty() {
                    "(anonymous)".to_string()
                } else {
                    node.call_frame.function_name.clone()
                };
                let acc = per_ext.entry(ext_key).or_insert_with(|| Acc {
                    self_us: 0,
                    samples: 0,
                    fn_times: HashMap::new(),
                });
                acc.self_us = acc.self_us.saturating_add(delta);
                acc.samples = acc.samples.saturating_add(1);
                *acc.fn_times.entry(fn_name).or_insert(0) += delta;
            }
        } else {
            // Fallback when a `.cpuprofile` omits `samples` and only carries `hitCount`.
            let total_hits: u64 = self.nodes.iter().map(|n| n.hit_count).sum();
            let us_per_hit = if total_hits > 0 && self.end_time > self.start_time {
                ((self.end_time - self.start_time) / total_hits).max(1)
            } else {
                DEFAULT_CPU_SAMPLE_INTERVAL_US
            };
            for node in &self.nodes {
                if node.hit_count == 0 {
                    continue;
                }
                let delta = node.hit_count.saturating_mul(us_per_hit);
                total_sampled_us = total_sampled_us.saturating_add(delta);
                let ext_key = resolve_extension_id_for_frame(&node.call_frame)
                    .unwrap_or_else(|| "(host)".to_string());
                let fn_name = if node.call_frame.function_name.trim().is_empty() {
                    "(anonymous)".to_string()
                } else {
                    node.call_frame.function_name.clone()
                };
                let acc = per_ext.entry(ext_key).or_insert_with(|| Acc {
                    self_us: 0,
                    samples: 0,
                    fn_times: HashMap::new(),
                });
                acc.self_us = acc.self_us.saturating_add(delta);
                acc.samples = acc.samples.saturating_add(node.hit_count);
                *acc.fn_times.entry(fn_name).or_insert(0) += delta;
            }
        }

        let denom = total_sampled_us.max(1) as f64;
        let mut summaries: Vec<ExtensionCpuSummary> = per_ext
            .into_iter()
            .map(|(extension_id, acc)| {
                let top_function = acc
                    .fn_times
                    .into_iter()
                    .max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(&a.0)))
                    .map(|(name, _)| name);
                ExtensionCpuSummary {
                    extension_id,
                    self_time_us: acc.self_us,
                    total_time_us: acc.self_us,
                    sample_count: acc.samples,
                    cpu_percent: (acc.self_us as f64 / denom) * 100.0,
                    top_function,
                }
            })
            .collect();

        summaries.sort_by(|a, b| {
            b.self_time_us
                .cmp(&a.self_time_us)
                .then_with(|| a.extension_id.cmp(&b.extension_id))
        });
        if limit > 0 {
            summaries.truncate(limit);
        }
        summaries
    }
}

/// Aggregated CPU time attribution for a single extension (or `"(host)"`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionCpuSummary {
    pub extension_id: String,
    pub self_time_us: u64,
    pub total_time_us: u64,
    pub sample_count: u64,
    pub cpu_percent: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub top_function: Option<String>,
}

/// Current lifecycle status of the live Extension Host CPU profiler.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "camelCase")]
pub enum CpuProfileStatus {
    Idle,
    Recording {
        started_epoch_us: u64,
        sample_interval_us: u64,
        samples_collected: usize,
    },
    Completed {
        duration_us: u64,
        total_samples: usize,
    },
}

fn now_epoch_us() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_micros().min(u128::from(u64::MAX)) as u64)
        .unwrap_or(0)
}

/// Extract an extension ID (`publisher.name`) from a call frame's explicit tag or V8 script URL
/// (e.g. `file:///home/user/.rustcode/extensions/rust-lang.rust-analyzer-0.3.2100/out/main.js`).
pub fn resolve_extension_id_for_frame(frame: &CpuProfileCallFrame) -> Option<String> {
    if let Some(id) = frame
        .extension_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(id.to_string());
    }
    extract_extension_id_from_url(&frame.url)
}

fn extract_extension_id_from_url(url: &str) -> Option<String> {
    let normalized = url.replace('\\', "/");
    let marker = "/extensions/";
    let idx = normalized.to_ascii_lowercase().find(marker)?;
    let rest = &normalized[idx + marker.len()..];
    let folder = rest.split('/').next()?.trim();
    if folder.is_empty() || folder.starts_with('.') {
        return None;
    }
    // Strip trailing `-<semver>` version suffix (`publisher.name-1.2.3` -> `publisher.name`).
    if let Some(dash_idx) = folder.rfind('-') {
        let suffix = &folder[dash_idx + 1..];
        if suffix.chars().next().is_some_and(|c| c.is_ascii_digit()) && suffix.contains('.') {
            let base = &folder[..dash_idx];
            if base.contains('.') {
                return Some(base.to_string());
            }
        }
    }
    Some(folder.to_string())
}

struct ActiveCpuSession {
    started_at: Instant,
    start_epoch_us: u64,
    sample_interval_us: u64,
    nodes: Vec<CpuProfileNode>,
    node_index: HashMap<(String, String, i64, i64, Option<String>), u32>,
    samples: Vec<u32>,
    time_deltas: Vec<u64>,
    next_script_id: u32,
}

impl ActiveCpuSession {
    fn new(sample_interval_us: u64) -> Self {
        let root = CpuProfileNode {
            id: 1,
            call_frame: CpuProfileCallFrame {
                function_name: "(root)".to_string(),
                script_id: "0".to_string(),
                url: String::new(),
                line_number: -1,
                column_number: -1,
                extension_id: None,
            },
            hit_count: 0,
            children: Vec::new(),
        };
        Self {
            started_at: Instant::now(),
            start_epoch_us: now_epoch_us(),
            sample_interval_us: sample_interval_us.max(50),
            nodes: vec![root],
            node_index: HashMap::new(),
            samples: Vec::new(),
            time_deltas: Vec::new(),
            next_script_id: 1,
        }
    }

    fn record_sample(
        &mut self,
        extension_id: Option<&str>,
        function_name: &str,
        url: &str,
        line_number: i64,
        column_number: i64,
        delta_us: u64,
    ) {
        if self.samples.len() >= MAX_CPU_PROFILE_SAMPLES {
            return;
        }
        let ext_opt = extension_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| extract_extension_id_from_url(url));
        let fn_name = if function_name.trim().is_empty() {
            "(anonymous)".to_string()
        } else {
            function_name.to_string()
        };
        let key = (
            fn_name.clone(),
            url.to_string(),
            line_number,
            column_number,
            ext_opt.clone(),
        );
        let node_id = if let Some(&id) = self.node_index.get(&key) {
            if let Some(node) = self.nodes.get_mut((id as usize).saturating_sub(1)) {
                node.hit_count = node.hit_count.saturating_add(1);
            }
            id
        } else {
            let id = (self.nodes.len() + 1) as u32;
            let script_id = self.next_script_id.to_string();
            self.next_script_id = self.next_script_id.saturating_add(1);
            self.nodes.push(CpuProfileNode {
                id,
                call_frame: CpuProfileCallFrame {
                    function_name: fn_name,
                    script_id,
                    url: url.to_string(),
                    line_number,
                    column_number,
                    extension_id: ext_opt,
                },
                hit_count: 1,
                children: Vec::new(),
            });
            if let Some(root) = self.nodes.first_mut() {
                root.children.push(id);
            }
            self.node_index.insert(key, id);
            id
        };
        self.samples.push(node_id);
        self.time_deltas.push(delta_us.max(1));
    }

    fn to_profile(&self) -> CpuProfile {
        let elapsed_us = self
            .started_at
            .elapsed()
            .as_micros()
            .min(u128::from(u64::MAX)) as u64;
        let sampled_sum: u64 = self.time_deltas.iter().copied().sum();
        let end_time = self.start_epoch_us.saturating_add(elapsed_us.max(sampled_sum));
        CpuProfile {
            nodes: self.nodes.clone(),
            start_time: self.start_epoch_us,
            end_time,
            samples: self.samples.clone(),
            time_deltas: self.time_deltas.clone(),
        }
    }
}

#[derive(Clone, Default)]
pub struct ExtHostProfiler {
    inner: Arc<RwLock<ProfilerInner>>,
}

#[derive(Default)]
struct ProfilerInner {
    in_flight_activations: HashMap<String, (Instant, String)>,
    activations: HashMap<String, ExtensionActivationProfile>,
    rpc_methods: HashMap<String, RpcMethodMetrics>,
    memory: Option<ExtHostMemoryStats>,
    active_cpu: Option<ActiveCpuSession>,
    latest_cpu_profile: Option<CpuProfile>,
}

impl ExtHostProfiler {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn begin_activation(&self, extension_id: &str, activation_event: &str) {
        self.inner.write().in_flight_activations.insert(
            extension_id.to_string(),
            (Instant::now(), activation_event.to_string()),
        );
    }

    pub fn finish_activation(
        &self,
        extension_id: &str,
        succeeded: bool,
        error: Option<String>,
    ) -> ExtensionActivationProfile {
        let mut inner = self.inner.write();
        let (elapsed, activation_event) = inner
            .in_flight_activations
            .remove(extension_id)
            .map(|(t, ev)| (t.elapsed(), ev))
            .unwrap_or_else(|| (Duration::ZERO, "*".to_string()));
        let rec = ExtensionActivationProfile {
            extension_id: extension_id.to_string(),
            activation_event,
            duration_ms: elapsed.as_millis() as u64,
            succeeded,
            error,
        };
        inner.activations.insert(extension_id.to_string(), rec.clone());
        if let Some(session) = inner.active_cpu.as_mut() {
            let us = elapsed.as_micros().max(1).min(u128::from(u64::MAX)) as u64;
            session.record_sample(
                Some(extension_id),
                "activate",
                &format!("ext://{}/extension.js", extension_id),
                0,
                0,
                us,
            );
        }
        rec
    }

    pub fn record_activation_duration(
        &self,
        extension_id: &str,
        activation_event: &str,
        duration: Duration,
        succeeded: bool,
        error: Option<String>,
    ) {
        let mut inner = self.inner.write();
        inner.activations.insert(
            extension_id.to_string(),
            ExtensionActivationProfile {
                extension_id: extension_id.to_string(),
                activation_event: activation_event.to_string(),
                duration_ms: duration.as_millis() as u64,
                succeeded,
                error,
            },
        );
        if let Some(session) = inner.active_cpu.as_mut() {
            let us = duration.as_micros().max(1).min(u128::from(u64::MAX)) as u64;
            session.record_sample(
                Some(extension_id),
                "activate",
                &format!("ext://{}/extension.js", extension_id),
                0,
                0,
                us,
            );
        }
    }

    pub fn record_rpc_call(&self, method: &str, duration: Duration, succeeded: bool) {
        self.record_rpc_call_for_extension(None, method, duration, succeeded);
    }

    /// Record an RPC call with optional attributing extension ID (also emits a live CPU sample
    /// when a CPU profile recording is in progress).
    pub fn record_rpc_call_for_extension(
        &self,
        extension_id: Option<&str>,
        method: &str,
        duration: Duration,
        succeeded: bool,
    ) {
        let us = duration.as_micros().max(1) as u64;
        let mut inner = self.inner.write();
        let entry = inner
            .rpc_methods
            .entry(method.to_string())
            .or_insert_with(|| RpcMethodMetrics {
                method: method.to_string(),
                call_count: 0,
                error_count: 0,
                total_us: 0,
                max_us: 0,
            });
        entry.call_count += 1;
        if !succeeded {
            entry.error_count += 1;
        }
        entry.total_us = entry.total_us.saturating_add(us);
        entry.max_us = entry.max_us.max(us);

        if let Some(session) = inner.active_cpu.as_mut() {
            session.record_sample(extension_id, method, "rpc://ext-host", 0, 0, us);
        }
    }

    pub fn update_memory(&self, stats: ExtHostMemoryStats) {
        self.inner.write().memory = Some(stats);
    }

    /// Start a live Extension Host CPU profiling session with the given sampling interval (µs).
    pub fn start_cpu_profile(&self, sample_interval_us: u64) -> Result<(), String> {
        let mut inner = self.inner.write();
        if inner.active_cpu.is_some() {
            return Err("CPU profiling session is already running".to_string());
        }
        let interval = if sample_interval_us == 0 {
            DEFAULT_CPU_SAMPLE_INTERVAL_US
        } else {
            sample_interval_us
        };
        inner.active_cpu = Some(ActiveCpuSession::new(interval));
        Ok(())
    }

    pub fn is_cpu_profiling(&self) -> bool {
        self.inner.read().active_cpu.is_some()
    }

    pub fn cpu_profile_status(&self) -> CpuProfileStatus {
        let inner = self.inner.read();
        if let Some(session) = &inner.active_cpu {
            CpuProfileStatus::Recording {
                started_epoch_us: session.start_epoch_us,
                sample_interval_us: session.sample_interval_us,
                samples_collected: session.samples.len(),
            }
        } else if let Some(profile) = &inner.latest_cpu_profile {
            CpuProfileStatus::Completed {
                duration_us: profile.duration_us(),
                total_samples: profile.samples.len(),
            }
        } else {
            CpuProfileStatus::Idle
        }
    }

    /// Append a live CPU sample while recording (no-op when not recording).
    pub fn record_cpu_sample(
        &self,
        extension_id: Option<&str>,
        function_name: &str,
        url: &str,
        line_number: i64,
        column_number: i64,
        delta_us: u64,
    ) {
        let mut inner = self.inner.write();
        if let Some(session) = inner.active_cpu.as_mut() {
            session.record_sample(
                extension_id,
                function_name,
                url,
                line_number,
                column_number,
                delta_us,
            );
        }
    }

    /// Stop the active CPU profile recording, store it as the latest snapshot, and return it.
    pub fn stop_cpu_profile(&self) -> Result<CpuProfile, String> {
        let mut inner = self.inner.write();
        let Some(session) = inner.active_cpu.take() else {
            return Err("No active CPU profiling session to stop".to_string());
        };
        let profile = session.to_profile();
        inner.latest_cpu_profile = Some(profile.clone());
        Ok(profile)
    }

    /// Ingest a raw V8/Node `inspector` `.cpuprofile` JSON document captured from `ext-host-js`.
    pub fn ingest_v8_cpu_profile_json(&self, raw_json: &str) -> Result<CpuProfile, String> {
        if raw_json.len() > MAX_CPU_PROFILE_JSON_BYTES {
            return Err(format!(
                "CPU profile JSON exceeds maximum allowed size ({} bytes)",
                MAX_CPU_PROFILE_JSON_BYTES
            ));
        }
        let mut profile: CpuProfile = serde_json::from_str(raw_json)
            .map_err(|e| format!("Invalid .cpuprofile JSON: {}", e))?;
        if profile.samples.len() > MAX_CPU_PROFILE_SAMPLES {
            profile.samples.truncate(MAX_CPU_PROFILE_SAMPLES);
            profile.time_deltas.truncate(MAX_CPU_PROFILE_SAMPLES);
        }
        for node in &mut profile.nodes {
            if node.call_frame.extension_id.is_none() {
                node.call_frame.extension_id = extract_extension_id_from_url(&node.call_frame.url);
            }
        }
        let mut inner = self.inner.write();
        inner.active_cpu = None;
        inner.latest_cpu_profile = Some(profile.clone());
        Ok(profile)
    }

    /// Return the currently recording (live) or latest completed [`CpuProfile`].
    pub fn latest_cpu_profile(&self) -> Option<CpuProfile> {
        let inner = self.inner.read();
        if let Some(session) = &inner.active_cpu {
            Some(session.to_profile())
        } else {
            inner.latest_cpu_profile.clone()
        }
    }

    /// Return the top-CPU extension summaries from the active or latest completed CPU profile.
    pub fn top_cpu_extensions(&self, limit: usize) -> Vec<ExtensionCpuSummary> {
        self.latest_cpu_profile()
            .map(|p| p.summarize_by_extension(limit))
            .unwrap_or_default()
    }

    /// Serialize the active or latest completed CPU profile in standard `.cpuprofile` JSON format.
    pub fn export_cpuprofile_json(&self) -> Result<String, String> {
        let profile = self
            .latest_cpu_profile()
            .ok_or_else(|| "No CPU profile available to export".to_string())?;
        serde_json::to_string_pretty(&profile)
            .map_err(|e| format!("Failed to serialize .cpuprofile JSON: {}", e))
    }

    /// Atomically write the `.cpuprofile` JSON to `path` on disk.
    pub fn save_cpuprofile_to_file(&self, path: &Path) -> Result<(), String> {
        let json = self.export_cpuprofile_json()?;
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
        }
        let tmp_path = path.with_file_name(format!(
            ".{}.tmp.{}",
            path.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("profile"),
            std::process::id()
        ));
        std::fs::write(&tmp_path, json.as_bytes()).map_err(|e| e.to_string())?;
        if let Err(err) = std::fs::rename(&tmp_path, path) {
            if path.exists() {
                let _ = std::fs::remove_file(path);
                if let Err(err2) = std::fs::rename(&tmp_path, path) {
                    let _ = std::fs::remove_file(&tmp_path);
                    return Err(err2.to_string());
                }
            } else {
                let _ = std::fs::remove_file(&tmp_path);
                return Err(err.to_string());
            }
        }
        Ok(())
    }

    pub fn format_cpu_profile_summary(&self, limit: usize) -> String {
        let Some(profile) = self.latest_cpu_profile() else {
            return "No CPU profile recorded yet.".to_string();
        };
        let top = profile.summarize_by_extension(limit);
        let mut lines = vec![format!(
            "CPU Profile: {:.1} ms ({} samples)",
            profile.duration_us() as f64 / 1000.0,
            profile.samples.len()
        )];
        for item in top {
            let fn_hint = item
                .top_function
                .as_deref()
                .map(|f| format!(" [top: {}]", f))
                .unwrap_or_default();
            lines.push(format!(
                "  {} -> {:.1}% ({:.2} ms, {} samples){}",
                item.extension_id,
                item.cpu_percent,
                item.self_time_us as f64 / 1000.0,
                item.sample_count,
                fn_hint
            ));
        }
        lines.join("\n")
    }

    pub fn snapshot(&self) -> ExtHostProfileSnapshot {
        let inner = self.inner.read();
        let mut activations: Vec<ExtensionActivationProfile> =
            inner.activations.values().cloned().collect();
        activations.sort_by(|a, b| {
            b.duration_ms
                .cmp(&a.duration_ms)
                .then_with(|| a.extension_id.cmp(&b.extension_id))
        });

        let mut rpc_methods: Vec<RpcMethodMetrics> =
            inner.rpc_methods.values().cloned().collect();
        rpc_methods.sort_by(|a, b| {
            b.total_us
                .cmp(&a.total_us)
                .then_with(|| a.method.cmp(&b.method))
        });

        let total_rpc_calls = rpc_methods.iter().map(|m| m.call_count).sum();
        let total_rpc_errors = rpc_methods.iter().map(|m| m.error_count).sum();

        ExtHostProfileSnapshot {
            activations,
            rpc_methods,
            memory: inner.memory.clone(),
            total_rpc_calls,
            total_rpc_errors,
        }
    }

    pub fn format_running_extensions_report(&self) -> String {
        let snap = self.snapshot();
        let mut lines = vec!["=== Running Extensions Profile ===".to_string()];
        if snap.activations.is_empty() {
            lines.push("No extension activations recorded yet.".to_string());
        } else {
            for act in &snap.activations {
                let status = if act.succeeded { "active" } else { "failed" };
                lines.push(format!(
                    "- {} [{}] {}ms (event: {})",
                    act.extension_id, status, act.duration_ms, act.activation_event
                ));
            }
        }
        if let Some(mem) = &snap.memory {
            lines.push(format!(
                "Memory: RSS {} MB | Heap Used {} MB / {} MB",
                mem.rss_bytes / (1024 * 1024),
                mem.heap_used_bytes / (1024 * 1024),
                mem.heap_total_bytes / (1024 * 1024)
            ));
        }
        lines.push(format!(
            "RPC Summary: {} calls ({} errors) across {} methods",
            snap.total_rpc_calls,
            snap.total_rpc_errors,
            snap.rpc_methods.len()
        ));
        for m in snap.rpc_methods.iter().take(10) {
            lines.push(format!(
                "  {} -> {} calls, avg {}us, max {}us ({} err)",
                m.method,
                m.call_count,
                m.avg_us(),
                m.max_us,
                m.error_count
            ));
        }
        if self.latest_cpu_profile().is_some() {
            lines.push(self.format_cpu_profile_summary(10));
        }
        lines.join("\n")
    }

    pub fn clear(&self) {
        let mut inner = self.inner.write();
        inner.in_flight_activations.clear();
        inner.activations.clear();
        inner.rpc_methods.clear();
        inner.memory = None;
        inner.active_cpu = None;
        inner.latest_cpu_profile = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_ext_host_profiler_records_activations_and_rpcs() {
        let profiler = ExtHostProfiler::new();
        profiler.begin_activation("esbenp.prettier-vscode", "onLanguage:typescript");
        std::thread::sleep(Duration::from_millis(5));
        let act = profiler.finish_activation("esbenp.prettier-vscode", true, None);
        assert!(act.succeeded);
        profiler.record_activation_duration(
            "dbaeumer.vscode-eslint",
            "*",
            Duration::from_millis(42),
            true,
            None,
        );
        profiler.record_rpc_call("languages.hover", Duration::from_micros(320), true);
        profiler.record_rpc_call("languages.hover", Duration::from_micros(680), false);
        profiler.update_memory(ExtHostMemoryStats {
            rss_bytes: 64 * 1024 * 1024,
            heap_total_bytes: 32 * 1024 * 1024,
            heap_used_bytes: 18 * 1024 * 1024,
            external_bytes: 2 * 1024 * 1024,
        });

        let snap = profiler.snapshot();
        assert_eq!(snap.activations[0].extension_id, "dbaeumer.vscode-eslint");
        assert_eq!(snap.total_rpc_calls, 2);
        assert_eq!(snap.total_rpc_errors, 1);
        assert_eq!(snap.rpc_methods[0].max_us, 680);
        let report = profiler.format_running_extensions_report();
        assert!(report.contains("dbaeumer.vscode-eslint"));
        assert!(report.contains("Memory: RSS 64 MB"));
    }

    #[test]
    fn test_live_cpu_profile_start_sample_stop_export_and_ingest() {
        let profiler = ExtHostProfiler::new();
        assert!(!profiler.is_cpu_profiling());
        assert_eq!(profiler.cpu_profile_status(), CpuProfileStatus::Idle);
        assert!(profiler.stop_cpu_profile().is_err());

        profiler.start_cpu_profile(1_000).unwrap();
        assert!(profiler.is_cpu_profiling());
        assert!(profiler.start_cpu_profile(1_000).is_err());

        profiler.record_cpu_sample(
            Some("dbaeumer.vscode-eslint"),
            "lintDocument",
            "file:///home/u/.rustcode/extensions/dbaeumer.vscode-eslint-3.0.10/out/server.js",
            120,
            4,
            15_000,
        );
        profiler.record_cpu_sample(
            None,
            "formatRange",
            "file:///C:/Users/u/.rustcode/extensions/esbenp.prettier-vscode-11.0.0/dist/index.js",
            42,
            1,
            5_000,
        );

        let profile = profiler.stop_cpu_profile().unwrap();
        assert!(!profiler.is_cpu_profiling());
        assert_eq!(profile.samples.len(), 2);
        assert_eq!(profile.time_deltas, vec![15_000, 5_000]);

        let top = profiler.top_cpu_extensions(5);
        assert_eq!(top.len(), 2);
        assert_eq!(top[0].extension_id, "dbaeumer.vscode-eslint");
        assert!((top[0].cpu_percent - 75.0).abs() < 1e-3);
        assert_eq!(top[0].top_function.as_deref(), Some("lintDocument"));
        assert_eq!(top[1].extension_id, "esbenp.prettier-vscode");
        assert!((top[1].cpu_percent - 25.0).abs() < 1e-3);

        let tmp = tempfile::tempdir().unwrap();
        let out_file = tmp.path().join("ext-host.cpuprofile");
        profiler.save_cpuprofile_to_file(&out_file).unwrap();
        let exported = std::fs::read_to_string(&out_file).unwrap();
        assert!(exported.contains("\"callFrame\""));
        assert!(exported.contains("\"timeDeltas\""));

        // Re-ingest a raw V8 inspector JSON profile without explicit extensionId fields
        let raw_v8 = r#"{
            "nodes": [
                {"id": 1, "callFrame": {"functionName": "(root)", "scriptId": "0", "url": "", "lineNumber": -1, "columnNumber": -1}, "hitCount": 0, "children": [2]},
                {"id": 2, "callFrame": {"functionName": "analyze", "scriptId": "7", "url": "file:///opt/.rustcode/extensions/rust-lang.rust-analyzer-0.3.2100/out/main.js", "lineNumber": 10, "columnNumber": 2}, "hitCount": 4}
            ],
            "startTime": 1000,
            "endTime": 9000,
            "samples": [2, 2, 2, 2],
            "timeDeltas": [2000, 2000, 2000, 2000]
        }"#;
        let ingested = profiler.ingest_v8_cpu_profile_json(raw_v8).unwrap();
        let v8_top = ingested.summarize_by_extension(5);
        assert_eq!(v8_top[0].extension_id, "rust-lang.rust-analyzer");
        assert_eq!(v8_top[0].self_time_us, 8_000);
    }
}
