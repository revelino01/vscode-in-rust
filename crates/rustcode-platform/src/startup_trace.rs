//! Opt-in startup timing trace.
//!
//! Set `RUSTCODE_STARTUP_TRACE=1` to print one line per startup stage to stderr: the time
//! since the process started and the memory in use at that point. Any other value is taken as
//! a file path and the lines are appended there instead (a Windows release build has no
//! console). It costs nothing when off.

use std::sync::OnceLock;
use std::time::Instant;

static START: OnceLock<Instant> = OnceLock::new();
static TARGET: OnceLock<Option<Target>> = OnceLock::new();

enum Target {
    Stderr,
    File(std::path::PathBuf),
}

fn target() -> Option<&'static Target> {
    TARGET
        .get_or_init(|| {
            let raw = std::env::var_os("RUSTCODE_STARTUP_TRACE")?;
            let text = raw.to_string_lossy();
            match text.trim() {
                "" | "0" | "false" => None,
                "1" | "true" => Some(Target::Stderr),
                _ => Some(Target::File(std::path::PathBuf::from(raw))),
            }
        })
        .as_ref()
}

/// Record the process start. Call as early as possible in `main`.
pub fn init() {
    START.get_or_init(Instant::now);
}

/// Whether `RUSTCODE_STARTUP_TRACE` asks for the trace.
pub fn enabled() -> bool {
    target().is_some()
}

/// Print one trace line for `stage` when the trace is on.
pub fn mark(stage: &str) {
    let Some(target) = target() else {
        return;
    };
    let elapsed = START.get_or_init(Instant::now).elapsed();
    let (resident, private) = memory_mib();
    let line = format!(
        "[startup] {:>7.1} ms  {stage}  (working set {resident:.0} MB, private {private:.0} MB)",
        elapsed.as_secs_f64() * 1000.0
    );
    match target {
        Target::Stderr => eprintln!("{line}"),
        Target::File(path) => {
            use std::io::Write as _;
            if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
                let _ = writeln!(file, "{line}");
            }
        }
    }
}

#[cfg(target_os = "linux")]
fn memory_mib() -> (f64, f64) {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let field = |name: &str| -> f64 {
        status
            .lines()
            .find_map(|l| l.strip_prefix(name))
            .and_then(|rest| rest.split_whitespace().next())
            .and_then(|kb| kb.parse::<f64>().ok())
            .map_or(0.0, |kb| kb / 1024.0)
    };
    (field("VmRSS:"), field("RssAnon:"))
}

#[cfg(windows)]
fn memory_mib() -> (f64, f64) {
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    let mut counters = PROCESS_MEMORY_COUNTERS_EX::default();
    let size = std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
    counters.cb = size;
    // SAFETY: `GetCurrentProcess()` is the current-process pseudo-handle and `counters` is a
    // stack struct whose `cb` holds its exact size; the EX layout starts with the base layout.
    let ok = unsafe {
        K32GetProcessMemoryInfo(
            GetCurrentProcess(),
            (&mut counters as *mut PROCESS_MEMORY_COUNTERS_EX).cast::<PROCESS_MEMORY_COUNTERS>(),
            size,
        )
    };
    if ok == 0 {
        return (0.0, 0.0);
    }
    let mib = |b: usize| b as f64 / (1024.0 * 1024.0);
    (mib(counters.WorkingSetSize), mib(counters.PrivateUsage))
}

#[cfg(not(any(target_os = "linux", windows)))]
fn memory_mib() -> (f64, f64) {
    let rss = crate::bench_support::current_rss_bytes().unwrap_or(0) as f64 / (1024.0 * 1024.0);
    (rss, rss)
}
