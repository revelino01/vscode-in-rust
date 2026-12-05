//! Process-level panic crash reporting (`<user data>/crashes/<timestamp>.txt` +
//! structured symbolicated `<timestamp>.json`), secret redaction, bounded crash-dump
//! rotation, optional out-of-process crash helper notification, and startup recovery.

use parking_lot::Mutex;
use rustcode_platform::backups::BackupService;
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::panic::PanicHookInfo;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Once, OnceLock, Weak};
use std::time::{SystemTime, UNIX_EPOCH};

const ACK_INDEX_FILE: &str = ".acknowledged.json";

/// Maximum number of crash reports retained in `crashes_dir` after rotation.
pub const DEFAULT_MAX_CRASH_REPORTS: usize = 20;

/// Environment variable passed to an out-of-process crash helper with the JSON report path.
pub const ENV_CRASH_REPORT_JSON: &str = "RUSTCODE_CRASH_REPORT_JSON";
/// Environment variable passed to an out-of-process crash helper with the text report path.
pub const ENV_CRASH_REPORT_TXT: &str = "RUSTCODE_CRASH_REPORT_TXT";
/// Environment variable passed to an out-of-process crash helper with the crashed PID.
pub const ENV_CRASH_PID: &str = "RUSTCODE_CRASH_PID";

static PANIC_HOOK_ONCE: Once = Once::new();
static ACTIVE_CRASH_TARGET: OnceLock<Mutex<Option<CrashHookTarget>>> = OnceLock::new();
static OOP_CRASH_HELPER: OnceLock<Mutex<Option<OutOfProcessCrashHelper>>> = OnceLock::new();
static TMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(1);

thread_local! {
    #[allow(clippy::missing_const_for_thread_local)]
    static THREAD_CRASH_TARGET: RefCell<Option<CrashHookTarget>> = const { RefCell::new(None) };
}

/// Optional out-of-process watcher / uploader helper invoked when a crash dump is written.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutOfProcessCrashHelper {
    pub program: PathBuf,
    #[serde(default)]
    pub args: Vec<String>,
}

/// Parsed stack frame extracted from `std::backtrace::Backtrace::force_capture()`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BacktraceFrame {
    pub index: usize,
    pub symbol: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
}

/// Non-sensitive process, OS, and build metadata embedded in each structured crash dump.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CrashProcessMetadata {
    pub version: String,
    pub os: String,
    pub arch: String,
    pub pid: u32,
    pub cpu_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executable_name: Option<String>,
}

impl CrashProcessMetadata {
    pub fn current() -> Self {
        Self::for_pid(std::process::id())
    }

    pub fn for_pid(pid: u32) -> Self {
        let executable_name = std::env::current_exe()
            .ok()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()));
        let cpu_count = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1);
        Self {
            version: env!("CARGO_PKG_VERSION").to_string(),
            os: std::env::consts::OS.to_string(),
            arch: std::env::consts::ARCH.to_string(),
            pid,
            cpu_count,
            executable_name,
        }
    }
}

/// Structured, secret-redacted, symbolicated JSON crash dump written alongside `.txt`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StructuredCrashReport {
    pub schema_version: u32,
    pub kind: String,
    pub timestamp_secs: u64,
    pub process: CrashProcessMetadata,
    pub thread: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
    pub message: String,
    pub backups_flushed: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signal: Option<i32>,
    pub frames: Vec<BacktraceFrame>,
}

#[derive(Clone)]
struct CrashHookTarget {
    crashes_dir: PathBuf,
    backup_service: Arc<BackupService>,
    extra_backup_services: Vec<Weak<BackupService>>,
    max_reports: usize,
}

impl CrashHookTarget {
    fn all_live_backup_services(&self) -> Vec<Arc<BackupService>> {
        let mut out = vec![Arc::clone(&self.backup_service)];
        for weak in &self.extra_backup_services {
            if let Some(svc) = weak.upgrade() {
                if !out.iter().any(|existing| Arc::ptr_eq(existing, &svc)) {
                    out.push(svc);
                }
            }
        }
        out
    }
}

/// Thread-local RAII crash target override so parallel tests exercising
/// `std::panic::set_hook` never race on process-global state.
pub struct ScopedCrashTargetGuard {
    prev: Option<CrashHookTarget>,
}

impl ScopedCrashTargetGuard {
    pub fn enter(crashes_dir: PathBuf, backup_service: Arc<BackupService>) -> Self {
        Self::enter_with_services(crashes_dir, backup_service, &[])
    }

    pub fn enter_with_services(
        crashes_dir: PathBuf,
        backup_service: Arc<BackupService>,
        extra: &[Arc<BackupService>],
    ) -> Self {
        ensure_panic_hook_installed();
        let prev = THREAD_CRASH_TARGET.with(|slot| {
            slot.borrow_mut().replace(CrashHookTarget {
                crashes_dir,
                backup_service,
                extra_backup_services: extra.iter().map(Arc::downgrade).collect(),
                max_reports: DEFAULT_MAX_CRASH_REPORTS,
            })
        });
        Self { prev }
    }
}

