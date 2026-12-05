//! Benchmark statistics, cross-platform process RSS measurement, and
//! machine-readable performance budget reporting.

use serde::{Deserialize, Serialize};
use std::ffi::OsStr;
use std::fmt::Write as _;
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Number of bytes per MiB (matching memory footprint reporting across benchmarks).
pub const BYTES_PER_MIB: f64 = 1024.0 * 1024.0;

/// Summary statistics over a set of duration samples.
#[derive(Debug, Clone)]
pub struct BenchmarkStats {
    pub name: &'static str,
    pub samples: Vec<Duration>,
}

impl BenchmarkStats {
    /// Construct sorted statistics from raw duration samples.
    pub fn new(name: &'static str, mut samples: Vec<Duration>) -> Self {
        samples.sort();
        Self { name, samples }
    }

    pub fn min(&self) -> Duration {
        *self.samples.first().unwrap_or(&Duration::ZERO)
    }

    pub fn max(&self) -> Duration {
        *self.samples.last().unwrap_or(&Duration::ZERO)
    }

    pub fn mean(&self) -> Duration {
        if self.samples.is_empty() {
            return Duration::ZERO;
        }
        let total: Duration = self.samples.iter().sum();
        total / self.samples.len() as u32
    }

    pub fn percentile(&self, p: f64) -> Duration {
        if self.samples.is_empty() {
            return Duration::ZERO;
        }
        let clamped = p.clamp(0.0, 100.0);
        let idx = ((self.samples.len() as f64 - 1.0) * (clamped / 100.0)).round() as usize;
        self.samples[idx]
    }

    pub fn ops_per_sec(&self) -> f64 {
        let mean_secs = self.mean().as_secs_f64();
        if mean_secs > 0.0 {
            1.0 / mean_secs
        } else {
            0.0
        }
    }

    pub fn print(&self) {
        println!(
            "{:<40} | Min: {:>8.2?} | Mean: {:>8.2?} | P50: {:>8.2?} | P95: {:>8.2?} | P99: {:>8.2?} | Max: {:>8.2?}",
            self.name,
            self.min(),
            self.mean(),
            self.percentile(50.0),
            self.percentile(95.0),
            self.percentile(99.0),
            self.max(),
        );
    }

    pub fn print_with_ops(&self) {
        println!(
            "{:<42} | Min: {:>8.2?} | Mean: {:>8.2?} | P50: {:>8.2?} | P95: {:>8.2?} | P99: {:>8.2?} | Max: {:>8.2?} | {:>10.0} ops/s",
            self.name,
            self.min(),
            self.mean(),
            self.percentile(50.0),
            self.percentile(95.0),
            self.percentile(99.0),
            self.max(),
            self.ops_per_sec(),
        );
    }
}

/// Parse a byte-valued size field such as `VmRSS:\t  123456 kB` from Linux `/proc/self/status`.
pub fn parse_proc_status_bytes(status: &str, field_name: &str) -> Option<u64> {
    let prefix = format!("{field_name}:");
    for line in status.lines() {
        let trimmed = line.trim_start();
        let Some(rest) = trimmed.strip_prefix(&prefix) else {
            continue;
        };
        let mut parts = rest.split_whitespace();
        let value_str = parts.next()?;
        let value: u64 = value_str.parse().ok()?;
        let multiplier = match parts.next() {
            None => 1024,
            Some(unit) if unit.eq_ignore_ascii_case("b") => 1,
            Some(unit) if unit.eq_ignore_ascii_case("kb") || unit.eq_ignore_ascii_case("kib") => {
                1024
            }
            Some(unit) if unit.eq_ignore_ascii_case("mb") || unit.eq_ignore_ascii_case("mib") => {
                1024 * 1024
            }
            Some(unit) if unit.eq_ignore_ascii_case("gb") || unit.eq_ignore_ascii_case("gib") => {
                1024 * 1024 * 1024
            }
            Some(_) => return None,
        };
        return value.checked_mul(multiplier);
    }
    None
}

/// Measure the current process resident set size (RSS) in bytes, or `None` if unsupported.
#[cfg(target_os = "linux")]
pub fn current_rss_bytes() -> Option<u64> {
    let content = fs::read_to_string("/proc/self/status").ok()?;
    parse_proc_status_bytes(&content, "VmRSS")
}

