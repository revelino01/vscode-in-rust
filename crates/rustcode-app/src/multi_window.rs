//! Multi-window orchestration (`WindowManager`) and cross-platform single-instance IPC.

use crate::cli::{CliOptions, GotoTarget};
use serde::{Deserialize, Serialize};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::thread::JoinHandle;
use std::time::{SystemTime, UNIX_EPOCH};

/// Returns `true` when `path` is a VS Code multi-root `.code-workspace` file.
pub fn is_code_workspace_file(path: &Path) -> bool {
    !path.is_dir()
        && path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("code-workspace"))
}

static TOKEN_SEQ: AtomicU64 = AtomicU64::new(1);

fn lexical_normalize_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(out.components().next_back(), Some(Component::Normal(_))) {
                    out.pop();
                } else if !out.has_root() {
                    out.push(Component::ParentDir.as_os_str());
                }
            }
            Component::Normal(s) => out.push(s),
        }
    }
    if out.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        out
    }
}

fn absolutize_path_against(path: &Path, base_dir: &Path) -> PathBuf {
    if path.is_absolute() || path.has_root() {
        return path.to_path_buf();
    }
    if matches!(path.components().next(), Some(Component::Prefix(_))) {
        return std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    }
    let joined = base_dir.join(path);
    rustcode_platform::strip_windows_verbatim_prefix(lexical_normalize_path(&joined))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenRequest {
    pub paths: Vec<PathBuf>,
    pub goto: Vec<GotoTarget>,
    pub new_window: bool,
    pub reuse_window: bool,
}

impl OpenRequest {
    pub fn from_cli(opts: &CliOptions) -> Self {
        Self {
            paths: opts.paths.clone(),
            goto: opts.goto.clone(),
            new_window: opts.new_window,
            reuse_window: opts.reuse_window,
        }
    }

    /// Resolve any relative paths (in both `paths` and `goto`) against `base_dir`
    /// so forwarding to an existing instance with a different CWD opens the right files.
    pub fn absolutize_against(&self, base_dir: &Path) -> Self {
        let base = if base_dir.is_absolute() {
            base_dir.to_path_buf()
        } else {
            std::path::absolute(base_dir).unwrap_or_else(|_| base_dir.to_path_buf())
        };
        let base = rustcode_platform::strip_windows_verbatim_prefix(base);
        Self {
            paths: self
                .paths
                .iter()
                .map(|p| absolutize_path_against(p, &base))
                .collect(),
            goto: self
                .goto
                .iter()
                .map(|g| GotoTarget {
                    path: absolutize_path_against(&g.path, &base),
                    line: g.line,
                    column: g.column,
                })
                .collect(),
            new_window: self.new_window,
            reuse_window: self.reuse_window,
        }
    }

    /// Resolve any relative paths against the current process working directory.
    pub fn with_absolute_paths(&self) -> Self {
        match std::env::current_dir() {
            Ok(cwd) => self.absolutize_against(&cwd),
            Err(_) => self.clone(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.paths.is_empty() && self.goto.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowSummary {
    pub id: u64,
    pub workspace_roots: Vec<PathBuf>,
    pub focused: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WindowRouteDecision {
    OpenInExisting {
        window_id: u64,
        request: OpenRequest,
    },
    OpenNewWindow(OpenRequest),
}

/// Manages logical workbench window identities, workspace roots, focus, and request routing.
#[derive(Debug, Default)]
pub struct WindowManager {
    windows: Vec<WindowSummary>,
    next_id: u64,
    active_window_id: Option<u64>,
}

impl WindowManager {
    pub fn new() -> Self {
        Self {
            windows: Vec::new(),
            next_id: 1,
            active_window_id: None,
        }
    }

    pub fn register_window(&mut self, workspace_roots: Vec<PathBuf>) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        for w in &mut self.windows {
            w.focused = false;
        }
        self.windows.push(WindowSummary {
            id,
            workspace_roots,
            focused: true,
        });
        self.active_window_id = Some(id);
        id
    }

    pub fn unregister_window(&mut self, window_id: u64) -> bool {
        let before = self.windows.len();
        self.windows.retain(|w| w.id != window_id);
        if self.active_window_id == Some(window_id) {
            self.active_window_id = self.windows.last().map(|w| w.id);
            if let Some(new_active) = self.active_window_id {
                if let Some(w) = self.windows.iter_mut().find(|w| w.id == new_active) {
                    w.focused = true;
                }
            }
        }
        self.windows.len() != before
    }

    pub fn set_focused(&mut self, window_id: u64) {
        if self.windows.iter().any(|w| w.id == window_id) {
            for w in &mut self.windows {
                w.focused = w.id == window_id;
            }
            self.active_window_id = Some(window_id);
        }
    }

    pub fn update_workspace_roots(&mut self, window_id: u64, roots: Vec<PathBuf>) {
        if let Some(w) = self.windows.iter_mut().find(|w| w.id == window_id) {
            w.workspace_roots = roots;
        }
    }

    pub fn window_count(&self) -> usize {
        self.windows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.windows.is_empty()
    }

    pub fn active_window_id(&self) -> Option<u64> {
        self.active_window_id.or_else(|| self.windows.last().map(|w| w.id))
    }

    pub fn windows(&self) -> &[WindowSummary] {
        &self.windows
    }

    pub fn route_request(&self, request: OpenRequest) -> WindowRouteDecision {
        if request.new_window || self.windows.is_empty() {
            return WindowRouteDecision::OpenNewWindow(request);
        }

        let fallback_id = self
            .active_window_id()
            .unwrap_or_else(|| self.windows[0].id);

        if request.reuse_window || request.is_empty() {
            return WindowRouteDecision::OpenInExisting {
                window_id: fallback_id,
                request,
            };
        }

        // Match any path whose ancestor/equality matches an already-open workspace root.
        let mut best_match: Option<(usize, u64)> = None;
        for w in &self.windows {
            for root in &w.workspace_roots {
                for p in request
                    .paths
                    .iter()
                    .chain(request.goto.iter().map(|g| &g.path))
                {
                    if rustcode_platform::paths_equivalent(p, root)
                        || rustcode_platform::path_starts_with(p, root)
                    {
                        let depth = root.components().count();
                        if best_match.is_none_or(|(best_d, _)| depth > best_d) {
                            best_match = Some((depth, w.id));
                        }
                    }
                }
            }
        }
        if let Some((_, window_id)) = best_match {
            return WindowRouteDecision::OpenInExisting { window_id, request };
        }

        // Opening an external directory or `.code-workspace` file without `--reuse-window`
        // opens a new workspace window.
        let opens_workspace = request
            .paths
            .iter()
            .any(|p| p.is_dir() || is_code_workspace_file(p));
        if opens_workspace {
            WindowRouteDecision::OpenNewWindow(request)
        } else {
            WindowRouteDecision::OpenInExisting {
                window_id: fallback_id,
                request,
            }
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct IpcEnvelope {
    token: String,
    shutdown: bool,
    request: Option<OpenRequest>,
}

/// Active primary-instance IPC server handle; cleaned up automatically on `Drop`.
pub struct SingleInstanceIpcServer {
    rx: mpsc::Receiver<OpenRequest>,
    shutdown: Arc<AtomicBool>,
    join_handle: Option<JoinHandle<()>>,
    cleanup_paths: Vec<PathBuf>,
    endpoint: String,
    wake_addr: String,
    token: String,
}

impl SingleInstanceIpcServer {
    pub fn try_recv(&self) -> Option<OpenRequest> {
        self.rx.try_recv().ok()
    }

    pub fn drain_requests(&self) -> Vec<OpenRequest> {
        let mut out = Vec::new();
        while let Ok(req) = self.rx.try_recv() {
            out.push(req);
        }
        out
    }

    pub fn endpoint_label(&self) -> &str {
        &self.endpoint
    }
}

impl Drop for SingleInstanceIpcServer {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        platform_ipc::wake_listener(&self.wake_addr, &self.token);
        if let Some(handle) = self.join_handle.take() {
            let _ = handle.join();
        }
        for path in &self.cleanup_paths {
            let _ = std::fs::remove_file(path);
        }
    }
}

pub enum SingleInstanceBind {
    Leader(SingleInstanceIpcServer),
    Forwarded,
}

pub struct SingleInstanceIpc;

impl SingleInstanceIpc {
    /// Attempt to bind the primary-instance IPC endpoint under `data_dir`.
    /// If another healthy instance is already listening, absolutizes relative paths against
    /// the client's current working directory, forwards `request` to the leader with token auth,
    /// and returns `SingleInstanceBind::Forwarded`.
    pub fn try_bind_or_forward(
        data_dir: &Path,
        request: &OpenRequest,
        on_wake: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> std::io::Result<SingleInstanceBind> {
        std::fs::create_dir_all(data_dir)?;
        let absolute_request = request.with_absolute_paths();
        platform_ipc::try_bind_or_forward_impl(data_dir, &absolute_request, on_wake)
    }
}

fn generate_ipc_token() -> String {
    let mut bytes = [0u8; 32];
    if getrandom::getrandom(&mut bytes).is_err() {
        use sha2::{Digest, Sha256};
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let seq = TOKEN_SEQ.fetch_add(1, Ordering::Relaxed);
        let mut hasher = Sha256::new();
        hasher.update(std::process::id().to_le_bytes());
        hasher.update(nanos.to_le_bytes());
        hasher.update(seq.to_le_bytes());
        bytes.copy_from_slice(&hasher.finalize());
    }
    let mut hex = String::with_capacity(3 + bytes.len() * 2);
    hex.push_str("rc-");
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

fn constant_time_eq(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    if ab.len() != bb.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in ab.iter().zip(bb.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[cfg(windows)]
mod platform_ipc {
    use super::*;
    use sha2::{Digest, Sha256};
    use std::ffi::c_void;
    use std::fs::OpenOptions;
    use std::io::{BufRead, BufReader, Write};
    use std::os::windows::ffi::OsStrExt;
    use std::time::{Duration, Instant};

    const INVALID_HANDLE_VALUE: *mut c_void = (-1isize) as *mut c_void;
    const PIPE_ACCESS_DUPLEX: u32 = 0x0000_0003;
    const FILE_FLAG_FIRST_PIPE_INSTANCE: u32 = 0x0008_0000;
    const PIPE_TYPE_BYTE: u32 = 0x0000_0000;
    const PIPE_READMODE_BYTE: u32 = 0x0000_0000;
    const PIPE_WAIT: u32 = 0x0000_0000;
    const PIPE_REJECT_REMOTE_CLIENTS: u32 = 0x0000_0008;
    const ERROR_PIPE_CONNECTED: u32 = 535;
    const ERROR_PIPE_BUSY: i32 = 231;
    const TOKEN_QUERY: u32 = 0x0008;
    const TOKEN_USER_INFO_CLASS: u32 = 1;
    const SDDL_REVISION_1: u32 = 1;
    const MAX_IPC_LINE_BYTES: usize = 256 * 1024;

    #[repr(C)]
    struct SecurityAttributes {
        n_length: u32,
        lp_security_descriptor: *mut c_void,
        b_inherit_handle: i32,
    }

    #[repr(C)]
    struct SidAndAttributes {
        sid: *mut c_void,
        attributes: u32,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateNamedPipeW(
            lp_name: *const u16,
            dw_open_mode: u32,
            dw_pipe_mode: u32,
            n_max_instances: u32,
            n_out_buffer_size: u32,
            n_in_buffer_size: u32,
            n_default_time_out: u32,
            lp_security_attributes: *mut SecurityAttributes,
        ) -> *mut c_void;
        fn ConnectNamedPipe(h_named_pipe: *mut c_void, lp_overlapped: *mut c_void) -> i32;
        fn DisconnectNamedPipe(h_named_pipe: *mut c_void) -> i32;
        fn ReadFile(
            h_file: *mut c_void,
            lp_buffer: *mut u8,
            n_number_of_bytes_to_read: u32,
            lp_number_of_bytes_read: *mut u32,
            lp_overlapped: *mut c_void,
        ) -> i32;
        fn WriteFile(
            h_file: *mut c_void,
            lp_buffer: *const u8,
            n_number_of_bytes_to_write: u32,
            lp_number_of_bytes_written: *mut u32,
            lp_overlapped: *mut c_void,
        ) -> i32;
        fn FlushFileBuffers(h_file: *mut c_void) -> i32;
        fn CloseHandle(h_object: *mut c_void) -> i32;
        fn GetLastError() -> u32;
        fn GetCurrentProcess() -> *mut c_void;
        fn LocalFree(h_mem: *mut c_void) -> *mut c_void;
        fn WaitNamedPipeW(lp_named_pipe_name: *const u16, n_time_out: u32) -> i32;
    }

    #[link(name = "advapi32")]
    extern "system" {
        fn OpenProcessToken(
            process_handle: *mut c_void,
            desired_access: u32,
            token_handle: *mut *mut c_void,
        ) -> i32;
        fn GetTokenInformation(
            token_handle: *mut c_void,
            token_information_class: u32,
            token_information: *mut c_void,
            token_information_length: u32,
            return_length: *mut u32,
        ) -> i32;
        fn ConvertSidToStringSidW(sid: *mut c_void, string_sid: *mut *mut u16) -> i32;
        fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
            string_security_descriptor: *const u16,
            string_sd_revision: u32,
            security_descriptor: *mut *mut c_void,
            security_descriptor_size: *mut u32,
        ) -> i32;
    }

    struct OwnedPipeHandle(*mut c_void);

    // SAFETY: Windows named pipe HANDLEs can be transferred between OS threads when owned exclusively.
    unsafe impl Send for OwnedPipeHandle {}

    impl Drop for OwnedPipeHandle {
        fn drop(&mut self) {
            if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
                unsafe {
                    CloseHandle(self.0);
                }
            }
        }
    }

    pub(super) struct OwnedSecurityDescriptor(*mut c_void);

    impl Drop for OwnedSecurityDescriptor {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    LocalFree(self.0);
                }
            }
        }
    }

    fn to_wide_null(s: &str) -> Vec<u16> {
        std::ffi::OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    /// Build a Windows Security Descriptor whose Protected DACL grants `GENERIC_ALL`
    /// exclusively to the current process owner's SID.
    pub(super) fn current_user_only_sd() -> Option<OwnedSecurityDescriptor> {
        unsafe {
            let mut token: *mut c_void = std::ptr::null_mut();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
                return None;
            }
            struct TokenGuard(*mut c_void);
            impl Drop for TokenGuard {
                fn drop(&mut self) {
                    unsafe {
                        CloseHandle(self.0);
                    }
                }
            }
            let _token_guard = TokenGuard(token);

            let mut needed: u32 = 0;
            let _ = GetTokenInformation(
                token,
                TOKEN_USER_INFO_CLASS,
                std::ptr::null_mut(),
                0,
                &mut needed,
            );
            let min_size = std::mem::size_of::<SidAndAttributes>();
            if (needed as usize) < min_size {
                return None;
            }
            let word_size = std::mem::size_of::<usize>();
            let words = (needed as usize).div_ceil(word_size);
            let mut buf = vec![0usize; words];
            let buf_bytes = u32::try_from(words.checked_mul(word_size)?).ok()?;
            let mut returned: u32 = 0;
            if GetTokenInformation(
                token,
                TOKEN_USER_INFO_CLASS,
                buf.as_mut_ptr().cast::<c_void>(),
                buf_bytes,
                &mut returned,
            ) == 0
                || (returned as usize) < min_size
            {
                return None;
            }
            let sid_and_attrs = std::ptr::read_unaligned(buf.as_ptr().cast::<SidAndAttributes>());
            if sid_and_attrs.sid.is_null() {
                return None;
            }
            let mut sid_wide: *mut u16 = std::ptr::null_mut();
            if ConvertSidToStringSidW(sid_and_attrs.sid, &mut sid_wide) == 0 || sid_wide.is_null() {
                return None;
            }
            let mut len = 0usize;
            while *sid_wide.add(len) != 0 {
                len += 1;
            }
            let sid_str = String::from_utf16_lossy(std::slice::from_raw_parts(sid_wide, len));
            LocalFree(sid_wide.cast::<c_void>());

            let sddl = format!("D:P(A;;GA;;;{sid_str})");
            let sddl_wide = to_wide_null(&sddl);
            let mut sd: *mut c_void = std::ptr::null_mut();
            if ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl_wide.as_ptr(),
                SDDL_REVISION_1,
                &mut sd,
                std::ptr::null_mut(),
            ) == 0
                || sd.is_null()
            {
                return None;
            }
            Some(OwnedSecurityDescriptor(sd))
        }
    }

    fn create_named_pipe(pipe_name: &str) -> std::io::Result<OwnedPipeHandle> {
        let wide_name = to_wide_null(pipe_name);
        let sd = current_user_only_sd();
        let mut sa = sd.as_ref().map(|desc| SecurityAttributes {
            n_length: std::mem::size_of::<SecurityAttributes>() as u32,
            lp_security_descriptor: desc.0,
            b_inherit_handle: 0,
        });
        let sa_ptr = sa
            .as_mut()
            .map_or(std::ptr::null_mut(), |s| s as *mut SecurityAttributes);
        let handle = unsafe {
            CreateNamedPipeW(
                wide_name.as_ptr(),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                64 * 1024,
                64 * 1024,
                0,
                sa_ptr,
            )
        };
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(OwnedPipeHandle(handle))
        }
    }

    fn pipe_read_line(handle: *mut c_void) -> Option<String> {
        let mut out = Vec::new();
        let mut byte = [0u8; 1];
        while out.len() < MAX_IPC_LINE_BYTES {
            let mut read = 0u32;
            let ok = unsafe {
                ReadFile(
                    handle,
                    byte.as_mut_ptr(),
                    1,
                    &mut read,
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 || read == 0 {
                break;
            }
            if byte[0] == b'\n' {
                break;
            }
            out.push(byte[0]);
        }
        if out.is_empty() {
            None
        } else {
            String::from_utf8(out).ok()
        }
    }

    fn pipe_write_all(handle: *mut c_void, data: &[u8]) {
        let mut written_total = 0usize;
        while written_total < data.len() {
            let mut written = 0u32;
            let ok = unsafe {
                WriteFile(
                    handle,
                    data[written_total..].as_ptr(),
                    (data.len() - written_total) as u32,
                    &mut written,
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 || written == 0 {
                break;
            }
            written_total += written as usize;
        }
        unsafe {
            FlushFileBuffers(handle);
        }
    }

    fn open_pipe_client(pipe_name: &str, timeout: Duration) -> std::io::Result<std::fs::File> {
        let deadline = Instant::now() + timeout;
        let wide = to_wide_null(pipe_name);
        loop {
            match OpenOptions::new().read(true).write(true).open(pipe_name) {
                Ok(file) => return Ok(file),
                Err(err) if err.raw_os_error() == Some(ERROR_PIPE_BUSY) => {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        return Err(err);
                    }
                    let wait_ms = remaining.as_millis().clamp(1, 200) as u32;
                    unsafe {
                        let _ = WaitNamedPipeW(wide.as_ptr(), wait_ms);
                    }
                }
                Err(err) => return Err(err),
            }
        }
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    struct LockFileData {
        pipe_name: String,
        token: String,
        pid: u32,
    }

    fn lock_path(data_dir: &Path) -> PathBuf {
        data_dir.join("rustcode-ipc.lock")
    }

    fn make_pipe_name(data_dir: &Path) -> String {
        let canon = std::fs::canonicalize(data_dir).unwrap_or_else(|_| data_dir.to_path_buf());
        let mut hasher = Sha256::new();
        hasher.update(canon.to_string_lossy().as_bytes());
        let dir_hash = hasher.finalize();
        let mut nonce = [0u8; 8];
        let _ = getrandom::getrandom(&mut nonce);
        let mut name = String::from(r"\\.\pipe\rustcode-ipc-");
        for b in &dir_hash[..8] {
            use std::fmt::Write as _;
            let _ = write!(&mut name, "{b:02x}");
        }
        name.push('-');
        for b in nonce {
            use std::fmt::Write as _;
            let _ = write!(&mut name, "{b:02x}");
        }
        name
    }

    pub(super) fn send_to_existing(
        pipe_name: &str,
        token: &str,
        request: &OpenRequest,
    ) -> std::io::Result<()> {
        let mut pipe = open_pipe_client(pipe_name, Duration::from_millis(500))?;
        let env = IpcEnvelope {
            token: token.to_string(),
            shutdown: false,
            request: Some(request.clone()),
        };
        let payload = serde_json::to_string(&env)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        writeln!(pipe, "{payload}")?;
        pipe.flush()?;
        let mut ack = String::new();
        let mut reader = BufReader::new(pipe);
        reader.read_line(&mut ack)?;
        if ack.trim() == "OK" {
            Ok(())
        } else {
            Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "IPC peer rejected or failed ack",
            ))
        }
    }

    pub(super) fn wake_listener(wake_addr: &str, token: &str) {
        if let Ok(mut pipe) = open_pipe_client(wake_addr, Duration::from_millis(300)) {
            let env = IpcEnvelope {
                token: token.to_string(),
                shutdown: true,
                request: None,
            };
            if let Ok(line) = serde_json::to_string(&env) {
                let _ = writeln!(pipe, "{line}");
                let _ = pipe.flush();
            }
        }
    }

    pub(super) fn try_bind_or_forward_impl(
        data_dir: &Path,
        request: &OpenRequest,
        on_wake: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> std::io::Result<SingleInstanceBind> {
        let lp = lock_path(data_dir);
        if let Ok(raw) = std::fs::read_to_string(&lp) {
            if let Ok(info) = serde_json::from_str::<LockFileData>(&raw) {
                if !info.pipe_name.is_empty()
                    && !info.token.is_empty()
                    && send_to_existing(&info.pipe_name, &info.token, request).is_ok()
                {
                    return Ok(SingleInstanceBind::Forwarded);
                }
            }
            // Stale lockfile from an unclean shutdown; clean up and rebind
            let _ = std::fs::remove_file(&lp);
        }

        let pipe_name = make_pipe_name(data_dir);
        let pipe = create_named_pipe(&pipe_name)?;
        let token = generate_ipc_token();
        let lock_data = LockFileData {
            pipe_name: pipe_name.clone(),
            token: token.clone(),
            pid: std::process::id(),
        };
        let lock_json = serde_json::to_string(&lock_data)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        std::fs::write(&lp, lock_json)?;

        let (tx, rx) = mpsc::channel();
        let shutdown = Arc::new(AtomicBool::new(false));
        let shutdown_bg = Arc::clone(&shutdown);
        let expected_token = token.clone();
        let join_handle = std::thread::Builder::new()
            .name("rustcode-ipc".to_string())
            .spawn(move || {
                let pipe = pipe;
                loop {
                    if shutdown_bg.load(Ordering::SeqCst) {
                        break;
                    }
                    let connected = unsafe { ConnectNamedPipe(pipe.0, std::ptr::null_mut()) != 0 }
                        || unsafe { GetLastError() == ERROR_PIPE_CONNECTED };
                    if !connected {
                        if shutdown_bg.load(Ordering::SeqCst) {
                            break;
                        }
                        continue;
                    }
                    if let Some(line) = pipe_read_line(pipe.0) {
                        if let Ok(env) = serde_json::from_str::<IpcEnvelope>(line.trim()) {
                            if !constant_time_eq(&env.token, &expected_token) {
                                pipe_write_all(pipe.0, b"ERR\n");
                            } else if env.shutdown || shutdown_bg.load(Ordering::SeqCst) {
                                pipe_write_all(pipe.0, b"OK\n");
                                unsafe {
                                    DisconnectNamedPipe(pipe.0);
                                }
                                break;
                            } else if let Some(req) = env.request {
                                let _ = tx.send(req);
                                if let Some(cb) = &on_wake {
                                    cb();
                                }
                                pipe_write_all(pipe.0, b"OK\n");
                            } else {
                                pipe_write_all(pipe.0, b"ERR\n");
                            }
                        } else {
                            pipe_write_all(pipe.0, b"ERR\n");
                        }
                    }
                    unsafe {
                        DisconnectNamedPipe(pipe.0);
                    }
                }
            })?;

        Ok(SingleInstanceBind::Leader(SingleInstanceIpcServer {
            rx,
            shutdown,
            join_handle: Some(join_handle),
            cleanup_paths: vec![lp],
            endpoint: pipe_name.clone(),
            wake_addr: pipe_name,
            token,
        }))
    }
}

#[cfg(unix)]
mod platform_ipc {
    use super::*;
    use sha2::{Digest, Sha256};
    use std::fs::OpenOptions;
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    use std::os::unix::net::{UnixListener, UnixStream};

    // macOS/BSD `sockaddr_un.sun_path` is 104 bytes (103 + NUL); Linux is 108 bytes.
    const MAX_UNIX_SOCKET_PATH_BYTES: usize = 100;

    fn socket_path(data_dir: &Path) -> PathBuf {
        let direct = data_dir.join("rustcode-ipc.sock");
        if direct.as_os_str().as_bytes().len() <= MAX_UNIX_SOCKET_PATH_BYTES {
            return direct;
        }
        let canonical = std::fs::canonicalize(data_dir)
            .unwrap_or_else(|_| lexical_normalize_path(data_dir));
        let mut hasher = Sha256::new();
        hasher.update(canonical.as_os_str().as_bytes());
        let digest = hasher.finalize();
        let mut name = String::with_capacity(3 + 24 + 5);
        name.push_str("rc-");
        {
            use std::fmt::Write as _;
            for b in &digest[..12] {
                let _ = write!(&mut name, "{b:02x}");
            }
        }
        name.push_str(".sock");

        let fits_in_dir = |dir: &Path| -> Option<PathBuf> {
            if !dir.is_dir() {
                return None;
            }
            let candidate = dir.join(&name);
            (candidate.as_os_str().as_bytes().len() <= MAX_UNIX_SOCKET_PATH_BYTES)
                .then_some(candidate)
        };
        if let Some(candidate) = std::env::var_os("XDG_RUNTIME_DIR")
            .filter(|v| !v.is_empty())
            .and_then(|dir| fits_in_dir(Path::new(&dir)))
        {
            return candidate;
        }
        if let Some(candidate) = fits_in_dir(&std::env::temp_dir()) {
            return candidate;
        }
        PathBuf::from("/tmp").join(name)
    }

    fn token_path(data_dir: &Path) -> PathBuf {
        data_dir.join("rustcode-ipc.token")
    }

    fn write_restricted_token(path: &Path, token: &str) -> std::io::Result<()> {
        let _ = std::fs::remove_file(path);
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)?;
        file.write_all(token.as_bytes())?;
        file.sync_all()?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        Ok(())
    }

    pub(super) fn send_to_existing(
        sock: &Path,
        token: &str,
        request: &OpenRequest,
    ) -> std::io::Result<()> {
        let mut stream = UnixStream::connect(sock)?;
        let env = IpcEnvelope {
            token: token.to_string(),
            shutdown: false,
            request: Some(request.clone()),
        };
        let payload = serde_json::to_string(&env)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        writeln!(stream, "{payload}")?;
        stream.flush()?;
        let mut ack = String::new();
        let mut reader = BufReader::new(stream);
        reader.read_line(&mut ack)?;
        if ack.trim() == "OK" {
            Ok(())
        } else {
            Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "IPC peer rejected or failed ack",
            ))
        }
    }

    pub(super) fn wake_listener(wake_addr: &str, token: &str) {
        if let Ok(mut stream) = UnixStream::connect(wake_addr) {
            let env = IpcEnvelope {
                token: token.to_string(),
                shutdown: true,
                request: None,
            };
            if let Ok(line) = serde_json::to_string(&env) {
                let _ = writeln!(stream, "{line}");
                let _ = stream.flush();
            }
        }
    }

    pub(super) fn try_bind_or_forward_impl(
        data_dir: &Path,
        request: &OpenRequest,
        on_wake: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> std::io::Result<SingleInstanceBind> {
        let sp = socket_path(data_dir);
        let tp = token_path(data_dir);
        if let Ok(meta) = std::fs::symlink_metadata(&sp) {
            if !meta.file_type().is_symlink() {
                let existing_token = std::fs::read_to_string(&tp).unwrap_or_default();
                let trimmed = existing_token.trim();
                if !trimmed.is_empty() && send_to_existing(&sp, trimmed, request).is_ok() {
                    return Ok(SingleInstanceBind::Forwarded);
                }
            }
            let _ = std::fs::remove_file(&sp);
            let _ = std::fs::remove_file(&tp);
        }

        let token = generate_ipc_token();
        write_restricted_token(&tp, &token)?;
        let listener = UnixListener::bind(&sp)?;
        std::fs::set_permissions(&sp, std::fs::Permissions::from_mode(0o600))?;

        let (tx, rx) = mpsc::channel();
        let shutdown = Arc::new(AtomicBool::new(false));
        let shutdown_bg = Arc::clone(&shutdown);
        let expected_token = token.clone();
        let join_handle = std::thread::Builder::new()
            .name("rustcode-ipc".to_string())
            .spawn(move || {
                for stream in listener.incoming() {
                    if shutdown_bg.load(Ordering::SeqCst) {
                        break;
                    }
                    let Ok(mut stream) = stream else {
                        continue;
                    };
                    let mut line = String::new();
                    let read_ok = {
                        let mut reader = BufReader::new(&stream);
                        reader.read_line(&mut line).is_ok()
                    };
                    if !read_ok {
                        continue;
                    }
                    if let Ok(env) = serde_json::from_str::<IpcEnvelope>(line.trim()) {
                        if !constant_time_eq(&env.token, &expected_token) {
                            let _ = writeln!(stream, "ERR");
                            let _ = stream.flush();
                            continue;
                        }
                        if env.shutdown || shutdown_bg.load(Ordering::SeqCst) {
                            let _ = writeln!(stream, "OK");
                            let _ = stream.flush();
                            break;
                        }
                        if let Some(req) = env.request {
                            let _ = tx.send(req);
                            if let Some(cb) = &on_wake {
                                cb();
                            }
                            let _ = writeln!(stream, "OK");
                            let _ = stream.flush();
                        } else {
                            let _ = writeln!(stream, "ERR");
                            let _ = stream.flush();
                        }
                    } else {
                        let _ = writeln!(stream, "ERR");
                        let _ = stream.flush();
                    }
                }
            })?;

        let sp_str = sp.to_string_lossy().into_owned();
        Ok(SingleInstanceBind::Leader(SingleInstanceIpcServer {
            rx,
            shutdown,
            join_handle: Some(join_handle),
            cleanup_paths: vec![sp, tp],
            endpoint: sp_str.clone(),
            wake_addr: sp_str,
            token,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn test_window_manager_routing_new_reuse_and_workspace_match() {
        let mut mgr = WindowManager::new();
        let ws_a = PathBuf::from("/tmp/proj_a");
        let ws_b = PathBuf::from("/tmp/proj_b");
        let id1 = mgr.register_window(vec![ws_a.clone()]);
        assert_eq!(mgr.window_count(), 1);

        // File inside ws_a routes to id1
        let dec = mgr.route_request(OpenRequest {
            paths: vec![ws_a.join("src/main.rs")],
            goto: Vec::new(),
            new_window: false,
            reuse_window: false,
        });
        assert!(matches!(
            dec,
            WindowRouteDecision::OpenInExisting { window_id, .. } if window_id == id1
        ));

        // --new-window always opens a new window
        let dec_new = mgr.route_request(OpenRequest {
            paths: vec![ws_a.join("src/lib.rs")],
            goto: Vec::new(),
            new_window: true,
            reuse_window: false,
        });
        assert!(matches!(dec_new, WindowRouteDecision::OpenNewWindow(_)));

        // Second window with ws_b
        let id2 = mgr.register_window(vec![ws_b.clone()]);
        assert_eq!(mgr.window_count(), 2);
        let dec_a = mgr.route_request(OpenRequest {
            paths: vec![ws_a.join("Cargo.toml")],
            goto: Vec::new(),
            new_window: false,
            reuse_window: false,
        });
        assert!(matches!(
            dec_a,
            WindowRouteDecision::OpenInExisting { window_id, .. } if window_id == id1
        ));

        // --reuse-window targets active window (id2)
        let dec_reuse = mgr.route_request(OpenRequest {
            paths: vec![PathBuf::from("/elsewhere/file.rs")],
            goto: Vec::new(),
            new_window: false,
            reuse_window: true,
        });
        assert!(matches!(
            dec_reuse,
            WindowRouteDecision::OpenInExisting { window_id, .. } if window_id == id2
        ));

        assert!(mgr.unregister_window(id2));
        assert_eq!(mgr.window_count(), 1);
        assert_eq!(mgr.active_window_id(), Some(id1));
    }

    #[test]
    fn test_single_instance_ipc_leader_forward_and_stale_recovery() {
        let dir = std::env::temp_dir().join(format!(
            "rustcode_ipc_test_{}",
            std::time::SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();

        let wakes = Arc::new(AtomicUsize::new(0));
        let wakes_cb = Arc::clone(&wakes);
        let initial = OpenRequest::from_cli(&CliOptions::default());
        let leader = match SingleInstanceIpc::try_bind_or_forward(
            &dir,
            &initial,
            Some(Arc::new(move || {
                wakes_cb.fetch_add(1, Ordering::SeqCst);
            })),
        )
        .unwrap()
        {
            SingleInstanceBind::Leader(srv) => srv,
            SingleInstanceBind::Forwarded => panic!("expected first instance to bind leader"),
        };

        // Second bind forwards request to leader synchronously
        let req2 = OpenRequest {
            paths: vec![PathBuf::from("/repo/src/lib.rs")],
            goto: vec![GotoTarget {
                path: PathBuf::from("/repo/src/main.rs"),
                line: 12,
                column: 4,
            }],
            new_window: false,
            reuse_window: true,
        };
        let second = SingleInstanceIpc::try_bind_or_forward(&dir, &req2, None).unwrap();
        assert!(matches!(second, SingleInstanceBind::Forwarded));

        let received = leader.drain_requests();
        assert_eq!(received, vec![req2]);
        assert_eq!(wakes.load(Ordering::SeqCst), 1);

        // Drop cleans up IPC lock/socket file; subsequent bind becomes leader again
        drop(leader);
        #[cfg(windows)]
        {
            // Also verify stale lock recovery if corrupt lockfile exists
            std::fs::write(dir.join("rustcode-ipc.lock"), r#"{"port":1,"token":"dead","pid":999999}"#)
                .unwrap();
        }
        let rebound = SingleInstanceIpc::try_bind_or_forward(&dir, &initial, None).unwrap();
        assert!(matches!(rebound, SingleInstanceBind::Leader(_)));
        drop(rebound);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_single_instance_ipc_absolutizes_relative_paths_and_hardens_auth() {
        let dir = std::env::temp_dir().join(format!(
            "rustcode_ipc_hardened_{}",
            std::time::SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();

        // 1. Cryptographic token is 256-bit random hex and unique
        let t1 = generate_ipc_token();
        let t2 = generate_ipc_token();
        assert_eq!(t1.len(), 3 + 64);
        assert!(t1.starts_with("rc-"));
        assert!(t1[3..].chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(t1, t2);
        assert!(constant_time_eq(&t1, &t1));
        assert!(!constant_time_eq(&t1, &t2));

        // 2. OpenRequest::absolutize_against resolves relative paths & goto against client CWD
        let client_cwd = dir.join("client_proj");
        std::fs::create_dir_all(&client_cwd).unwrap();
        let rel_req = OpenRequest {
            paths: vec![
                PathBuf::from("."),
                PathBuf::from("src/lib.rs"),
                PathBuf::from("../sibling/file.rs"),
            ],
            goto: vec![GotoTarget {
                path: PathBuf::from("./sub/main.rs"),
                line: 9,
                column: 3,
            }],
            new_window: false,
            reuse_window: false,
        };
        let abs_req = rel_req.absolutize_against(&client_cwd);
        assert_eq!(abs_req.paths[0], rustcode_platform::strip_windows_verbatim_prefix(client_cwd.clone()));
        assert_eq!(
            abs_req.paths[1],
            rustcode_platform::strip_windows_verbatim_prefix(client_cwd.join("src").join("lib.rs"))
        );
        assert_eq!(
            abs_req.paths[2],
            rustcode_platform::strip_windows_verbatim_prefix(dir.join("sibling").join("file.rs"))
        );
        assert_eq!(
            abs_req.goto[0].path,
            rustcode_platform::strip_windows_verbatim_prefix(client_cwd.join("sub").join("main.rs"))
        );
        assert_eq!(abs_req.goto[0].line, 9);
        assert_eq!(abs_req.goto[0].column, 3);

        // 3. Live IPC server endpoint, permissions, relative-path forwarding & auth rejection
        let initial = OpenRequest::from_cli(&CliOptions::default());
        let leader = match SingleInstanceIpc::try_bind_or_forward(&dir, &initial, None).unwrap() {
            SingleInstanceBind::Leader(srv) => srv,
            SingleInstanceBind::Forwarded => panic!("expected leader"),
        };

        #[cfg(windows)]
        {
            assert!(
                platform_ipc::current_user_only_sd().is_some(),
                "Windows IPC must build a current-user Protected DACL security descriptor"
            );
            assert!(
                leader.endpoint_label().starts_with(r"\\.\pipe\rustcode-ipc-"),
                "Windows IPC must use a named pipe, got {}",
                leader.endpoint_label()
            );
            // Wrong token must be rejected
            let bad = platform_ipc::send_to_existing(
                leader.endpoint_label(),
                "rc-wrong-token",
                &abs_req,
            );
            assert!(bad.is_err(), "IPC server must reject mismatched auth token");
            assert!(leader.drain_requests().is_empty());
        }

        #[cfg(unix)]
        let unix_sock_path = PathBuf::from(leader.endpoint_label());

        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            use std::os::unix::fs::PermissionsExt;
            assert!(
                unix_sock_path.as_os_str().as_bytes().len() <= 100,
                "Unix IPC socket path must stay below SUN_LEN, got {}",
                unix_sock_path.display()
            );
            let sock_mode = std::fs::metadata(&unix_sock_path)
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            let tok_mode = std::fs::metadata(dir.join("rustcode-ipc.token"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(sock_mode, 0o600);
            assert_eq!(tok_mode, 0o600);
            let bad = platform_ipc::send_to_existing(&unix_sock_path, "rc-wrong-token", &abs_req);
            assert!(bad.is_err(), "Unix IPC server must reject mismatched auth token");
            assert!(leader.drain_requests().is_empty());
        }

        // Forwarding a relative path absolutizes it against current_dir()
        let cwd = std::env::current_dir().unwrap();
        let fwd_req = OpenRequest {
            paths: vec![PathBuf::from("relative_file.rs")],
            goto: vec![GotoTarget {
                path: PathBuf::from("./nested/goto.rs"),
                line: 4,
                column: 2,
            }],
            new_window: false,
            reuse_window: false,
        };
        let res = SingleInstanceIpc::try_bind_or_forward(&dir, &fwd_req, None).unwrap();
        assert!(matches!(res, SingleInstanceBind::Forwarded));
        let received = leader.drain_requests();
        assert_eq!(received.len(), 1);
        assert!(received[0].paths[0].is_absolute());
        assert_eq!(
            received[0].paths[0],
            rustcode_platform::strip_windows_verbatim_prefix(cwd.join("relative_file.rs"))
        );
        assert!(received[0].goto[0].path.is_absolute());
        assert_eq!(
            received[0].goto[0].path,
            rustcode_platform::strip_windows_verbatim_prefix(cwd.join("nested").join("goto.rs"))
        );

        drop(leader);
        #[cfg(unix)]
        assert!(
            std::fs::symlink_metadata(&unix_sock_path).is_err(),
            "Unix IPC socket should be removed on Drop: {}",
            unix_sock_path.display()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn test_single_instance_ipc_long_data_dir_avoids_sun_len_overflow() {
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().unwrap();
        let deep_dir = tmp
            .path()
            .join("very_long_segment_a_0123456789_0123456789_0123456789")
            .join("very_long_segment_b_0123456789_0123456789_0123456789");
        assert!(
            deep_dir.join("rustcode-ipc.sock").as_os_str().as_bytes().len() > 104,
            "fixture direct socket path must exceed macOS SUN_LEN"
        );

        let initial = OpenRequest::from_cli(&CliOptions::default());
        let leader = match SingleInstanceIpc::try_bind_or_forward(&deep_dir, &initial, None)
            .unwrap()
        {
            SingleInstanceBind::Leader(srv) => srv,
            SingleInstanceBind::Forwarded => panic!("expected leader"),
        };
        let sock_path = PathBuf::from(leader.endpoint_label());
        assert_ne!(sock_path, deep_dir.join("rustcode-ipc.sock"));
        assert!(sock_path.as_os_str().as_bytes().len() <= 100);
        assert_eq!(
            std::fs::metadata(&sock_path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            std::fs::metadata(deep_dir.join("rustcode-ipc.token"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );

        let req = OpenRequest {
            paths: vec![PathBuf::from("/repo/src/main.rs")],
            goto: Vec::new(),
            new_window: false,
            reuse_window: true,
        };
        let forwarded = SingleInstanceIpc::try_bind_or_forward(&deep_dir, &req, None).unwrap();
        assert!(matches!(forwarded, SingleInstanceBind::Forwarded));
        assert_eq!(leader.drain_requests(), vec![req]);

        drop(leader);
        assert!(
            std::fs::symlink_metadata(&sock_path).is_err(),
            "fallback socket must be removed on Drop"
        );

        // Stale fallback socket file should be cleaned up and rebound cleanly.
        std::fs::write(&sock_path, b"stale").unwrap();
        let rebound = SingleInstanceIpc::try_bind_or_forward(&deep_dir, &initial, None).unwrap();
        assert!(matches!(rebound, SingleInstanceBind::Leader(_)));
        drop(rebound);
        assert!(std::fs::symlink_metadata(&sock_path).is_err());
    }
}