impl Drop for ScopedCrashTargetGuard {
    fn drop(&mut self) {
        let prev = self.prev.take();
        THREAD_CRASH_TARGET.with(|slot| {
            *slot.borrow_mut() = prev;
        });
    }
}

/// Metadata describing an unacknowledged crash report found on startup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CrashReportInfo {
    pub path: PathBuf,
    pub file_name: String,
    pub timestamp_secs: u64,
    pub summary: String,
}

impl CrashReportInfo {
    /// Sibling structured JSON report path (`<timestamp>.json`) if present.
    pub fn json_report_path(&self) -> Option<PathBuf> {
        let json_path = self.path.with_extension("json");
        json_path.is_file().then_some(json_path)
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct AcknowledgedCrashesFile {
    #[serde(default)]
    acknowledged: Vec<String>,
}

fn active_target_lock() -> &'static Mutex<Option<CrashHookTarget>> {
    ACTIVE_CRASH_TARGET.get_or_init(|| Mutex::new(None))
}

fn oop_helper_lock() -> &'static Mutex<Option<OutOfProcessCrashHelper>> {
    OOP_CRASH_HELPER.get_or_init(|| Mutex::new(None))
}

/// Register (or clear) an out-of-process crash helper command spawned best-effort whenever a
/// panic crash dump is captured.
pub fn set_out_of_process_crash_helper(helper: Option<OutOfProcessCrashHelper>) {
    *oop_helper_lock().lock() = helper;
}

/// Spawn `helper` detached, notifying it of the written `.json` and `.txt` crash reports via
/// environment variables (no secret contents are placed on argv or env).
#[allow(clippy::zombie_processes)]
pub fn invoke_out_of_process_crash_helper(
    helper: &OutOfProcessCrashHelper,
    json_report_path: &Path,
    txt_report_path: &Path,
    crashed_pid: u32,
) -> std::io::Result<()> {
    std::process::Command::new(&helper.program)
        .args(&helper.args)
        .env(ENV_CRASH_REPORT_JSON, json_report_path)
        .env(ENV_CRASH_REPORT_TXT, txt_report_path)
        .env(ENV_CRASH_PID, crashed_pid.to_string())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map(|_| ())
}

fn ensure_panic_hook_installed() {
    PANIC_HOOK_ONCE.call_once(|| {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let target = THREAD_CRASH_TARGET
                .with(|slot| slot.try_borrow().ok().and_then(|b| b.clone()))
                .or_else(|| {
                    ACTIVE_CRASH_TARGET
                        .get()
                        .and_then(|m| m.try_lock())
                        .and_then(|g| g.clone())
                });
            if let Some(t) = target {
                let services = t.all_live_backup_services();
                let refs: Vec<&BackupService> = services.iter().map(Arc::as_ref).collect();
                if let Ok(txt_path) =
                    handle_panic_info_for_services_with_limit(&t.crashes_dir, &refs, info, t.max_reports)
                {
                    if let Some(helper) = OOP_CRASH_HELPER
                        .get()
                        .and_then(|m| m.try_lock())
                        .and_then(|g| g.clone())
                    {
                        let json_path = txt_path.with_extension("json");
                        let _ = invoke_out_of_process_crash_helper(
                            &helper,
                            &json_path,
                            &txt_path,
                            std::process::id(),
                        );
                    }
                }
            }
            prev(info);
        }));
    });
}

/// Install the panic crash recovery hook once (chaining the previous panic hook)
/// and point it at the current `crashes_dir` + `backup_service`.
pub fn install_panic_hook(crashes_dir: PathBuf, backup_service: Arc<BackupService>) {
    *active_target_lock().lock() = Some(CrashHookTarget {
        crashes_dir,
        backup_service,
        extra_backup_services: Vec::new(),
        max_reports: DEFAULT_MAX_CRASH_REPORTS,
    });
    ensure_panic_hook_installed();
}

/// Register an additional window's `BackupService` so panics flush every open window's dirty buffers.
pub fn register_crash_backup_service(backup_service: &Arc<BackupService>) {
    let mut guard = active_target_lock().lock();
    let Some(target) = guard.as_mut() else {
        return;
    };
    if Arc::ptr_eq(&target.backup_service, backup_service) {
        return;
    }
    target
        .extra_backup_services
        .retain(|w| w.strong_count() > 0);
    if !target
        .extra_backup_services
        .iter()
        .any(|w| w.upgrade().is_some_and(|svc| Arc::ptr_eq(&svc, backup_service)))
    {
        target
            .extra_backup_services
            .push(Arc::downgrade(backup_service));
    }
}