/// Measure the current process working set (RSS) in bytes on Windows, or `None` on failure.
#[cfg(target_os = "windows")]
pub fn current_rss_bytes() -> Option<u64> {
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    let mut counters = PROCESS_MEMORY_COUNTERS::default();
    let size = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    counters.cb = size;
    // SAFETY: `GetCurrentProcess()` returns the current process pseudo-handle and
    // `counters` is stack-allocated with `cb` set to the exact struct byte size.
    let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, size) };
    if ok != 0 {
        u64::try_from(counters.WorkingSetSize).ok()
    } else {
        None
    }
}

/// Measure the current process resident size in bytes on macOS via Mach `task_info`.
#[cfg(target_os = "macos")]
pub fn current_rss_bytes() -> Option<u64> {
    // SAFETY: `info` is zeroed POD memory for `MACH_TASK_BASIC_INFO_COUNT` words.
    unsafe {
        let mut info: libc::mach_task_basic_info = std::mem::zeroed();
        let mut count: libc::mach_msg_type_number_t = libc::MACH_TASK_BASIC_INFO_COUNT;
        #[allow(deprecated)]
        let task = libc::mach_task_self();
        let kr = libc::task_info(
            task,
            libc::MACH_TASK_BASIC_INFO,
            std::ptr::addr_of_mut!(info).cast::<libc::integer_t>(),
            &mut count,
        );
        if kr == libc::KERN_SUCCESS {
            // Read packed field by value to avoid creating an unaligned reference.
            let resident = info.resident_size;
            Some(resident)
        } else {
            None
        }
    }
}

/// Fallback for targets without an implemented OS RSS query.
#[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
pub fn current_rss_bytes() -> Option<u64> {
    None
}

/// Measure virtual memory size (`VmSize`) in bytes where supported (currently Linux procfs).
pub fn current_vm_size_bytes() -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let content = fs::read_to_string("/proc/self/status").ok()?;
        parse_proc_status_bytes(&content, "VmSize")
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

/// A named performance budget with an upper limit and measurement unit.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PerfBudget {
    pub name: String,
    pub limit: f64,
    pub unit: String,
}

impl PerfBudget {
    /// Define a new upper-bound performance budget.
    pub fn new(name: impl Into<String>, limit: f64, unit: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            limit,
            unit: unit.into(),
        }
    }

    /// Evaluate a measurement (or `None` when unsupported/skipped) under the given limit scale.
    pub fn evaluate(&self, measured: Option<f64>, scale: f64, note: Option<String>) -> BudgetResult {
        let safe_scale = normalize_budget_scale(scale);
        let effective_limit = self.limit * safe_scale;
        match measured {
            Some(value) if value.is_finite() => BudgetResult {
                budget: self.clone(),
                effective_limit,
                scale: safe_scale,
                measured: Some(value),
                passed: value <= effective_limit,
                skipped: false,
                note,
            },
            _ => BudgetResult {
                budget: self.clone(),
                effective_limit,
                scale: safe_scale,
                measured: None,
                passed: false,
                skipped: true,
                note: Some(note.unwrap_or_else(|| "skipped (unsupported)".to_string())),
            },
        }
    }
}

/// Evaluation outcome of a single [`PerfBudget`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BudgetResult {
    pub budget: PerfBudget,
    pub effective_limit: f64,
    pub scale: f64,
    pub measured: Option<f64>,
    pub passed: bool,
    pub skipped: bool,
    pub note: Option<String>,
}

impl BudgetResult {
    /// Return `true` when this budget was measured and exceeded its effective limit.
    pub fn is_failure(&self) -> bool {
        !self.skipped && !self.passed
    }

    /// Human-readable outcome label (`PASS`, `FAIL`, or skip reason).
    pub fn status_label(&self) -> String {
        if self.skipped {
            self.note
                .clone()
                .unwrap_or_else(|| "skipped (unsupported)".to_string())
        } else if self.passed {
            "PASS".to_string()
        } else {
            "FAIL".to_string()
        }
    }
}

/// Normalize a budget scale multiplier so non-finite or non-positive values fall back to `1.0`.
pub fn normalize_budget_scale(scale: f64) -> f64 {
    if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    }
}

