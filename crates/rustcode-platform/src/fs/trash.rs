//! Cross-platform OS Trash / Recycle Bin support (`files.enableTrash`).
//!
//! - **Windows:** Native Win32 `SHFileOperationW` (`FO_DELETE` + `FOF_ALLOWUNDO` + `FOF_SILENT`
//!   + `FOF_NOCONFIRMATION` + `FOF_NOERRORUI`) moving files and directories into the Windows Recycle Bin.
//! - **macOS:** Moves items into `$HOME/.Trash` with collision-safe unique naming (avoiding
//!   interactive Finder permission prompts).
//! - **Linux / Freedesktop:** Implements the Freedesktop.org Trash Specification 1.0
//!   (`$XDG_DATA_HOME/Trash/{files,info}` with RFC-3986 percent-encoded `Path=` and ISO-8601
//!   `DeletionDate=` in `.trashinfo`).
//! - **Headless / Test:** Injectable [`TrashBackend`] trait with [`MockTrashBackend`] for
//!   deterministic CI tests without polluting the OS Recycle Bin.

use super::FileSystemError;
use parking_lot::Mutex;
use std::path::{Path, PathBuf};

/// Backend responsible for moving a file or directory to the OS Trash / Recycle Bin.
pub trait TrashBackend: Send + Sync {
    fn move_to_trash(&self, path: &Path) -> Result<(), FileSystemError>;
}

/// Production OS Trash / Recycle Bin backend.
#[derive(Debug, Default, Clone, Copy)]
pub struct OsTrashBackend;

impl TrashBackend for OsTrashBackend {
    fn move_to_trash(&self, path: &Path) -> Result<(), FileSystemError> {
        if !path.exists() && std::fs::symlink_metadata(path).is_err() {
            return Err(FileSystemError::NotFound(path.to_path_buf()));
        }
        os_move_to_trash(path)
    }
}

/// Deterministic mock trash backend for headless / unit testing.
/// Records every trashed path and optionally moves items into a sandboxed directory (or removes
/// them directly) so tests never pollute the host Recycle Bin.
#[derive(Debug, Default)]
pub struct MockTrashBackend {
    trashed: Mutex<Vec<PathBuf>>,
    sandbox_dir: Option<PathBuf>,
    fail_with_error: Mutex<Option<String>>,
}

impl MockTrashBackend {
    pub fn new() -> Self {
        Self::default()
    }

    /// Move trashed items into `sandbox_dir` instead of permanently removing them.
    pub fn with_sandbox_dir(sandbox_dir: PathBuf) -> Self {
        Self {
            trashed: Mutex::new(Vec::new()),
            sandbox_dir: Some(sandbox_dir),
            fail_with_error: Mutex::new(None),
        }
    }

    /// Force subsequent `move_to_trash` calls to fail with an I/O error (to test fallback paths).
    pub fn set_failure(&self, message: Option<String>) {
        *self.fail_with_error.lock() = message;
    }

    /// Return all paths sent to this mock trash backend in chronological order.
    pub fn trashed_paths(&self) -> Vec<PathBuf> {
        self.trashed.lock().clone()
    }
}

impl TrashBackend for MockTrashBackend {
    fn move_to_trash(&self, path: &Path) -> Result<(), FileSystemError> {
        if let Some(ref msg) = *self.fail_with_error.lock() {
            return Err(FileSystemError::Io(std::io::Error::other(msg.clone())));
        }
        let meta = std::fs::symlink_metadata(path)
            .map_err(|_| FileSystemError::NotFound(path.to_path_buf()))?;

        if let Some(ref dir) = self.sandbox_dir {
            std::fs::create_dir_all(dir)?;
            let dest = unique_trash_destination(dir, path);
            std::fs::rename(path, &dest)?;
        } else if meta.is_dir() {
            std::fs::remove_dir_all(path)?;
        } else {
            std::fs::remove_file(path)?;
        }
        self.trashed.lock().push(path.to_path_buf());
        Ok(())
    }
}

/// Permanently delete a local file, symlink, or directory (used when `files.enableTrash = false`
/// or as fallback when OS trash is unavailable).
pub fn permanent_delete(path: &Path) -> Result<(), FileSystemError> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(FileSystemError::NotFound(path.to_path_buf()));
        }
        Err(err) => return Err(FileSystemError::Io(err)),
    };
    if meta.file_type().is_dir() {
        std::fs::remove_dir_all(path)?;
    } else {
        std::fs::remove_file(path)?;
    }
    Ok(())
}

/// Format a Freedesktop.org Trash Spec 1.0 `.trashinfo` file body.
pub fn format_freedesktop_trashinfo(original_path: &Path, deletion_date_iso: &str) -> String {
    let raw = original_path.to_string_lossy().replace('\\', "/");
    let encoded = super::percent_encode_uri_path(&raw);
    format!("[Trash Info]\nPath={encoded}\nDeletionDate={deletion_date_iso}\n")
}

/// Compute a non-colliding destination path inside `trash_files_dir` for `source`.
pub fn unique_trash_destination(trash_files_dir: &Path, source: &Path) -> PathBuf {
    let base_name = source
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "item".to_string());

    let candidate = trash_files_dir.join(&base_name);
    if !candidate.exists() && std::fs::symlink_metadata(&candidate).is_err() {
        return candidate;
    }

    let stem = source
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| base_name.clone());
    let ext = source
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();

    for counter in 2u64..100_000 {
        let next = trash_files_dir.join(format!("{stem}.{counter}{ext}"));
        if !next.exists() && std::fs::symlink_metadata(&next).is_err() {
            return next;
        }
    }
    trash_files_dir.join(format!("{stem}.{}{ext}", uuid::Uuid::new_v4().simple()))
}