/// Unregister a closed window's `BackupService` from the crash hook target.
pub fn unregister_crash_backup_service(backup_service: &Arc<BackupService>) {
    if let Some(lock) = ACTIVE_CRASH_TARGET.get() {
        let mut guard = lock.lock();
        if let Some(target) = guard.as_mut() {
            target.extra_backup_services.retain(|w| {
                w.upgrade()
                    .is_some_and(|svc| !Arc::ptr_eq(&svc, backup_service))
            });
        }
    }
}

/// Clear the active crash hook target on clean shutdown so subsequent test
/// runs in the same process do not write unrelated crash artifacts.
pub fn clear_panic_hook_target() {
    if let Some(lock) = ACTIVE_CRASH_TARGET.get() {
        *lock.lock() = None;
    }
}

/// Install a standalone `std::panic::set_hook` wrapper around a caller-provided
/// target that always chains the previous hook (useful in isolated subprocess/E2E tests).
pub fn install_chained_panic_hook_for_target(
    crashes_dir: PathBuf,
    backup_service: Arc<BackupService>,
) {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = handle_panic_info(&crashes_dir, Some(&backup_service), info);
        prev(info);
    }));
}

/// Synchronously flush pending dirty backups and write `<crashes_dir>/<timestamp>.{txt,json}`.
pub fn handle_panic_info(
    crashes_dir: &Path,
    backup_service: Option<&BackupService>,
    info: &PanicHookInfo<'_>,
) -> std::io::Result<PathBuf> {
    match backup_service {
        Some(svc) => handle_panic_info_for_services(crashes_dir, &[svc], info),
        None => handle_panic_info_for_services(crashes_dir, &[], info),
    }
}

/// Synchronously flush pending dirty backups across all open windows and write
/// `<crashes_dir>/<timestamp>.{txt,json}` with bounded rotation.
pub fn handle_panic_info_for_services(
    crashes_dir: &Path,
    backup_services: &[&BackupService],
    info: &PanicHookInfo<'_>,
) -> std::io::Result<PathBuf> {
    handle_panic_info_for_services_with_limit(
        crashes_dir,
        backup_services,
        info,
        DEFAULT_MAX_CRASH_REPORTS,
    )
}

fn handle_panic_info_for_services_with_limit(
    crashes_dir: &Path,
    backup_services: &[&BackupService],
    info: &PanicHookInfo<'_>,
    max_reports: usize,
) -> std::io::Result<PathBuf> {
    let flushed_backups: usize = backup_services
        .iter()
        .map(|svc| svc.flush_all_try_lock())
        .sum();
    let message = panic_payload_message(info);
    let location = info
        .location()
        .map(|loc| format!("{}:{}:{}", loc.file(), loc.line(), loc.column()));
    let thread = std::thread::current();
    let thread_desc = format!(
        "{} ({:?})",
        thread.name().unwrap_or("<unnamed>"),
        thread.id()
    );
    let backtrace = std::backtrace::Backtrace::force_capture();
    let path = write_crash_report_file(
        crashes_dir,
        &thread_desc,
        &message,
        location.as_deref(),
        flushed_backups,
        &backtrace.to_string(),
    )?;
    let _ = rotate_crash_dumps(crashes_dir, max_reports);
    Ok(path)
}

/// Write a crash report captured by an out-of-process supervisor watching a child process that
/// terminated abnormally (e.g. `SIGSEGV`, `SIGABRT`, or non-zero crash exit code).
/// Returns `(txt_path, json_path)`.
pub fn write_external_crash_dump(
    crashes_dir: &Path,
    crashed_pid: u32,
    exit_code: Option<i32>,
    signal: Option<i32>,
    reason: &str,
    frames: Vec<BacktraceFrame>,
) -> std::io::Result<(PathBuf, PathBuf)> {
    let now_secs = current_epoch_secs();
    let safe_reason = redact_sensitive_text(reason);
    let safe_frames: Vec<BacktraceFrame> = frames
        .into_iter()
        .map(|f| BacktraceFrame {
            index: f.index,
            symbol: redact_sensitive_text(&f.symbol),
            location: f.location.map(|l| redact_sensitive_text(&l)),
        })
        .collect();
    let report = StructuredCrashReport {
        schema_version: 1,
        kind: "out-of-process".to_string(),
        timestamp_secs: now_secs,
        process: CrashProcessMetadata::for_pid(crashed_pid),
        thread: "<external-watcher>".to_string(),
        location: None,
        message: safe_reason,
        backups_flushed: 0,
        exit_code,
        signal,
        frames: safe_frames,
    };
    let mut bt_lines = Vec::with_capacity(report.frames.len());
    for frame in &report.frames {
        match &frame.location {
            Some(loc) => bt_lines.push(format!("{:>4}: {}\n             at {}", frame.index, frame.symbol, loc)),
            None => bt_lines.push(format!("{:>4}: {}", frame.index, frame.symbol)),
        }
    }
    let txt_path = write_crash_report_pair(crashes_dir, &report, &bt_lines.join("\n"))?;
    let json_path = txt_path.with_extension("json");
    let _ = rotate_crash_dumps(crashes_dir, DEFAULT_MAX_CRASH_REPORTS);
    Ok((txt_path, json_path))
}

