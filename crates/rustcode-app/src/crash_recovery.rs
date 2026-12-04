//! Process-level panic crash reporting (`<user data>/crashes/<timestamp>.txt`)
//! and startup crash detection/recovery.

use parking_lot::Mutex;
use rustcode_platform::backups::BackupService;
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::panic::PanicHookInfo;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Once, OnceLock, Weak};
use std::time::{SystemTime, UNIX_EPOCH};

const ACK_INDEX_FILE: &str = ".acknowledged.json";

static PANIC_HOOK_ONCE: Once = Once::new();
static ACTIVE_CRASH_TARGET: OnceLock<Mutex<Option<CrashHookTarget>>> = OnceLock::new();

thread_local! {
    #[allow(clippy::missing_const_for_thread_local)]
    static THREAD_CRASH_TARGET: RefCell<Option<CrashHookTarget>> = const { RefCell::new(None) };
}

#[derive(Clone)]
struct CrashHookTarget {
    crashes_dir: PathBuf,
    backup_service: Arc<BackupService>,
    extra_backup_services: Vec<Weak<BackupService>>,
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

#[derive(Debug, Default, Serialize, Deserialize)]
struct AcknowledgedCrashesFile {
    #[serde(default)]
    acknowledged: Vec<String>,
}

fn active_target_lock() -> &'static Mutex<Option<CrashHookTarget>> {
    ACTIVE_CRASH_TARGET.get_or_init(|| Mutex::new(None))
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
                let _ = handle_panic_info_for_services(&t.crashes_dir, &refs, info);
            }
            prev(info);
        }));
    });
}

/// Install the panic crash recovery hook once (chaining the previous panic hook)
/// and point it at the current `crashes_dir` + `backup_service`.
///
/// Safe under `panic = "abort"` in release builds because both backups and the
/// crash report are flushed and `sync_all()`ed synchronously before returning
/// to the previous hook / process abort.
pub fn install_panic_hook(crashes_dir: PathBuf, backup_service: Arc<BackupService>) {
    *active_target_lock().lock() = Some(CrashHookTarget {
        crashes_dir,
        backup_service,
        extra_backup_services: Vec::new(),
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

/// Synchronously flush pending dirty backups and write `<crashes_dir>/<timestamp>.txt`.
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

/// Synchronously flush pending dirty backups across all open windows and write `<crashes_dir>/<timestamp>.txt`.
pub fn handle_panic_info_for_services(
    crashes_dir: &Path,
    backup_services: &[&BackupService],
    info: &PanicHookInfo<'_>,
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
    write_crash_report_file(
        crashes_dir,
        &thread_desc,
        &message,
        location.as_deref(),
        flushed_backups,
        &backtrace.to_string(),
    )
}

fn write_crash_report_file(
    crashes_dir: &Path,
    thread_desc: &str,
    message: &str,
    location: Option<&str>,
    flushed_backups: usize,
    backtrace_text: &str,
) -> std::io::Result<PathBuf> {
    fs::create_dir_all(crashes_dir)?;
    let now_secs = current_epoch_secs();
    let content = format!(
        "RustCode Crash Report\n\
         RustCode Version: {version}\n\
         OS: {os} ({arch})\n\
         Timestamp (UNIX): {ts}\n\
         Thread: {thread}\n\
         Location: {loc}\n\
         Message: {msg}\n\
         Backups Flushed: {flushed}\n\
         \n\
         Backtrace:\n\
         {bt}\n",
        version = env!("CARGO_PKG_VERSION"),
        os = std::env::consts::OS,
        arch = std::env::consts::ARCH,
        ts = now_secs,
        thread = thread_desc,
        loc = location.unwrap_or("<unknown>"),
        msg = message,
        flushed = flushed_backups,
        bt = backtrace_text,
    );

    let mut attempt = 0u32;
    loop {
        let name = if attempt == 0 {
            format!("{now_secs}.txt")
        } else {
            format!("{now_secs}-{attempt}.txt")
        };
        let path = crashes_dir.join(name);
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut file) => {
                file.write_all(content.as_bytes())?;
                file.sync_all()?;
                return Ok(path);
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists && attempt < 10_000 => {
                attempt += 1;
            }
            Err(err) => return Err(err),
        }
    }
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
/// leaving the `.txt` crash report files intact on disk.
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
    let target = crashes_dir.join(ACK_INDEX_FILE);
    let tmp = crashes_dir.join(format!(".acknowledged.tmp.{}", std::process::id()));
    let mut f = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&tmp)?;
    f.write_all(&payload)?;
    f.sync_all()?;
    drop(f);
    match fs::rename(&tmp, &target) {
        Ok(()) => Ok(()),
        Err(err) => {
            if target.exists() {
                let _ = fs::remove_file(&target);
                if fs::rename(&tmp, &target).is_ok() {
                    return Ok(());
                }
            }
            let _ = fs::remove_file(&tmp);
            Err(err)
        }
    }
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
    fn test_crash_report_format_and_acknowledgement() {
        let dir = tempdir().unwrap();
        let crashes_dir = dir.path().join("crashes");
        let bt = std::backtrace::Backtrace::force_capture().to_string();
        let report_path = write_crash_report_file(
            &crashes_dir,
            "main",
            "boom in editor",
            Some("src/main.rs:42:7"),
            2,
            &bt,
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
        assert!(body.contains("Message: boom in editor"));
        assert!(body.contains("Backups Flushed: 2"));
        assert!(body.contains("Backtrace:"));

        let detected = detect_unacknowledged_crashes(&crashes_dir);
        assert_eq!(detected.len(), 1);
        assert_eq!(detected[0].path, report_path);

        acknowledge_crash_reports(&crashes_dir, &detected).unwrap();
        assert!(report_path.exists(), "Crash report file remains readable");
        assert!(detect_unacknowledged_crashes(&crashes_dir).is_empty());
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