/// Parse the `RUSTCODE_PERF_BUDGET_SCALE` environment variable value.
pub fn parse_budget_scale(raw: Option<&str>) -> f64 {
    raw.and_then(|s| s.trim().parse::<f64>().ok())
        .map(normalize_budget_scale)
        .unwrap_or(1.0)
}

/// Read `RUSTCODE_PERF_BUDGET_SCALE` from the process environment (defaults to `1.0`).
pub fn budget_scale_from_env() -> f64 {
    parse_budget_scale(
        std::env::var("RUSTCODE_PERF_BUDGET_SCALE")
            .ok()
            .as_deref(),
    )
}

/// Resolve the `<target>/perf-budgets` directory using `CARGO_TARGET_DIR` or `current_exe()`.
pub fn resolve_perf_budgets_dir_from(
    cargo_target_dir: Option<&OsStr>,
    current_exe: Option<&Path>,
) -> PathBuf {
    if let Some(dir) = cargo_target_dir.filter(|v| !v.is_empty()) {
        return PathBuf::from(dir).join("perf-budgets");
    }
    if let Some(exe) = current_exe {
        for ancestor in exe.ancestors() {
            if ancestor.file_name() == Some(OsStr::new("target")) {
                return ancestor.join("perf-budgets");
            }
        }
        // Fallback when Cargo target-dir was renamed outside `target/`:
        // - legacy layout: `<target>/<profile>/deps/<bin>`
        // - Cargo 1.100+ layout: `<target>/<profile>/build/<pkg>/<hash>/out/<bin>`
        if let Some(sub_dir) = exe.ancestors().find(|p| {
            let name = p.file_name();
            name == Some(OsStr::new("deps"))
                || (name == Some(OsStr::new("build"))
                    && p.parent().and_then(Path::file_name).is_some_and(|prof| {
                        prof == OsStr::new("release") || prof == OsStr::new("debug")
                    }))
        }) {
            if let Some(target_root) = sub_dir.parent().and_then(|profile| profile.parent()) {
                return target_root.join("perf-budgets");
            }
        }
    }
    PathBuf::from("target").join("perf-budgets")
}

/// Return the default output directory for budget JSON reports.
pub fn resolve_perf_budgets_dir() -> PathBuf {
    let target_env = std::env::var_os("CARGO_TARGET_DIR");
    let exe = std::env::current_exe().ok();
    resolve_perf_budgets_dir_from(target_env.as_deref(), exe.as_deref())
}

/// Collection of evaluated budgets for one benchmark binary, with table/JSON/Markdown output.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BudgetReport {
    pub bench: String,
    pub scale: f64,
    pub results: Vec<BudgetResult>,
}

impl BudgetReport {
    /// Create a report reading `RUSTCODE_PERF_BUDGET_SCALE` from the environment.
    pub fn new(bench: impl Into<String>) -> Self {
        Self::with_scale(bench, budget_scale_from_env())
    }

    /// Create a report with an explicit limit scale multiplier.
    pub fn with_scale(bench: impl Into<String>, scale: f64) -> Self {
        Self {
            bench: bench.into(),
            scale: normalize_budget_scale(scale),
            results: Vec::new(),
        }
    }

    /// Evaluate and record a budget measurement (`None` records `"skipped (unsupported)"`).
    pub fn record(&mut self, budget: PerfBudget, measured: Option<f64>) -> &BudgetResult {
        self.record_with_note(budget, measured, None)
    }

    /// Evaluate and record a budget measurement with an optional explanatory note.
    pub fn record_with_note(
        &mut self,
        budget: PerfBudget,
        measured: Option<f64>,
        note: Option<String>,
    ) -> &BudgetResult {
        let res = budget.evaluate(measured, self.scale, note);
        self.results.push(res);
        // Safe because we just pushed an element above.
        self.results
            .last()
            .expect("results cannot be empty after push")
    }

    /// Explicitly mark a budget skipped with a caller-supplied reason.
    pub fn skip(&mut self, budget: PerfBudget, reason: impl Into<String>) -> &BudgetResult {
        self.record_with_note(budget, None, Some(reason.into()))
    }