/// Read and deserialize a structured `<timestamp>.json` crash dump.
pub fn read_structured_crash_report(path: &Path) -> std::io::Result<StructuredCrashReport> {
    let raw = fs::read_to_string(path)?;
    serde_json::from_str(&raw).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
}

/// Parse Rust's `std::backtrace::Backtrace` string format into structured symbol frames.
pub fn parse_backtrace_frames(backtrace_text: &str) -> Vec<BacktraceFrame> {
    let mut frames: Vec<BacktraceFrame> = Vec::new();
    for line in backtrace_text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(loc) = trimmed.strip_prefix("at ") {
            if let Some(last) = frames.last_mut() {
                if last.location.is_none() {
                    last.location = Some(redact_sensitive_text(loc.trim()));
                    continue;
                }
            }
        }
        if let Some((idx_part, sym_part)) = trimmed.split_once(':') {
            let idx_str = idx_part.trim();
            if !idx_str.is_empty() && idx_str.bytes().all(|b| b.is_ascii_digit()) {
                if let Ok(index) = idx_str.parse::<usize>() {
                    frames.push(BacktraceFrame {
                        index,
                        symbol: redact_sensitive_text(sym_part.trim()),
                        location: None,
                    });
                }
            }
        }
    }
    frames
}

/// Redact common credential/token formats from panic messages and backtrace lines so crash
/// dumps never leak secrets on disk.
pub fn redact_sensitive_text(input: &str) -> String {
    let mut out = redact_url_userinfo(input);
    for prefix in [
        "ghp_",
        "gho_",
        "ghu_",
        "ghs_",
        "github_pat_",
        "glpat-",
        "xoxb-",
        "xoxp-",
        "sk-",
        "AIza",
        "RCSEC1:",
        "AKIA",
    ] {
        out = redact_token_prefix(&out, prefix);
    }
    out = redact_bearer_tokens(&out);
    for key in [
        "password",
        "passwd",
        "secret",
        "api_key",
        "apikey",
        "access_token",
        "refresh_token",
        "auth_token",
        "client_secret",
        "private_key",
        "connection_token",
        "authorization",
        "token",
    ] {
        out = redact_key_value_case_insensitive(&out, key);
    }
    out
}

fn is_token_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'+' | b'/' | b'=')
}

