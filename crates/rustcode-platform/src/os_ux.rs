//! Native OS UX abstractions: `AppPaths` (`dirs`), `ClipboardBackend` (`arboard` + in-memory),
//! and `FileDialogBackend` (`#[cfg(feature = "desktop")] rfd` + deterministic mock).

use crate::fs::strip_windows_verbatim_prefix;
use parking_lot::{Mutex, RwLock};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppPaths {
    pub user_data_dir: PathBuf,
    pub settings_file: PathBuf,
    pub keybindings_file: PathBuf,
    pub extensions_dir: PathBuf,
    pub state_db_file: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspacePaths {
    pub root: PathBuf,
    pub vscode_dir: PathBuf,
    pub settings_file: PathBuf,
    pub extensions_dir: PathBuf,
    pub launch_file: PathBuf,
}

impl AppPaths {
    /// Resolve platform user-data/config paths using `dirs` with optional CLI overrides
    /// (`--user-data-dir`, `--extensions-dir`).
    pub fn resolve(
        user_data_dir_override: Option<&Path>,
        extensions_dir_override: Option<&Path>,
    ) -> Self {
        let user_data_dir = match user_data_dir_override {
            Some(dir) if !dir.as_os_str().is_empty() => {
                strip_windows_verbatim_prefix(dir.to_path_buf())
            }
            _ => Self::default_user_data_dir(),
        };

        let extensions_dir = match extensions_dir_override {
            Some(dir) if !dir.as_os_str().is_empty() => {
                strip_windows_verbatim_prefix(dir.to_path_buf())
            }
            _ => user_data_dir.join("extensions"),
        };

        Self {
            settings_file: user_data_dir.join("settings.json"),
            keybindings_file: user_data_dir.join("keybindings.json"),
            state_db_file: user_data_dir.join("state.db"),
            user_data_dir,
            extensions_dir,
        }
    }

    pub fn for_user_data_dir(dir: impl AsRef<Path>) -> Self {
        Self::resolve(Some(dir.as_ref()), None)
    }

    pub fn with_extensions_dir(mut self, dir: impl AsRef<Path>) -> Self {
        if !dir.as_ref().as_os_str().is_empty() {
            self.extensions_dir = strip_windows_verbatim_prefix(dir.as_ref().to_path_buf());
        }
        self
    }

    pub fn default_user_data_dir() -> PathBuf {
        let base = dirs::config_dir()
            .map(|dir| dir.join("rustcode"))
            .or_else(|| dirs::home_dir().map(|home| home.join(".rustcode")))
            .unwrap_or_else(|| PathBuf::from(".rustcode"));
        strip_windows_verbatim_prefix(base)
    }

    pub fn workspace_paths(workspace_root: impl AsRef<Path>) -> WorkspacePaths {
        let root = strip_windows_verbatim_prefix(workspace_root.as_ref().to_path_buf());
        let vscode_dir = root.join(".vscode");
        WorkspacePaths {
            settings_file: vscode_dir.join("settings.json"),
            extensions_dir: vscode_dir.join("extensions"),
            launch_file: vscode_dir.join("launch.json"),
            vscode_dir,
            root,
        }
    }

    pub fn profiles_dir(&self) -> PathBuf {
        self.user_data_dir.join("profiles")
    }

    pub fn secrets_dir(&self) -> PathBuf {
        self.user_data_dir.join("secrets")
    }

    pub fn trusted_folders_file(&self) -> PathBuf {
        self.user_data_dir.join("trusted-folders.json")
    }

    pub fn backups_dir(&self) -> PathBuf {
        self.user_data_dir.join("Backups")
    }

    pub fn crashes_dir(&self) -> PathBuf {
        self.user_data_dir.join("crashes")
    }

    pub fn argv_file(&self) -> PathBuf {
        self.user_data_dir.join("argv.json")
    }

    pub fn ensure_user_dirs(&self) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.user_data_dir)?;
        std::fs::create_dir_all(&self.extensions_dir)?;
        Ok(())
    }
}

impl WorkspacePaths {
    pub fn extensions_recommendations_file(&self) -> PathBuf {
        self.vscode_dir.join("extensions.json")
    }
}

impl Default for AppPaths {
    fn default() -> Self {
        Self::resolve(None, None)
    }
}

pub trait ClipboardBackend: Send + Sync {
    fn read_text(&self) -> Result<String, String>;
    fn write_text(&self, text: &str) -> Result<(), String>;
}

#[derive(Debug, Clone, Default)]
pub struct InMemoryClipboardBackend {
    text: Arc<RwLock<String>>,
}

impl InMemoryClipboardBackend {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_initial(text: impl Into<String>) -> Self {
        Self {
            text: Arc::new(RwLock::new(text.into())),
        }
    }
}

impl ClipboardBackend for InMemoryClipboardBackend {
    fn read_text(&self) -> Result<String, String> {
        Ok(self.text.read().clone())
    }