    /// Convenience helper to record a millisecond duration budget.
    pub fn record_duration_ms(
        &mut self,
        name: impl Into<String>,
        limit_ms: f64,
        measured: Option<Duration>,
    ) -> &BudgetResult {
        self.record(
            PerfBudget::new(name, limit_ms, "ms"),
            measured.map(|d| d.as_secs_f64() * 1000.0),
        )
    }

    /// Convenience helper to record a MiB memory or binary size budget from raw bytes.
    pub fn record_bytes_mb(
        &mut self,
        name: impl Into<String>,
        limit_mb: f64,
        measured_bytes: Option<u64>,
    ) -> &BudgetResult {
        self.record(
            PerfBudget::new(name, limit_mb, "MB"),
            measured_bytes.map(|b| b as f64 / BYTES_PER_MIB),
        )
    }

    pub fn results(&self) -> &[BudgetResult] {
        &self.results
    }

    /// Return `true` if any measured budget exceeded its effective limit.
    pub fn has_failures(&self) -> bool {
        self.results.iter().any(BudgetResult::is_failure)
    }

    /// Return `true` if no measured budget failed (skipped checks do not fail).
    pub fn all_passed(&self) -> bool {
        !self.has_failures()
    }

    pub fn failure_count(&self) -> usize {
        self.results.iter().filter(|r| r.is_failure()).count()
    }

    pub fn skipped_count(&self) -> usize {
        self.results.iter().filter(|r| r.skipped).count()
    }

    /// Render a fixed-width console summary table.
    pub fn format_table(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(
            out,
            "\nPerf Budgets ({}, scale = {:.2}x):",
            self.bench, self.scale
        );
        let _ = writeln!(
            out,
            "{:<48} | {:>14} | {:>18} | Status",
            "Budget", "Measured", "Limit"
        );
        let _ = writeln!(out, "{:-<48}-+-{:-<14}-+-{:-<18}-+-{:-<22}", "", "", "", "");
        for r in &self.results {
            let measured_str = r
                .measured
                .map(|v| format!("{v:.2} {}", r.budget.unit))
                .unwrap_or_else(|| "N/A".to_string());
            let limit_str = if (r.scale - 1.0).abs() > 1e-6 {
                format!("{:.2} {} ({:.2}x)", r.effective_limit, r.budget.unit, r.scale)
            } else {
                format!("{:.2} {}", r.effective_limit, r.budget.unit)
            };
            let status = r.status_label();
            let _ = writeln!(
                out,
                "{:<48} | {:>14} | {:>18} | {}",
                r.budget.name, measured_str, limit_str, status
            );
        }
        out
    }

    /// Render a GitHub-flavored Markdown summary table for `$GITHUB_STEP_SUMMARY`.
    pub fn format_markdown(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(
            out,
            "### Performance Budgets: `{}` (scale `{:.2}x`)\n",
            self.bench, self.scale
        );
        let _ = writeln!(out, "| Budget | Measured | Limit | Status |");
        let _ = writeln!(out, "| --- | ---: | ---: | --- |");
        for r in &self.results {
            let measured_str = r
                .measured
                .map(|v| format!("{v:.2} {}", r.budget.unit))
                .unwrap_or_else(|| "N/A".to_string());
            let limit_str = format!("{:.2} {}", r.effective_limit, r.budget.unit);
            let _ = writeln!(
                out,
                "| {} | {} | {} | {} |",
                r.budget.name,
                measured_str,
                limit_str,
                r.status_label()
            );
        }
        let _ = writeln!(out);
        out
    }

    pub fn print_table(&self) {
        print!("{}", self.format_table());
    }

    pub fn json_output_path(&self) -> PathBuf {
        resolve_perf_budgets_dir().join(format!("{}.json", self.bench))
    }

    /// Serialize the full report as pretty JSON to `path`, creating parent directories.
    pub fn write_json_to(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(self).map_err(std::io::Error::other)?;
        fs::write(path, format!("{json}\n"))
    }