fn redact_token_prefix(input: &str, prefix: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(pos) = rest.find(prefix) {
        out.push_str(&rest[..pos]);
        let after = &rest[pos + prefix.len()..];
        let tok_len = after
            .bytes()
            .take_while(|&b| is_token_char(b))
            .count();
        if tok_len >= 4 {
            out.push_str("[REDACTED]");
            rest = &after[tok_len..];
        } else {
            out.push_str(prefix);
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

fn redact_bearer_tokens(input: &str) -> String {
    let lower = input.to_ascii_lowercase();
    let needle = "bearer ";
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0;
    while let Some(rel) = lower[cursor..].find(needle) {
        let start = cursor + rel;
        let val_start = start + needle.len();
        out.push_str(&input[cursor..val_start]);
        let val_len = input[val_start..]
            .bytes()
            .take_while(|&b| is_token_char(b))
            .count();
        if val_len > 0 {
            out.push_str("[REDACTED]");
            cursor = val_start + val_len;
        } else {
            cursor = val_start;
        }
    }
    out.push_str(&input[cursor..]);
    out
}

fn redact_url_userinfo(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0;
    while let Some(rel) = input[cursor..].find("://") {
        let scheme_end = cursor + rel + 3;
        out.push_str(&input[cursor..scheme_end]);
        let rest = &input[scheme_end..];
        let auth_end = rest
            .find(|c: char| c.is_whitespace() || matches!(c, '/' | '?' | '#' | '"' | '\''))
            .unwrap_or(rest.len());
        let auth = &rest[..auth_end];
        if let Some(at_pos) = auth.rfind('@') {
            if auth[..at_pos].contains(':') {
                out.push_str("[REDACTED]@");
                out.push_str(&auth[at_pos + 1..]);
                cursor = scheme_end + auth_end;
                continue;
            }
        }
        cursor = scheme_end;
    }
    out.push_str(&input[cursor..]);
    out
}

fn redact_key_value_case_insensitive(input: &str, key: &str) -> String {
    let lower = input.to_ascii_lowercase();
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0;
    while let Some(rel) = lower[cursor..].find(key) {
        let start = cursor + rel;
        let boundary_before = start == 0 || !bytes[start - 1].is_ascii_alphanumeric();
        let after_key = start + key.len();
        if !boundary_before || after_key >= bytes.len() {
            out.push_str(&input[cursor..after_key]);
            cursor = after_key;
            continue;
        }
        // Optional closing quote around JSON keys (`"password": "..."`).
        let mut p = after_key;
        if p < bytes.len() && (bytes[p] == b'"' || bytes[p] == b'\'') {
            p += 1;
        }
        while p < bytes.len() && bytes[p] == b' ' {
            p += 1;
        }
        if p >= bytes.len() || (bytes[p] != b'=' && bytes[p] != b':') {
            out.push_str(&input[cursor..after_key]);
            cursor = after_key;
            continue;
        }
        p += 1;
        while p < bytes.len() && bytes[p] == b' ' {
            p += 1;
        }
        if p >= bytes.len() {
            out.push_str(&input[cursor..p]);
            cursor = p;
            continue;
        }
        if bytes[p] == b'"' || bytes[p] == b'\'' {
            let quote = bytes[p];
            let val_start = p + 1;
            if let Some(q_rel) = input[val_start..].find(quote as char) {
                out.push_str(&input[cursor..val_start]);
                out.push_str("[REDACTED]");
                out.push(quote as char);
                cursor = val_start + q_rel + 1;
                continue;
            }
        }
        let val_len = input[p..]
            .bytes()
            .take_while(|&b| !b.is_ascii_whitespace() && !matches!(b, b',' | b';' | b')' | b']' | b'}' | b'&' | b'"' | b'\''))
            .count();
        if val_len > 0 && &input[p..p + val_len] != "[REDACTED]" {
            out.push_str(&input[cursor..p]);
            out.push_str("[REDACTED]");
            cursor = p + val_len;
        } else {
            out.push_str(&input[cursor..p]);
            cursor = p;
        }
    }
    out.push_str(&input[cursor..]);
    out
}

fn atomic_write_restricted(dir: &Path, target: &Path, data: &[u8]) -> std::io::Result<()> {
    let seq = TMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let fname = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("crash");
    let tmp = dir.join(format!(".{fname}.tmp.{}.{seq}", std::process::id()));
    let write_res = (|| -> std::io::Result<()> {
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts.open(&tmp)?;
        file.write_all(data)?;
        file.sync_all()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
        }
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    match fs::rename(&tmp, target) {
        Ok(()) => Ok(()),
        Err(err) => {
            if target.exists() {
                let _ = fs::remove_file(target);
                if fs::rename(&tmp, target).is_ok() {
                    return Ok(());
                }
            }
            let _ = fs::remove_file(&tmp);
            Err(err)
        }
    }
}

fn write_crash_report_file(
    crashes_dir: &Path,
    thread_desc: &str,
    message: &str,
    location: Option<&str>,
    flushed_backups: usize,
    backtrace_text: &str,
) -> std::io::Result<PathBuf> {
    let now_secs = current_epoch_secs();
    let safe_message = redact_sensitive_text(message);
    let safe_location = location.map(redact_sensitive_text);
    let safe_bt = redact_sensitive_text(backtrace_text);
    let frames = parse_backtrace_frames(&safe_bt);
    let report = StructuredCrashReport {
        schema_version: 1,
        kind: "panic".to_string(),
        timestamp_secs: now_secs,
        process: CrashProcessMetadata::current(),
        thread: redact_sensitive_text(thread_desc),
        location: safe_location,
        message: safe_message,
        backups_flushed: flushed_backups,
        exit_code: None,
        signal: None,
        frames,
    };
    write_crash_report_pair(crashes_dir, &report, &safe_bt)
}

fn write_crash_report_pair(
    crashes_dir: &Path,
    report: &StructuredCrashReport,
    safe_bt: &str,
) -> std::io::Result<PathBuf> {
    fs::create_dir_all(crashes_dir)?;
    let content = format!(
        "RustCode Crash Report\n\
         RustCode Version: {version}\n\
         OS: {os} ({arch})\n\
         PID: {pid}\n\
         Timestamp (UNIX): {ts}\n\
         Thread: {thread}\n\
         Location: {loc}\n\
         Message: {msg}\n\
         Backups Flushed: {flushed}\n\
         \n\
         Backtrace:\n\
         {bt}\n",
        version = report.process.version,
        os = report.process.os,
        arch = report.process.arch,
        pid = report.process.pid,
        ts = report.timestamp_secs,
        thread = report.thread,
        loc = report.location.as_deref().unwrap_or("<unknown>"),
        msg = report.message,
        flushed = report.backups_flushed,
        bt = safe_bt,
    );
    let json_bytes = serde_json::to_vec_pretty(report).map_err(std::io::Error::other)?;

    let mut attempt = 0u32;
    loop {
        let stem = if attempt == 0 {
            format!("{}", report.timestamp_secs)
        } else {
            format!("{}-{attempt}", report.timestamp_secs)
        };
        let txt_path = crashes_dir.join(format!("{stem}.txt"));
        let json_path = crashes_dir.join(format!("{stem}.json"));
        // Reserve the unique stem atomically via `create_new` before replacing with synced content.
        match OpenOptions::new().write(true).create_new(true).open(&txt_path) {
            Ok(mut file) => {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = fs::set_permissions(&txt_path, fs::Permissions::from_mode(0o600));
                }
                file.write_all(content.as_bytes())?;
                file.sync_all()?;
                drop(file);
                let _ = atomic_write_restricted(crashes_dir, &json_path, &json_bytes);
                return Ok(txt_path);
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists && attempt < 10_000 => {
                attempt += 1;
            }
            Err(err) => return Err(err),
        }
    }
}

/// Retain at most `max_keep` newest crash report pairs (`.txt` + `.json`) in `crashes_dir`,
/// removing the oldest excess files and returning how many files were deleted.
pub fn rotate_crash_dumps(crashes_dir: &Path, max_keep: usize) -> std::io::Result<usize> {
    let read_dir = match fs::read_dir(crashes_dir) {
        Ok(rd) => rd,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(err) => return Err(err),
    };
    let mut groups: BTreeMap<(u64, u32, String), Vec<PathBuf>> = BTreeMap::new();
    for entry in read_dir.flatten() {
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.file_type().is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name.starts_with('.') {
            continue;
        }
        let Some(stem) = name
            .strip_suffix(".txt")
            .or_else(|| name.strip_suffix(".json"))
        else {
            continue;
        };
        let sort_key = parse_stem_sort_key(stem);
        groups.entry(sort_key).or_default().push(path);
    }

    if groups.len() <= max_keep {
        return Ok(0);
    }
    let to_remove = groups.len() - max_keep;
    let mut removed_files = 0usize;
    let mut removed_names = HashSet::new();
    for (_key, paths) in groups.into_iter().take(to_remove) {
        for p in paths {
            if let Some(fname) = p.file_name().and_then(|n| n.to_str()) {
                removed_names.insert(fname.to_string());
            }
            if fs::remove_file(&p).is_ok() {
                removed_files += 1;
            }
        }
    }
    if !removed_names.is_empty() {
        let mut ack = read_acknowledged_set(crashes_dir);
        let before = ack.len();
        ack.retain(|name| !removed_names.contains(name));
        if ack.len() != before {
            let mut list: Vec<String> = ack.into_iter().collect();
            list.sort();
            if let Ok(payload) =
                serde_json::to_vec_pretty(&AcknowledgedCrashesFile { acknowledged: list })
            {
                let _ = atomic_write_restricted(
                    crashes_dir,
                    &crashes_dir.join(ACK_INDEX_FILE),
                    &payload,
                );
            }
        }
    }
    Ok(removed_files)
}

fn parse_stem_sort_key(stem: &str) -> (u64, u32, String) {
    let (ts_str, seq_str) = stem.split_once('-').unwrap_or((stem, "0"));
    let ts = ts_str.parse::<u64>().unwrap_or(0);
    let seq = seq_str.parse::<u32>().unwrap_or(0);
    (ts, seq, stem.to_string())
}

/// Scan `crashes_dir` for `<timestamp>.txt` crash reports that have not yet been
/// acknowledged by a prior startup.
pub fn detect_unacknowledged_crashes(crashes_dir: &Path) -> Vec<CrashReportInfo> {
    let Ok(read_dir) = fs::read_dir(crashes_dir) else {
        return Vec::new();
    };
    let acknowledged = read_acknowledged_set(crashes_dir);
    let mut reports = Vec::new();
    for entry in read_dir.flatten() {
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.file_type().is_file() {
            continue;
        }
        let Some(file_name) = path.file_name().and_then(|n| n.to_str()).map(str::to_string) else {
            continue;
        };
        if file_name.starts_with('.') || !file_name.ends_with(".txt") {
            continue;
        }
        if acknowledged.contains(&file_name) {
            continue;
        }
        let timestamp_secs = parse_timestamp_from_filename(&file_name);
        let summary = fs::read_to_string(&path)
            .ok()
            .and_then(|txt| {
                txt.lines()
                    .find(|l| l.starts_with("Message:"))
                    .map(|l| l.trim().to_string())
            })
            .unwrap_or_else(|| "Unexpected application termination".to_string());
        reports.push(CrashReportInfo {
            path,
            file_name,
            timestamp_secs,
            summary,
        });
    }
    reports.sort_by(|a, b| {
        a.timestamp_secs
            .cmp(&b.timestamp_secs)
            .then_with(|| a.file_name.cmp(&b.file_name))
    });
    reports
}

/// Record `reports` as acknowledged in `crashes_dir/.acknowledged.json` while
/// leaving the crash report files intact on disk.
pub fn acknowledge_crash_reports(
    crashes_dir: &Path,
    reports: &[CrashReportInfo],
) -> std::io::Result<()> {
    if reports.is_empty() {
        return Ok(());
    }
    fs::create_dir_all(crashes_dir)?;
    let mut acknowledged = read_acknowledged_set(crashes_dir);
    for report in reports {
        acknowledged.insert(report.file_name.clone());
    }
    let mut list: Vec<String> = acknowledged.into_iter().collect();
    list.sort();
    let payload = serde_json::to_vec_pretty(&AcknowledgedCrashesFile { acknowledged: list })
        .map_err(std::io::Error::other)?;
    atomic_write_restricted(crashes_dir, &crashes_dir.join(ACK_INDEX_FILE), &payload)
}

fn read_acknowledged_set(crashes_dir: &Path) -> HashSet<String> {
    let ack_path = crashes_dir.join(ACK_INDEX_FILE);
    let Ok(raw) = fs::read_to_string(ack_path) else {
        return HashSet::new();
    };
    serde_json::from_str::<AcknowledgedCrashesFile>(&raw)
        .map(|f| f.acknowledged.into_iter().collect())
        .unwrap_or_default()
}

fn parse_timestamp_from_filename(name: &str) -> u64 {
    let stem = name.strip_suffix(".txt").unwrap_or(name);
    let first = stem.split('-').next().unwrap_or(stem);
    first.parse::<u64>().unwrap_or(0)
}

fn panic_payload_message(info: &PanicHookInfo<'_>) -> String {
    if let Some(s) = info.payload().downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = info.payload().downcast_ref::<String>() {
        s.clone()
    } else {
        "<non-string panic payload>".to_string()
    }
}

fn current_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustcode_platform::backups::BackupEntry;
    use tempfile::tempdir;

    #[test]
    fn test_crash_report_format_structured_json_and_acknowledgement() {
        let dir = tempdir().unwrap();
        let crashes_dir = dir.path().join("crashes");
        let bt = "   0: rustcode_app::editor::open\n             at src/editor.rs:12:5\n   1: std::sys::backtrace\n";
        let report_path = write_crash_report_file(
            &crashes_dir,
            "main",
            "boom in editor token=ghp_1234567890abcdef",
            Some("src/main.rs:42:7"),
            2,
            bt,
        )
        .unwrap();
        assert!(report_path.exists());
        assert_eq!(
            report_path.extension().and_then(|e| e.to_str()),
            Some("txt")
        );

        let body = fs::read_to_string(&report_path).unwrap();
        assert!(body.contains("RustCode Version:"));
        assert!(body.contains(&format!("OS: {}", std::env::consts::OS)));
        assert!(body.contains("Thread: main"));
        assert!(body.contains("Location: src/main.rs:42:7"));
        assert!(body.contains("Backups Flushed: 2"));
        assert!(body.contains("Backtrace:"));
        assert!(!body.contains("ghp_1234567890abcdef"), "secrets must be redacted");
        assert!(body.contains("[REDACTED]"));

        let detected = detect_unacknowledged_crashes(&crashes_dir);
        assert_eq!(detected.len(), 1);
        assert_eq!(detected[0].path, report_path);
        let json_path = detected[0].json_report_path().expect("companion JSON dump");
        let structured = read_structured_crash_report(&json_path).unwrap();
        assert_eq!(structured.schema_version, 1);
        assert_eq!(structured.kind, "panic");
        assert_eq!(structured.backups_flushed, 2);
        assert_eq!(structured.frames.len(), 2);
        assert_eq!(structured.frames[0].symbol, "rustcode_app::editor::open");
        assert_eq!(
            structured.frames[0].location.as_deref(),
            Some("src/editor.rs:12:5")
        );
        assert!(!structured.message.contains("ghp_1234567890abcdef"));

        acknowledge_crash_reports(&crashes_dir, &detected).unwrap();
        assert!(report_path.exists(), "Crash report file remains readable");
        assert!(detect_unacknowledged_crashes(&crashes_dir).is_empty());
    }

    #[test]
    fn test_crash_dump_secret_redaction_and_rotation() {
        let sample = "Authorization: Bearer eyJhbGciOi.test.sig https://alice:s3cr3t@git.example.com/r.git password=\"hunter2\" api_key=sk-abcdef123456 RCSEC1:AAAA";
        let redacted = redact_sensitive_text(sample);
        for leaked in [
            "eyJhbGciOi",
            "s3cr3t",
            "hunter2",
            "sk-abcdef123456",
            "RCSEC1:AAAA",
        ] {
            assert!(!redacted.contains(leaked), "leaked {leaked} in {redacted}");
        }
        assert!(redacted.contains("git.example.com/r.git"));

        let dir = tempdir().unwrap();
        let crashes_dir = dir.path().join("crashes");
        fs::create_dir_all(&crashes_dir).unwrap();
        for ts in 1000u64..1005 {
            fs::write(crashes_dir.join(format!("{ts}.txt")), "Message: boom\n").unwrap();
            fs::write(crashes_dir.join(format!("{ts}.json")), "{}").unwrap();
        }
        let deleted = rotate_crash_dumps(&crashes_dir, 2).unwrap();
        assert_eq!(deleted, 6, "3 oldest txt+json pairs deleted");
        assert!(!crashes_dir.join("1000.txt").exists());
        assert!(!crashes_dir.join("1002.json").exists());
        assert!(crashes_dir.join("1003.txt").exists());
        assert!(crashes_dir.join("1004.json").exists());

        // External watcher crash dump writes paired txt + json with exit code/signal.
        let (txt, json_p) = write_external_crash_dump(
            &crashes_dir,
            4242,
            Some(139),
            Some(11),
            "SIGSEGV in renderer",
            vec![BacktraceFrame {
                index: 0,
                symbol: "wgpu::present".to_string(),
                location: None,
            }],
        )
        .unwrap();
        assert!(txt.is_file() && json_p.is_file());
        let parsed = read_structured_crash_report(&json_p).unwrap();
        assert_eq!(parsed.kind, "out-of-process");
        assert_eq!(parsed.process.pid, 4242);
        assert_eq!(parsed.signal, Some(11));
    }

    #[test]
    fn test_install_panic_hook_flushes_backups_and_writes_report_on_unwind() {
        let dir = tempdir().unwrap();
        let crashes_dir = dir.path().join("crashes");
        let backups = Arc::new(BackupService::new(
            dir.path().join("Backups"),
            Some(dir.path()),
        ));
        backups.stage_dirty(BackupEntry {
            uri: "untitled:Untitled-1".to_string(),
            title: "Untitled-1".to_string(),
            file_path: None,
            is_untitled: true,
            encoding: "UTF-8".to_string(),
            eol: "LF".to_string(),
            version: 5,
            content: "important unsaved crash work".to_string(),
            updated_at_epoch_secs: 1_700_000_000,
        });

        let _guard = ScopedCrashTargetGuard::enter(crashes_dir.clone(), Arc::clone(&backups));
        let res = std::panic::catch_unwind(|| {
            panic!("simulated panic during editing");
        });
        assert!(res.is_err());
        drop(_guard);

        let flushed = backups.load_workspace_backups();
        assert_eq!(flushed.len(), 1);
        assert_eq!(flushed[0].content, "important unsaved crash work");

        let reports = detect_unacknowledged_crashes(&crashes_dir);
        assert_eq!(reports.len(), 1);
        let text = fs::read_to_string(&reports[0].path).unwrap();
        assert!(text.contains("simulated panic during editing"));
        assert!(text.contains("Backups Flushed: 1"));
        assert!(reports[0].json_report_path().is_some());
    }

    #[test]
    fn test_panic_hook_flushes_multiple_window_backup_services() {
        let dir = tempdir().unwrap();
        let crashes_dir = dir.path().join("crashes");
        let ws_a = dir.path().join("ws_a");
        let ws_b = dir.path().join("ws_b");
        fs::create_dir_all(&ws_a).unwrap();
        fs::create_dir_all(&ws_b).unwrap();

        let backups_a = Arc::new(BackupService::new(dir.path().join("Backups"), Some(&ws_a)));
        let backups_b = Arc::new(BackupService::new(dir.path().join("Backups"), Some(&ws_b)));

        backups_a.stage_dirty(BackupEntry {
            uri: "untitled:A-1".to_string(),
            title: "A-1".to_string(),
            file_path: None,
            is_untitled: true,
            encoding: "UTF-8".to_string(),
            eol: "LF".to_string(),
            version: 1,
            content: "window A unsaved".to_string(),
            updated_at_epoch_secs: 1_700_000_001,
        });
        backups_b.stage_dirty(BackupEntry {
            uri: "untitled:B-1".to_string(),
            title: "B-1".to_string(),
            file_path: None,
            is_untitled: true,
            encoding: "UTF-8".to_string(),
            eol: "LF".to_string(),
            version: 1,
            content: "window B unsaved".to_string(),
            updated_at_epoch_secs: 1_700_000_002,
        });

        let _guard = ScopedCrashTargetGuard::enter_with_services(
            crashes_dir.clone(),
            Arc::clone(&backups_a),
            &[Arc::clone(&backups_b)],
        );
        let res = std::panic::catch_unwind(|| {
            panic!("multi-window panic");
        });
        assert!(res.is_err());
        drop(_guard);

        let flushed_a = backups_a.load_workspace_backups();
        let flushed_b = backups_b.load_workspace_backups();
        assert_eq!(flushed_a.len(), 1);
        assert_eq!(flushed_a[0].content, "window A unsaved");
        assert_eq!(flushed_b.len(), 1);
        assert_eq!(flushed_b[0].content, "window B unsaved");

        let reports = detect_unacknowledged_crashes(&crashes_dir);
        assert_eq!(reports.len(), 1);
        let text = fs::read_to_string(&reports[0].path).unwrap();
        assert!(text.contains("Backups Flushed: 2"));
    }
}