    fn write_text(&self, text: &str) -> Result<(), String> {
        *self.text.write() = text.to_string();
        Ok(())
    }
}

#[derive(Default)]
pub struct ArboardClipboardBackend {
    clipboard: Mutex<Option<arboard::Clipboard>>,
}

impl std::fmt::Debug for ArboardClipboardBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ArboardClipboardBackend").finish()
    }
}

impl ArboardClipboardBackend {
    pub fn new() -> Self {
        Self {
            clipboard: Mutex::new(None),
        }
    }

    fn with_clipboard<T, F>(&self, op: F) -> Result<T, String>
    where
        F: FnOnce(&mut arboard::Clipboard) -> Result<T, arboard::Error>,
    {
        let mut guard = self.clipboard.lock();
        if guard.is_none() {
            let created = arboard::Clipboard::new()
                .map_err(|err| format!("OS clipboard unavailable: {}", err))?;
            *guard = Some(created);
        }

        let clipboard = guard.as_mut().expect("clipboard initialized above");
        match op(clipboard) {
            Ok(val) => Ok(val),
            Err(err) => {
                // Drop cached handle so next attempt can recover if display/clipboard reset.
                *guard = None;
                Err(format!("OS clipboard error: {}", err))
            }
        }
    }
}

impl ClipboardBackend for ArboardClipboardBackend {
    fn read_text(&self) -> Result<String, String> {
        self.with_clipboard(|cb| cb.get_text())
    }