#[cfg(target_os = "windows")]
fn os_move_to_trash(path: &Path) -> Result<(), FileSystemError> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::Shell::{
        SHFileOperationW, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FO_DELETE,
        SHFILEOPSTRUCTW,
    };

    // SHFileOperationW requires an absolute path without `\\?\` verbatim prefix and double-NUL terminated.
    let abs = if path.is_absolute() {
        super::strip_windows_verbatim_prefix(path.to_path_buf())
    } else {
        super::strip_windows_verbatim_prefix(std::env::current_dir()?.join(path))
    };

    let mut wide: Vec<u16> = abs.as_os_str().encode_wide().collect();
    wide.push(0);
    wide.push(0);

    let mut op = SHFILEOPSTRUCTW {
        hwnd: std::ptr::null_mut(),
        wFunc: FO_DELETE,
        pFrom: wide.as_ptr(),
        pTo: std::ptr::null(),
        fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_NOERRORUI | FOF_SILENT) as u16,
        fAnyOperationsAborted: 0,
        hNameMappings: std::ptr::null_mut(),
        lpszProgressTitle: std::ptr::null(),
    };

    // SAFETY: `wide` stays alive and unmodified for the entire duration of `SHFileOperationW`,
    // is properly double-NUL terminated as required by Win32 `SHFILEOPSTRUCTW::pFrom`, and
    // `op` is a valid stack-allocated struct pointer.
    let rc = unsafe { SHFileOperationW(&mut op) };
    if rc == 0 && op.fAnyOperationsAborted == 0 {
        Ok(())
    } else {
        Err(FileSystemError::Io(std::io::Error::other(format!(
            "SHFileOperationW move to Recycle Bin failed with code {rc}"
        ))))
    }
}

#[cfg(target_os = "macos")]
fn os_move_to_trash(path: &Path) -> Result<(), FileSystemError> {
    let home = dirs::home_dir()
        .ok_or_else(|| FileSystemError::Io(std::io::Error::other("Unable to locate HOME for macOS Trash")))?;
    let trash_dir = home.join(".Trash");
    std::fs::create_dir_all(&trash_dir)?;
    let dest = unique_trash_destination(&trash_dir, path);
    match std::fs::rename(path, &dest) {
        Ok(()) => Ok(()),
        Err(_) => copy_then_remove(path, &dest),
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
fn os_move_to_trash(path: &Path) -> Result<(), FileSystemError> {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    let trash_root = std::env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(dirs::data_local_dir)
        .ok_or_else(|| {
            FileSystemError::Io(std::io::Error::other(
                "Unable to resolve XDG_DATA_HOME for Freedesktop Trash",
            ))
        })?
        .join("Trash");

    let files_dir = trash_root.join("files");
    let info_dir = trash_root.join("info");
    std::fs::create_dir_all(&files_dir)?;
    std::fs::create_dir_all(&info_dir)?;

    let dest = unique_trash_destination(&files_dir, &abs);
    let trash_name = dest
        .file_name()
        .ok_or_else(|| FileSystemError::Io(std::io::Error::other("Invalid trash filename")))?
        .to_string_lossy()
        .into_owned();
    let info_path = info_dir.join(format!("{trash_name}.trashinfo"));
    let deletion_date = utc_iso_timestamp_now();
    let info_body = format_freedesktop_trashinfo(&abs, &deletion_date);

    {
        use std::io::Write;
        let mut info_file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&info_path)?;
        info_file.write_all(info_body.as_bytes())?;
    }

    let move_res = match std::fs::rename(&abs, &dest) {
        Ok(()) => Ok(()),
        Err(_) => copy_then_remove(&abs, &dest),
    };
    if let Err(err) = move_res {
        let _ = std::fs::remove_file(&info_path);
        return Err(err);
    }
    Ok(())
}

#[cfg(not(target_os = "windows"))]
fn copy_then_remove(src: &Path, dest: &Path) -> Result<(), FileSystemError> {
    let meta = std::fs::symlink_metadata(src)?;
    if meta.file_type().is_dir() {
        copy_dir_recursive(src, dest)?;
        std::fs::remove_dir_all(src)?;
    } else {
        std::fs::copy(src, dest)?;
        std::fs::remove_file(src)?;
    }
    Ok(())
}

#[cfg(not(target_os = "windows"))]
fn copy_dir_recursive(src: &Path, dest: &Path) -> Result<(), FileSystemError> {
    std::fs::create_dir_all(dest)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let child_src = entry.path();
        let child_dest = dest.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir_recursive(&child_src, &child_dest)?;
        } else {
            std::fs::copy(&child_src, &child_dest)?;
        }
    }
    Ok(())
}

#[cfg(all(unix, not(target_os = "macos")))]
fn utc_iso_timestamp_now() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    // Civil date conversion (Howard Hinnant algorithm) — zero external dependencies.
    let days = (secs / 86_400) as i64;
    let tod = secs % 86_400;
    let h = tod / 3600;
    let m = (tod % 3600) / 60;
    let s = tod % 60;

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(month <= 2);

    format!("{year:04}-{month:02}-{d:02}T{h:02}:{m:02}:{s:02}")
}