    /// Append the Markdown summary table to `path`, creating parent directories if needed.
    pub fn append_markdown_to(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent)?;
        }
        let mut file = OpenOptions::new().create(true).append(true).open(path)?;
        file.write_all(self.format_markdown().as_bytes())
    }

    /// Print the table, write JSON, update `$GITHUB_STEP_SUMMARY` if set, and check failures.
    pub fn emit_and_check(&self) -> Result<(), String> {
        self.print_table();
        let json_path = self.json_output_path();
        if let Err(err) = self.write_json_to(&json_path) {
            return Err(format!(
                "Failed to write budget JSON report to {}: {err}",
                json_path.display()
            ));
        }
        println!("Wrote performance budget JSON: {}", json_path.display());

        if let Some(summary_path) = std::env::var_os("GITHUB_STEP_SUMMARY").filter(|v| !v.is_empty())
        {
            let summary_path = PathBuf::from(summary_path);
            if let Err(err) = self.append_markdown_to(&summary_path) {
                return Err(format!(
                    "Failed to append Markdown summary to {}: {err}",
                    summary_path.display()
                ));
            }
        }

        if self.has_failures() {
            Err(format!(
                "{} performance budget(s) failed in {}",
                self.failure_count(),
                self.bench
            ))
        } else {
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_benchmark_stats_empty_and_ops_per_sec() {
        let empty = BenchmarkStats::new("empty", vec![]);
        assert_eq!(empty.min(), Duration::ZERO);
        assert_eq!(empty.max(), Duration::ZERO);
        assert_eq!(empty.mean(), Duration::ZERO);
        assert_eq!(empty.percentile(95.0), Duration::ZERO);
        assert_eq!(empty.ops_per_sec(), 0.0);

        let stats = BenchmarkStats::new(
            "latency",
            vec![
                Duration::from_millis(20),
                Duration::from_millis(10),
                Duration::from_millis(30),
            ],
        );
        assert_eq!(stats.min(), Duration::from_millis(10));
        assert_eq!(stats.max(), Duration::from_millis(30));
        assert_eq!(stats.mean(), Duration::from_millis(20));
        assert_eq!(stats.percentile(50.0), Duration::from_millis(20));
        assert!((stats.ops_per_sec() - 50.0).abs() < 1e-6);
    }

    #[test]
    fn test_parse_proc_status_bytes_units() {
        let sample = "\
Name:\trustcode
VmSize:\t  512000 kB
VmRSS:\t  123456 kB
RssAnon:\t  64 mB
";
        assert_eq!(
            parse_proc_status_bytes(sample, "VmRSS"),
            Some(123_456 * 1024)
        );
        assert_eq!(
            parse_proc_status_bytes(sample, "VmSize"),
            Some(512_000 * 1024)
        );
        assert_eq!(
            parse_proc_status_bytes(sample, "RssAnon"),
            Some(64 * 1024 * 1024)
        );
        assert_eq!(parse_proc_status_bytes(sample, "MissingField"), None);
    }

    #[test]
    fn test_parse_budget_scale_validation() {
        assert!((parse_budget_scale(None) - 1.0).abs() < 1e-9);
        assert!((parse_budget_scale(Some(" 2.5 ")) - 2.5).abs() < 1e-9);
        assert!((parse_budget_scale(Some("0")) - 1.0).abs() < 1e-9);
        assert!((parse_budget_scale(Some("-1.5")) - 1.0).abs() < 1e-9);
        assert!((parse_budget_scale(Some("NaN")) - 1.0).abs() < 1e-9);
        assert!((parse_budget_scale(Some("inf")) - 1.0).abs() < 1e-9);
        assert!((parse_budget_scale(Some("bogus")) - 1.0).abs() < 1e-9);
    }

    #[test]
    fn test_budget_report_pass_fail_skip_and_scale() {
        let mut report = BudgetReport::with_scale("unit_test_bench", 1.5);
        report.record_duration_ms("keystroke_p95", 3.0, Some(Duration::from_micros(4200)));
        report.record_duration_ms("cold_start", 10.0, Some(Duration::from_millis(20)));
        report.record_bytes_mb("idle_rss", 120.0, None);

        assert_eq!(report.results().len(), 3);
        // 4.2 ms <= 3.0 * 1.5 (4.5 ms) => PASS
        assert!(report.results()[0].passed);
        assert!(!report.results()[0].skipped);
        assert!((report.results()[0].effective_limit - 4.5).abs() < 1e-9);

        // 20.0 ms > 10.0 * 1.5 (15.0 ms) => FAIL
        assert!(!report.results()[1].passed);
        assert!(report.results()[1].is_failure());

        // None => skipped (unsupported), not counted as a failure
        assert!(report.results()[2].skipped);
        assert!(!report.results()[2].is_failure());
        assert_eq!(report.results()[2].status_label(), "skipped (unsupported)");

        assert!(report.has_failures());
        assert!(!report.all_passed());
        assert_eq!(report.failure_count(), 1);
        assert_eq!(report.skipped_count(), 1);

        let table = report.format_table();
        assert!(table.contains("keystroke_p95"));
        assert!(table.contains("PASS"));
        assert!(table.contains("FAIL"));
        assert!(table.contains("skipped (unsupported)"));

        let md = report.format_markdown();
        assert!(md.contains("| keystroke_p95 |"));
        assert!(md.contains("| skipped (unsupported) |"));
    }

    #[test]
    fn test_budget_report_json_and_markdown_file_output() {
        let temp_root = std::env::temp_dir().join(format!(
            "rustcode-budget-model-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&temp_root);

        let mut report = BudgetReport::with_scale("smoke", 1.0);
        report.record(PerfBudget::new("frame_p95", 8.33, "ms"), Some(2.5));
        assert!(report.all_passed());

        let json_path = temp_root.join("perf-budgets").join("smoke.json");
        report.write_json_to(&json_path).expect("write json");
        let parsed: BudgetReport =
            serde_json::from_str(&fs::read_to_string(&json_path).expect("read json"))
                .expect("deserialize json");
        assert_eq!(parsed, report);

        let md_path = temp_root.join("summary.md");
        report.append_markdown_to(&md_path).expect("write md 1");
        report.append_markdown_to(&md_path).expect("write md 2");
        let md_contents = fs::read_to_string(&md_path).expect("read md");
        assert_eq!(md_contents.matches("| frame_p95 |").count(), 2);

        let _ = fs::remove_dir_all(&temp_root);
    }

    #[test]
    fn test_resolve_perf_budgets_dir_from_candidates() {
        let from_env = resolve_perf_budgets_dir_from(
            Some(OsStr::new("/workspace/custom-target")),
            Some(Path::new("/other/target/release/deps/bench-123")),
        );
        assert_eq!(from_env, PathBuf::from("/workspace/custom-target/perf-budgets"));

        let from_exe = resolve_perf_budgets_dir_from(
            None,
            Some(Path::new("/repo/target/release/deps/perf_budgets-abc")),
        );
        assert_eq!(from_exe, PathBuf::from("/repo/target/perf-budgets"));

        let from_target_triple_exe = resolve_perf_budgets_dir_from(
            None,
            Some(Path::new(
                "/repo/target/x86_64-unknown-linux-gnu/release/deps/soak-abc",
            )),
        );
        assert_eq!(
            from_target_triple_exe,
            PathBuf::from("/repo/target/perf-budgets")
        );

        let from_build_dir_exe = resolve_perf_budgets_dir_from(
            None,
            Some(Path::new(
                "/repo/target/release/build/rustcode-app/49179fdff0f68a66/out/perf_budgets-49179fdff0f68a66",
            )),
        );
        assert_eq!(from_build_dir_exe, PathBuf::from("/repo/target/perf-budgets"));

        let from_renamed_build_dir_exe = resolve_perf_budgets_dir_from(
            None,
            Some(Path::new(
                "/repo/out-artifacts/release/build/rustcode-app/49179fdff0f68a66/out/perf_budgets-49179fdff0f68a66",
            )),
        );
        assert_eq!(
            from_renamed_build_dir_exe,
            PathBuf::from("/repo/out-artifacts/perf-budgets")
        );

        let fallback = resolve_perf_budgets_dir_from(None, None);
        assert_eq!(fallback, PathBuf::from("target/perf-budgets"));
    }

    #[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
    #[test]
    fn test_current_rss_bytes_reports_nonzero_on_supported_os() {
        let rss = current_rss_bytes().expect("supported OS should return Some RSS");
        assert!(rss > 0, "process RSS must be non-zero");
    }
}