    fn write_text(&self, text: &str) -> Result<(), String> {
        self.with_clipboard(|cb| cb.set_text(text))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FileDialogOptions {
    pub title: Option<String>,
    pub default_directory: Option<PathBuf>,
    pub default_file_name: Option<String>,
    pub filters: Vec<(String, Vec<String>)>,
}

pub trait FileDialogBackend: Send + Sync {
    fn pick_open_file(&self, options: &FileDialogOptions) -> Option<PathBuf>;
    fn pick_open_folder(&self, options: &FileDialogOptions) -> Option<PathBuf>;
    fn pick_save_file(&self, options: &FileDialogOptions) -> Option<PathBuf>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileDialogRequestKind {
    OpenFile,
    OpenFolder,
    SaveFile,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedDialogRequest {
    pub kind: FileDialogRequestKind,
    pub options: FileDialogOptions,
}

pub type FileDialogCallback = Arc<dyn Fn(&FileDialogOptions) -> Option<PathBuf> + Send + Sync>;

#[derive(Default)]
struct MockFileDialogState {
    open_file_queue: VecDeque<Option<PathBuf>>,
    open_folder_queue: VecDeque<Option<PathBuf>>,
    save_file_queue: VecDeque<Option<PathBuf>>,
    open_file_callback: Option<FileDialogCallback>,
    open_folder_callback: Option<FileDialogCallback>,
    save_file_callback: Option<FileDialogCallback>,
    recorded: Vec<RecordedDialogRequest>,
}

#[derive(Clone, Default)]
pub struct MockFileDialogBackend {
    state: Arc<Mutex<MockFileDialogState>>,
}

impl std::fmt::Debug for MockFileDialogBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MockFileDialogBackend").finish()
    }
}

impl MockFileDialogBackend {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push_open_file(&self, result: Option<PathBuf>) {
        self.state.lock().open_file_queue.push_back(result);
    }

    pub fn push_open_folder(&self, result: Option<PathBuf>) {
        self.state.lock().open_folder_queue.push_back(result);
    }

    pub fn push_save_file(&self, result: Option<PathBuf>) {
        self.state.lock().save_file_queue.push_back(result);
    }

    pub fn set_open_file_callback<F>(&self, cb: F)
    where
        F: Fn(&FileDialogOptions) -> Option<PathBuf> + Send + Sync + 'static,
    {
        self.state.lock().open_file_callback = Some(Arc::new(cb));
    }

    pub fn set_open_folder_callback<F>(&self, cb: F)
    where
        F: Fn(&FileDialogOptions) -> Option<PathBuf> + Send + Sync + 'static,
    {
        self.state.lock().open_folder_callback = Some(Arc::new(cb));
    }

    pub fn set_save_file_callback<F>(&self, cb: F)
    where
        F: Fn(&FileDialogOptions) -> Option<PathBuf> + Send + Sync + 'static,
    {
        self.state.lock().save_file_callback = Some(Arc::new(cb));
    }

    pub fn recorded_requests(&self) -> Vec<RecordedDialogRequest> {
        self.state.lock().recorded.clone()
    }

    pub fn clear_recorded_requests(&self) {
        self.state.lock().recorded.clear();
    }
}

impl FileDialogBackend for MockFileDialogBackend {
    fn pick_open_file(&self, options: &FileDialogOptions) -> Option<PathBuf> {
        let cb = {
            let mut guard = self.state.lock();
            guard.recorded.push(RecordedDialogRequest {
                kind: FileDialogRequestKind::OpenFile,
                options: options.clone(),
            });
            if let Some(queued) = guard.open_file_queue.pop_front() {
                return queued;
            }
            guard.open_file_callback.clone()
        };
        cb.and_then(|f| f(options))
    }

    fn pick_open_folder(&self, options: &FileDialogOptions) -> Option<PathBuf> {
        let cb = {
            let mut guard = self.state.lock();
            guard.recorded.push(RecordedDialogRequest {
                kind: FileDialogRequestKind::OpenFolder,
                options: options.clone(),
            });
            if let Some(queued) = guard.open_folder_queue.pop_front() {
                return queued;
            }
            guard.open_folder_callback.clone()
        };
        cb.and_then(|f| f(options))
    }

    fn pick_save_file(&self, options: &FileDialogOptions) -> Option<PathBuf> {
        let cb = {
            let mut guard = self.state.lock();
            guard.recorded.push(RecordedDialogRequest {
                kind: FileDialogRequestKind::SaveFile,
                options: options.clone(),
            });
            if let Some(queued) = guard.save_file_queue.pop_front() {
                return queued;
            }
            guard.save_file_callback.clone()
        };
        cb.and_then(|f| f(options))
    }
}

#[cfg(feature = "desktop")]
#[derive(Debug, Default, Clone, Copy)]
pub struct RfdFileDialogBackend;

#[cfg(feature = "desktop")]
impl RfdFileDialogBackend {
    pub fn new() -> Self {
        Self
    }

    fn build_dialog(options: &FileDialogOptions) -> rfd::FileDialog {
        let mut dialog = rfd::FileDialog::new();
        if let Some(title) = &options.title {
            dialog = dialog.set_title(title);
        }
        if let Some(dir) = &options.default_directory {
            dialog = dialog.set_directory(dir);
        }
        if let Some(file_name) = &options.default_file_name {
            dialog = dialog.set_file_name(file_name);
        }
        for (name, exts) in &options.filters {
            let ext_refs: Vec<&str> = exts.iter().map(String::as_str).collect();
            dialog = dialog.add_filter(name, &ext_refs);
        }
        dialog
    }
}

#[cfg(feature = "desktop")]
impl FileDialogBackend for RfdFileDialogBackend {
    fn pick_open_file(&self, options: &FileDialogOptions) -> Option<PathBuf> {
        Self::build_dialog(options).pick_file()
    }

    fn pick_open_folder(&self, options: &FileDialogOptions) -> Option<PathBuf> {
        Self::build_dialog(options).pick_folder()
    }

    fn pick_save_file(&self, options: &FileDialogOptions) -> Option<PathBuf> {
        Self::build_dialog(options).save_file()
    }
}

/// Abstract secret storage backend for VS Code `ExtensionContext.secrets`.
pub trait SecretStorageBackend: Send + Sync {
    fn get_secret(&self, account: &str) -> Result<Option<String>, String>;
    fn set_secret(&self, account: &str, value: &str) -> Result<(), String>;
    fn delete_secret(&self, account: &str) -> Result<(), String>;
}

/// Deterministic in-memory secret storage backend for headless execution and tests.
#[derive(Debug, Clone, Default)]
pub struct InMemorySecretStorageBackend {
    entries: Arc<RwLock<std::collections::BTreeMap<String, String>>>,
}

impl InMemorySecretStorageBackend {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn list_accounts(&self) -> Vec<String> {
        self.entries.read().keys().cloned().collect()
    }

    pub fn len(&self) -> usize {
        self.entries.read().len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.read().is_empty()
    }
}

impl SecretStorageBackend for InMemorySecretStorageBackend {
    fn get_secret(&self, account: &str) -> Result<Option<String>, String> {
        validate_secret_account(account)?;
        Ok(self.entries.read().get(account).cloned())
    }

    fn set_secret(&self, account: &str, value: &str) -> Result<(), String> {
        validate_secret_account(account)?;
        self.entries
            .write()
            .insert(account.to_string(), value.to_string());
        Ok(())
    }

    fn delete_secret(&self, account: &str) -> Result<(), String> {
        validate_secret_account(account)?;
        self.entries.write().remove(account);
        Ok(())
    }
}

fn validate_secret_account(account: &str) -> Result<(), String> {
    if account.trim().is_empty() {
        return Err("Secret account identifier cannot be empty".to_string());
    }
    Ok(())
}

fn encode_secret_filename(account: &str) -> String {
    let mut out = String::with_capacity(account.len() * 2 + 4);
    for b in account.as_bytes() {
        out.push_str(&format!("{:02x}", b));
    }
    out.push_str(".sec");
    out
}

const SECRET_ENVELOPE_DPAPI_PREFIX: &str = "RCSEC1:";
const SECRET_ENVELOPE_OBFUSCATED_PREFIX: &str = "RCSEC0:";
const RCSEC0_MASK: &[u8] = b"RustCode-RCSEC0-Obfuscation-v1!";

fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0];
        let b1 = chunk.get(1).copied().unwrap_or(0);
        let b2 = chunk.get(2).copied().unwrap_or(0);
        out.push(TABLE[(b0 >> 2) as usize] as char);
        out.push(TABLE[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[(((b1 & 0x0f) << 2) | (b2 >> 6)) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(b2 & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn decode_base64_char(b: u8) -> Result<u8, String> {
    match b {
        b'A'..=b'Z' => Ok(b - b'A'),
        b'a'..=b'z' => Ok(b - b'a' + 26),
        b'0'..=b'9' => Ok(b - b'0' + 52),
        b'+' => Ok(62),
        b'/' => Ok(63),
        _ => Err(format!("Invalid base64 character '{}'", b as char)),
    }
}

fn decode_base64(input: &str) -> Result<Vec<u8>, String> {
    let filtered: Vec<u8> = input
        .bytes()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    if !filtered.len().is_multiple_of(4) {
        return Err("Invalid base64 length".to_string());
    }
    let mut out = Vec::with_capacity((filtered.len() / 4) * 3);
    let total_chunks = filtered.len() / 4;
    for (idx, chunk) in filtered.as_chunks::<4>().0.iter().enumerate() {
        let is_last = idx + 1 == total_chunks;
        if chunk[0] == b'=' || chunk[1] == b'=' {
            return Err("Invalid base64 padding".to_string());
        }
        let v0 = decode_base64_char(chunk[0])?;
        let v1 = decode_base64_char(chunk[1])?;
        out.push((v0 << 2) | (v1 >> 4));
        if chunk[2] == b'=' {
            if chunk[3] != b'=' || !is_last {
                return Err("Invalid base64 padding".to_string());
            }
            continue;
        }
        let v2 = decode_base64_char(chunk[2])?;
        out.push(((v1 & 0x0f) << 4) | (v2 >> 2));
        if chunk[3] == b'=' {
            if !is_last {
                return Err("Invalid base64 padding".to_string());
            }
            continue;
        }
        let v3 = decode_base64_char(chunk[3])?;
        out.push(((v2 & 0x03) << 6) | v3);
    }
    Ok(out)
}

fn xor_rcsec0(bytes: &[u8]) -> Vec<u8> {
    bytes
        .iter()
        .enumerate()
        .map(|(i, b)| b ^ RCSEC0_MASK[i % RCSEC0_MASK.len()])
        .collect()
}

/// Encode a secret into an obfuscated `RCSEC0:` envelope (NOT cryptographic encryption;
/// protected only by Unix 0600 file permissions when no OS keyring daemon is available).
#[cfg(any(not(windows), test))]
fn encode_rcsec0_envelope(value: &str) -> String {
    let obfuscated = xor_rcsec0(value.as_bytes());
    format!(
        "{}{}",
        SECRET_ENVELOPE_OBFUSCATED_PREFIX,
        encode_base64(&obfuscated)
    )
}

fn decode_rcsec0_envelope(payload_b64: &str) -> Result<String, String> {
    let obfuscated = decode_base64(payload_b64)?;
    let raw = xor_rcsec0(&obfuscated);
    String::from_utf8(raw).map_err(|e| format!("Decoded RCSEC0 secret is not UTF-8: {}", e))
}

#[cfg(windows)]
fn dpapi_encrypt(plaintext: &[u8]) -> Result<Vec<u8>, String> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CryptProtectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };

    let mut empty_sentinel = [0u8; 1];
    let data_in = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(plaintext.len())
            .map_err(|_| "Secret exceeds maximum DPAPI payload size".to_string())?,
        pbData: if plaintext.is_empty() {
            empty_sentinel.as_mut_ptr()
        } else {
            plaintext.as_ptr().cast_mut()
        },
    };
    let mut data_out = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };
    // SAFETY: `data_in` references `plaintext` (or null with cbData == 0) for the call;
    // DPAPI allocates `data_out.pbData`, which we copy out and free via `LocalFree`.
    let ok = unsafe {
        CryptProtectData(
            &data_in,
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut data_out,
        )
    };
    if ok == 0 {
        return Err("Windows DPAPI CryptProtectData failed".to_string());
    }
    if data_out.pbData.is_null() {
        return Ok(Vec::new());
    }
    let len = data_out.cbData as usize;
    // SAFETY: `CryptProtectData` succeeded and returned `cbData` bytes at `pbData`.
    let out = if len > 0 {
        unsafe { std::slice::from_raw_parts(data_out.pbData, len) }.to_vec()
    } else {
        Vec::new()
    };
    // SAFETY: Buffer was allocated by `CryptProtectData` and must be freed with `LocalFree`.
    let _ = unsafe { LocalFree(data_out.pbData.cast()) };
    Ok(out)
}

#[cfg(windows)]
fn dpapi_decrypt(ciphertext: &[u8]) -> Result<Vec<u8>, String> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };

    let data_in = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(ciphertext.len())
            .map_err(|_| "Encrypted secret exceeds maximum DPAPI payload size".to_string())?,
        pbData: if ciphertext.is_empty() {
            std::ptr::null_mut()
        } else {
            ciphertext.as_ptr().cast_mut()
        },
    };
    let mut data_out = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };
    // SAFETY: `data_in` references `ciphertext` (or null with cbData == 0) for the call;
    // DPAPI allocates `data_out.pbData`, which we copy out and free via `LocalFree`.
    let ok = unsafe {
        CryptUnprotectData(
            &data_in,
            std::ptr::null_mut(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut data_out,
        )
    };
    if ok == 0 {
        return Err("Windows DPAPI CryptUnprotectData failed".to_string());
    }
    if data_out.pbData.is_null() {
        return Ok(Vec::new());
    }
    let len = data_out.cbData as usize;
    // SAFETY: `CryptUnprotectData` succeeded and returned `cbData` bytes at `pbData`.
    let out = if len > 0 {
        unsafe { std::slice::from_raw_parts(data_out.pbData, len) }.to_vec()
    } else {
        Vec::new()
    };
    // SAFETY: Buffer was allocated by `CryptUnprotectData` and must be freed with `LocalFree`.
    let _ = unsafe { LocalFree(data_out.pbData.cast()) };
    Ok(out)
}

#[cfg(windows)]
fn encode_file_secret_envelope(value: &str) -> Result<String, String> {
    let encrypted = dpapi_encrypt(value.as_bytes())?;
    Ok(format!(
        "{}{}",
        SECRET_ENVELOPE_DPAPI_PREFIX,
        encode_base64(&encrypted)
    ))
}

#[cfg(not(windows))]
fn encode_file_secret_envelope(value: &str) -> Result<String, String> {
    Ok(encode_rcsec0_envelope(value))
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum DecodedSecretFile {
    Envelope(String),
    LegacyPlaintext(String),
}

fn decode_file_secret_envelope(raw: &str) -> Result<DecodedSecretFile, String> {
    let trimmed = raw.trim_end_matches(&['\r', '\n'][..]);
    if let Some(payload) = trimmed.strip_prefix(SECRET_ENVELOPE_DPAPI_PREFIX) {
        #[cfg(windows)]
        {
            let encrypted = decode_base64(payload)?;
            let plain_bytes = dpapi_decrypt(&encrypted)?;
            let plain = String::from_utf8(plain_bytes)
                .map_err(|e| format!("Decrypted DPAPI secret is not UTF-8: {}", e))?;
            return Ok(DecodedSecretFile::Envelope(plain));
        }
        #[cfg(not(windows))]
        {
            let _ = payload;
            return Err("Secret uses Windows DPAPI envelope (RCSEC1) and cannot be decrypted on this platform".to_string());
        }
    }
    if let Some(payload) = trimmed.strip_prefix(SECRET_ENVELOPE_OBFUSCATED_PREFIX) {
        return decode_rcsec0_envelope(payload).map(DecodedSecretFile::Envelope);
    }
    Ok(DecodedSecretFile::LegacyPlaintext(raw.to_string()))
}

/// Desktop secret storage backend backed by the OS keyring (`secret-tool` on Linux,
/// `/usr/bin/security` Keychain on macOS, DPAPI on Windows) with versioned file fallback
/// inside `AppPaths::secrets_dir()`:
/// - Windows: `RCSEC1:<base64>` encrypted via user-scoped DPAPI (`CryptProtectData`).
/// - Unix fallback (when headless / no keyring daemon): mode `0600` file using `RCSEC0:<base64>`
///   (obfuscated, explicitly not cryptographically encrypted).
/// - Legacy plaintext `.sec` files are transparently migrated on read.
#[derive(Debug, Clone)]
pub struct OsKeyringSecretStorageBackend {
    service_name: String,
    secrets_dir: PathBuf,
    use_native_keyring: bool,
    cache: Arc<RwLock<std::collections::BTreeMap<String, String>>>,
}

impl OsKeyringSecretStorageBackend {
    pub fn new(service_name: impl Into<String>, secrets_dir: impl AsRef<Path>) -> Self {
        Self {
            service_name: service_name.into(),
            secrets_dir: strip_windows_verbatim_prefix(secrets_dir.as_ref().to_path_buf()),
            use_native_keyring: cfg!(feature = "desktop"),
            cache: Arc::new(RwLock::new(std::collections::BTreeMap::new())),
        }
    }

    /// Create a strictly file-vault-backed secret store without shelling out to OS helpers
    /// (`secret-tool` / `security`). Still uses Windows DPAPI (`RCSEC1`) on Windows and
    /// `RCSEC0` (mode 0600) on Unix so secrets are never written in plaintext.
    pub fn file_backed_only(service_name: impl Into<String>, secrets_dir: impl AsRef<Path>) -> Self {
        Self {
            service_name: service_name.into(),
            secrets_dir: strip_windows_verbatim_prefix(secrets_dir.as_ref().to_path_buf()),
            use_native_keyring: false,
            cache: Arc::new(RwLock::new(std::collections::BTreeMap::new())),
        }
    }

    pub fn service_name(&self) -> &str {
        &self.service_name
    }

    pub fn secrets_dir(&self) -> &Path {
        &self.secrets_dir
    }

    fn secret_file_path(&self, account: &str) -> PathBuf {
        self.secrets_dir.join(encode_secret_filename(account))
    }

    fn write_fallback_file(&self, path: &Path, value: &str) -> Result<(), String> {
        let encoded = encode_file_secret_envelope(value)?;
        std::fs::create_dir_all(&self.secrets_dir).map_err(|e| e.to_string())?;
        std::fs::write(path, encoded.as_bytes()).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
        }
        Ok(())
    }

    #[cfg(target_os = "linux")]
    fn try_native_get(&self, account: &str) -> Option<String> {
        if !self.use_native_keyring {
            return None;
        }
        let out = std::process::Command::new("secret-tool")
            .args(["lookup", "service", &self.service_name, "account", account])
            .output()
            .ok()?;
        if out.status.success() {
            Some(String::from_utf8_lossy(&out.stdout).to_string())
        } else {
            None
        }
    }

    #[cfg(target_os = "macos")]
    fn try_native_get(&self, account: &str) -> Option<String> {
        if !self.use_native_keyring {
            return None;
        }
        let out = std::process::Command::new("/usr/bin/security")
            .args([
                "find-generic-password",
                "-s",
                &self.service_name,
                "-a",
                account,
                "-w",
            ])
            .output()
            .ok()?;
        if out.status.success() {
            let text = String::from_utf8_lossy(&out.stdout);
            let stripped = text
                .strip_suffix("\r\n")
                .or_else(|| text.strip_suffix('\n'))
                .unwrap_or(&text);
            Some(stripped.to_string())
        } else {
            None
        }
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    fn try_native_get(&self, _account: &str) -> Option<String> {
        let _ = self.use_native_keyring;
        None
    }

    #[cfg(target_os = "linux")]
    fn try_native_set(&self, account: &str, value: &str) -> bool {
        use std::io::Write;
        if !self.use_native_keyring {
            return false;
        }
        let Ok(mut child) = std::process::Command::new("secret-tool")
            .args([
                "store",
                "--label",
                &format!("{}: {}", self.service_name, account),
                "service",
                &self.service_name,
                "account",
                account,
            ])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
        else {
            return false;
        };
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(value.as_bytes());
        }
        child.wait().map(|s| s.success()).unwrap_or(false)
    }

    #[cfg(target_os = "macos")]
    fn try_native_set(&self, account: &str, value: &str) -> bool {
        if !self.use_native_keyring || value.contains('\0') {
            return false;
        }
        // Trade-off: `/usr/bin/security add-generic-password -w <secret>` exposes `<secret>` in
        // argv while the short-lived child process runs (matching VS Code's keytar fallback);
        // values containing NUL bytes cannot pass via argv and fall back to the RCSEC0 file store.
        std::process::Command::new("/usr/bin/security")
            .args([
                "add-generic-password",
                "-U",
                "-s",
                &self.service_name,
                "-a",
                account,
                "-w",
                value,
            ])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    fn try_native_set(&self, _account: &str, _value: &str) -> bool {
        let _ = self.use_native_keyring;
        false
    }

    #[cfg(target_os = "linux")]
    fn try_native_delete(&self, account: &str) {
        if !self.use_native_keyring {
            return;
        }
        let _ = std::process::Command::new("secret-tool")
            .args(["clear", "service", &self.service_name, "account", account])
            .output();
    }

    #[cfg(target_os = "macos")]
    fn try_native_delete(&self, account: &str) {
        if !self.use_native_keyring {
            return;
        }
        let _ = std::process::Command::new("/usr/bin/security")
            .args(["delete-generic-password", "-s", &self.service_name, "-a", account])
            .output();
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    fn try_native_delete(&self, _account: &str) {}
}

impl SecretStorageBackend for OsKeyringSecretStorageBackend {
    fn get_secret(&self, account: &str) -> Result<Option<String>, String> {
        validate_secret_account(account)?;
        if let Some(val) = self.cache.read().get(account) {
            return Ok(Some(val.clone()));
        }
        if let Some(val) = self.try_native_get(account) {
            self.cache.write().insert(account.to_string(), val.clone());
            return Ok(Some(val));
        }
        let path = self.secret_file_path(account);
        match std::fs::read_to_string(&path) {
            Ok(raw) => match decode_file_secret_envelope(&raw)? {
                DecodedSecretFile::Envelope(val) => {
                    self.cache.write().insert(account.to_string(), val.clone());
                    Ok(Some(val))
                }
                DecodedSecretFile::LegacyPlaintext(val) => {
                    // Transparently migrate legacy plaintext `.sec` files on read.
                    if self.try_native_set(account, &val) {
                        let _ = std::fs::remove_file(&path);
                    } else {
                        let _ = self.write_fallback_file(&path, &val);
                    }
                    self.cache.write().insert(account.to_string(), val.clone());
                    Ok(Some(val))
                }
            },
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(format!("Failed to read secret file '{}': {}", path.display(), err)),
        }
    }

    fn set_secret(&self, account: &str, value: &str) -> Result<(), String> {
        validate_secret_account(account)?;
        self.cache
            .write()
            .insert(account.to_string(), value.to_string());
        let path = self.secret_file_path(account);
        if self.try_native_set(account, value) {
            // Do not keep a duplicate file copy on disk when the OS keyring accepted it.
            let _ = std::fs::remove_file(&path);
            return Ok(());
        }
        self.write_fallback_file(&path, value)
    }

    fn delete_secret(&self, account: &str) -> Result<(), String> {
        validate_secret_account(account)?;
        self.cache.write().remove(account);
        self.try_native_delete(account);
        let path = self.secret_file_path(account);
        if path.exists() {
            std::fs::remove_file(&path).map_err(|e| e.to_string())?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_app_paths_resolution_and_overrides() {
        let defaults = AppPaths::resolve(None, None);
        assert!(defaults.settings_file.ends_with("settings.json"));
        assert!(defaults.keybindings_file.ends_with("keybindings.json"));
        assert!(defaults.extensions_dir.ends_with("extensions"));
        assert!(defaults.state_db_file.ends_with("state.db"));
        assert_eq!(
            defaults.settings_file.parent(),
            Some(defaults.user_data_dir.as_path())
        );

        let custom_data = PathBuf::from("/tmp/custom-rustcode-data");
        let custom_ext = PathBuf::from("/tmp/custom-rustcode-exts");
        let overridden = AppPaths::resolve(Some(&custom_data), Some(&custom_ext));
        assert_eq!(overridden.user_data_dir, custom_data);
        assert_eq!(overridden.settings_file, custom_data.join("settings.json"));
        assert_eq!(
            overridden.keybindings_file,
            custom_data.join("keybindings.json")
        );
        assert_eq!(overridden.state_db_file, custom_data.join("state.db"));
        assert_eq!(overridden.extensions_dir, custom_ext);

        let ws = AppPaths::workspace_paths(Path::new("/projects/demo"));
        assert_eq!(ws.vscode_dir, PathBuf::from("/projects/demo/.vscode"));
        assert_eq!(
            ws.settings_file,
            PathBuf::from("/projects/demo/.vscode/settings.json")
        );
        assert_eq!(
            ws.extensions_dir,
            PathBuf::from("/projects/demo/.vscode/extensions")
        );
        assert_eq!(
            ws.launch_file,
            PathBuf::from("/projects/demo/.vscode/launch.json")
        );
    }

    #[test]
    fn test_in_memory_clipboard_backend() {
        let cb = InMemoryClipboardBackend::new();
        assert_eq!(cb.read_text().unwrap(), "");
        cb.write_text("hello rustcode").unwrap();
        assert_eq!(cb.read_text().unwrap(), "hello rustcode");

        let seeded = InMemoryClipboardBackend::with_initial("seed");
        assert_eq!(seeded.read_text().unwrap(), "seed");
    }

    #[test]
    fn test_mock_file_dialog_backend_queue_and_callbacks() {
        let dialog = MockFileDialogBackend::new();
        dialog.push_open_file(Some(PathBuf::from("/ws/main.rs")));
        dialog.push_open_file(None);
        dialog.push_open_folder(Some(PathBuf::from("/ws")));
        dialog.set_save_file_callback(|opts| {
            opts.default_file_name
                .as_ref()
                .map(|name| PathBuf::from("/saved").join(name))
        });

        let open_opts = FileDialogOptions {
            title: Some("Open File".to_string()),
            ..Default::default()
        };
        assert_eq!(
            dialog.pick_open_file(&open_opts),
            Some(PathBuf::from("/ws/main.rs"))
        );
        assert_eq!(dialog.pick_open_file(&open_opts), None);
        assert_eq!(
            dialog.pick_open_folder(&FileDialogOptions::default()),
            Some(PathBuf::from("/ws"))
        );
        assert_eq!(
            dialog.pick_save_file(&FileDialogOptions {
                default_file_name: Some("notes.md".to_string()),
                ..Default::default()
            }),
            Some(PathBuf::from("/saved/notes.md"))
        );

        let reqs = dialog.recorded_requests();
        assert_eq!(reqs.len(), 4);
        assert_eq!(reqs[0].kind, FileDialogRequestKind::OpenFile);
        assert_eq!(reqs[2].kind, FileDialogRequestKind::OpenFolder);
        assert_eq!(reqs[3].kind, FileDialogRequestKind::SaveFile);
    }

    #[test]
    fn test_paths_and_secret_storage_backends() {
        let dir =
            std::env::temp_dir().join(format!("rustcode_secrets_{}", uuid::Uuid::new_v4()));
        let app_paths = AppPaths::for_user_data_dir(&dir);
        assert!(app_paths.profiles_dir().ends_with("profiles"));
        assert!(app_paths.secrets_dir().ends_with("secrets"));
        let ws = AppPaths::workspace_paths(Path::new("/demo"));
        assert!(ws.extensions_recommendations_file().ends_with("extensions.json"));

        let mem = InMemorySecretStorageBackend::new();
        assert!(mem.get_secret("ext:token").unwrap().is_none());
        mem.set_secret("ext:token", "secret-123").unwrap();
        assert_eq!(mem.get_secret("ext:token").unwrap().as_deref(), Some("secret-123"));
        assert_eq!(mem.len(), 1);
        mem.delete_secret("ext:token").unwrap();
        assert!(mem.get_secret("ext:token").unwrap().is_none());
        assert!(mem.set_secret("", "bad").is_err());

        let os_vault =
            OsKeyringSecretStorageBackend::file_backed_only("rustcode", app_paths.secrets_dir());
        os_vault
            .set_secret("github.copilot/token:user/../../../escape", "tok_xyz")
            .unwrap();
        let secret_file = app_paths
            .secrets_dir()
            .join(encode_secret_filename("github.copilot/token:user/../../../escape"));
        let on_disk = std::fs::read_to_string(&secret_file).unwrap();
        assert!(!on_disk.contains("tok_xyz"), "secret must never be stored in plaintext");
        #[cfg(windows)]
        assert!(on_disk.starts_with(SECRET_ENVELOPE_DPAPI_PREFIX));
        #[cfg(not(windows))]
        assert!(on_disk.starts_with(SECRET_ENVELOPE_OBFUSCATED_PREFIX));
        let reloaded =
            OsKeyringSecretStorageBackend::file_backed_only("rustcode", app_paths.secrets_dir());
        assert_eq!(
            reloaded
                .get_secret("github.copilot/token:user/../../../escape")
                .unwrap()
                .as_deref(),
            Some("tok_xyz")
        );
        reloaded
            .delete_secret("github.copilot/token:user/../../../escape")
            .unwrap();
        assert!(reloaded
            .get_secret("github.copilot/token:user/../../../escape")
            .unwrap()
            .is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_secret_envelope_format_and_legacy_migration() {
        let env = encode_rcsec0_envelope("token-alpha\nwith-utf8-✓");
        assert!(env.starts_with(SECRET_ENVELOPE_OBFUSCATED_PREFIX));
        assert!(!env.contains("token-alpha"));
        assert_eq!(
            decode_file_secret_envelope(&env).unwrap(),
            DecodedSecretFile::Envelope("token-alpha\nwith-utf8-✓".to_string())
        );
        assert!(decode_base64("not!valid").is_err());

        // Legacy plaintext migration on read
        let dir =
            std::env::temp_dir().join(format!("rustcode_sec_mig_{}", uuid::Uuid::new_v4()));
        let app_paths = AppPaths::for_user_data_dir(&dir);
        std::fs::create_dir_all(app_paths.secrets_dir()).unwrap();
        let legacy_file = app_paths
            .secrets_dir()
            .join(encode_secret_filename("legacy.account"));
        std::fs::write(&legacy_file, "plaintext-legacy-secret").unwrap();

        let store =
            OsKeyringSecretStorageBackend::file_backed_only("rustcode", app_paths.secrets_dir());
        let read = store.get_secret("legacy.account").unwrap();
        assert_eq!(read.as_deref(), Some("plaintext-legacy-secret"));

        let migrated_disk = std::fs::read_to_string(&legacy_file).unwrap();
        assert!(!migrated_disk.contains("plaintext-legacy-secret"));
        #[cfg(windows)]
        assert!(migrated_disk.starts_with(SECRET_ENVELOPE_DPAPI_PREFIX));
        #[cfg(not(windows))]
        assert!(migrated_disk.starts_with(SECRET_ENVELOPE_OBFUSCATED_PREFIX));

        let store2 =
            OsKeyringSecretStorageBackend::file_backed_only("rustcode", app_paths.secrets_dir());
        assert_eq!(
            store2.get_secret("legacy.account").unwrap().as_deref(),
            Some("plaintext-legacy-secret")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn test_windows_dpapi_secret_round_trip() {
        let encrypted = dpapi_encrypt(b"super-secret-dpapi-payload-123").unwrap();
        assert_ne!(encrypted.as_slice(), b"super-secret-dpapi-payload-123");
        let decrypted = dpapi_decrypt(&encrypted).unwrap();
        assert_eq!(decrypted, b"super-secret-dpapi-payload-123");

        let empty_enc = dpapi_encrypt(b"").unwrap();
        assert_eq!(dpapi_decrypt(&empty_enc).unwrap(), b"");

        assert!(dpapi_decrypt(b"corrupt-dpapi-blob").is_err());
    }
}
