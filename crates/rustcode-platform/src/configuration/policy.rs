//! Enterprise Policy / ADMX configuration layer loading.
//!
//! Provides cross-platform enterprise policy loading with highest configuration precedence
//! (above User, Workspace, Folder, and `[language]` settings):
//! - Cross-platform JSON policy file (`RUSTCODE_POLICY_FILE` env var or OS standard path:
//!   Windows `%PROGRAMDATA%\RustCode\policies.json`, macOS `/Library/Application Support/RustCode/policies.json`,
//!   Linux `/etc/rustcode/policies.json`).
//! - Windows Registry ADMX hook (`HKLM\SOFTWARE\Policies\RustCode` / `HKCU\SOFTWARE\Policies\RustCode`)
//!   and macOS Managed Preferences plist hook (`/Library/Managed Preferences/com.rustcode.plist`),
//!   abstracted behind [`EnterprisePolicyProvider`] so callers & tests can inject mock/custom
//!   providers while missing OS policies gracefully no-op (`Ok(None)`).

#![forbid(unsafe_code)]

use serde_json::{Map, Value};
use std::path::{Path, PathBuf};

/// Abstraction for reading enterprise/ADMX policy key-value overrides from OS or mock backends.
pub trait EnterprisePolicyProvider: Send + Sync {
    /// Load policy overrides as a JSON object (`{ "setting.key": value, ... }`).
    /// Returns `Ok(None)` gracefully when no policy is configured.
    fn load_policies(&self) -> Result<Option<Value>, String>;
}

/// Returns the default OS path for the cross-platform JSON enterprise policy file.
pub fn default_policy_json_path() -> PathBuf {
    if let Ok(custom) = std::env::var("RUSTCODE_POLICY_FILE") {
        let trimmed = custom.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    #[cfg(target_os = "windows")]
    {
        let base = std::env::var("PROGRAMDATA").unwrap_or_else(|_| r"C:\ProgramData".to_string());
        PathBuf::from(base).join("RustCode").join("policies.json")
    }
    #[cfg(target_os = "macos")]
    {
        PathBuf::from("/Library/Application Support/RustCode/policies.json")
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        PathBuf::from("/etc/rustcode/policies.json")
    }
}

/// Returns the default macOS Managed Preferences plist path (used on macOS or for inspection).
pub fn default_macos_managed_plist_path() -> PathBuf {
    PathBuf::from("/Library/Managed Preferences/com.rustcode.plist")
}

/// Windows Registry ADMX key paths checked for RustCode enterprise policies.
pub const WINDOWS_POLICY_REGISTRY_KEYS: &[&str] = &[
    r"HKLM\SOFTWARE\Policies\RustCode",
    r"HKCU\SOFTWARE\Policies\RustCode",
];

/// Load an enterprise policy JSON/JSONC file from `path`, returning `Ok(None)` when absent.
pub fn load_policy_json_file(path: &Path) -> Result<Option<Value>, String> {
    match std::fs::read_to_string(path) {
        Ok(content) => {
            let stripped = super::strip_json_comments(&content);
            let val: Value = serde_json::from_str(&stripped).map_err(|e| {
                format!("Failed to parse policy JSON '{}': {}", path.display(), e)
            })?;
            if !val.is_object() {
                return Err(format!(
                    "Enterprise policy file '{}' root must be a JSON object",
                    path.display()
                ));
            }
            Ok(Some(val))
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(format!(
            "Failed to read enterprise policy file '{}': {}",
            path.display(),
            err
        )),
    }
}

/// Parse a `reg query` output block (Windows ADMX Registry policy entries) into a JSON object.
/// Supports `REG_SZ`, `REG_EXPAND_SZ`, `REG_DWORD`, and `REG_QWORD` (decoding JSON-formatted
/// `REG_SZ` objects/arrays/booleans when valid, otherwise preserving string values).
pub fn parse_windows_reg_query_output(output: &str) -> Map<String, Value> {
    let mut map = Map::new();
    for line in output.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty()
            || trimmed.starts_with("HKEY_")
            || trimmed.starts_with("End of search")
        {
            continue;
        }
        let tokens: Vec<&str> = trimmed.split_whitespace().collect();
        if tokens.len() < 3 {
            continue;
        }
        let reg_type_idx = tokens.iter().position(|t| {
            matches!(
                *t,
                "REG_SZ" | "REG_EXPAND_SZ" | "REG_DWORD" | "REG_QWORD" | "REG_MULTI_SZ"
            )
        });
        let Some(idx) = reg_type_idx else {
            continue;
        };
        if idx == 0 || idx + 1 >= tokens.len() {
            continue;
        }
        let name = tokens[..idx].join(" ");
        let reg_type = tokens[idx];
        let raw_val = tokens[idx + 1..].join(" ");
        let value = match reg_type {
            "REG_DWORD" | "REG_QWORD" => {
                let parsed = if let Some(hex) =
                    raw_val.strip_prefix("0x").or_else(|| raw_val.strip_prefix("0X"))
                {
                    u64::from_str_radix(hex, 16).ok()
                } else {
                    raw_val.parse::<u64>().ok()
                };
                match parsed {
                    Some(n) => Value::Number(n.into()),
                    None => Value::String(raw_val),
                }
            }
            _ => {
                if let Ok(json_val) = serde_json::from_str::<Value>(&raw_val) {
                    json_val
                } else {
                    Value::String(raw_val)
                }
            }
        };
        map.insert(name, value);
    }
    map
}

/// Query Windows ADMX policy registry keys gracefully (returns `Ok(None)` on non-Windows or
/// when the registry keys do not exist).
pub fn load_windows_registry_policies() -> Result<Option<Value>, String> {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let mut combined = Map::new();
        // Query HKCU first, then HKLM so machine policy (HKLM) overrides user policy (HKCU).
        for reg_key in WINDOWS_POLICY_REGISTRY_KEYS.iter().rev() {
            let output = std::process::Command::new("reg")
                .args(["query", reg_key])
                .creation_flags(CREATE_NO_WINDOW)
                .output();
            if let Ok(out) = output {
                if out.status.success() {
                    let stdout = String::from_utf8_lossy(&out.stdout);
                    for (k, v) in parse_windows_reg_query_output(&stdout) {
                        combined.insert(k, v);
                    }
                }
            }
        }
        if combined.is_empty() {
            Ok(None)
        } else {
            Ok(Some(Value::Object(combined)))
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        Ok(None)
    }
}

/// Load macOS Managed Preferences plist via `plutil -convert json -o -` (returns `Ok(None)` on
/// non-macOS or when the plist does not exist).
pub fn load_macos_managed_plist(path: &Path) -> Result<Option<Value>, String> {
    #[cfg(target_os = "macos")]
    {
        if !path.is_file() {
            return Ok(None);
        }
        let output = std::process::Command::new("plutil")
            .args(["-convert", "json", "-o", "-", &path.to_string_lossy()])
            .output()
            .map_err(|e| format!("Failed to invoke plutil: {e}"))?;
        if !output.status.success() {
            return Ok(None);
        }
        let val: Value = serde_json::from_slice(&output.stdout)
            .map_err(|e| format!("Failed to parse converted plist JSON: {e}"))?;
        if val.is_object() {
            Ok(Some(val))
        } else {
            Ok(None)
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = path;
        Ok(None)
    }
}

/// Default system enterprise policy loader combining OS native policy stores
/// (Windows Registry ADMX / macOS Managed Preferences plist) and the cross-platform JSON file.
pub struct SystemEnterprisePolicyProvider {
    pub json_path: PathBuf,
    pub macos_plist_path: PathBuf,
}

impl Default for SystemEnterprisePolicyProvider {
    fn default() -> Self {
        Self {
            json_path: default_policy_json_path(),
            macos_plist_path: default_macos_managed_plist_path(),
        }
    }
}

impl EnterprisePolicyProvider for SystemEnterprisePolicyProvider {
    fn load_policies(&self) -> Result<Option<Value>, String> {
        let mut combined = Map::new();
        if let Some(Value::Object(json_map)) = load_policy_json_file(&self.json_path)? {
            for (k, v) in json_map {
                combined.insert(k, v);
            }
        }
        if let Some(Value::Object(plist_map)) = load_macos_managed_plist(&self.macos_plist_path)? {
            for (k, v) in plist_map {
                combined.insert(k, v);
            }
        }
        if let Some(Value::Object(reg_map)) = load_windows_registry_policies()? {
            for (k, v) in reg_map {
                combined.insert(k, v);
            }
        }
        if combined.is_empty() {
            Ok(None)
        } else {
            Ok(Some(Value::Object(combined)))
        }
    }
}

/// In-memory policy provider useful for deterministic tests and custom enterprise integrations.
#[derive(Debug, Clone)]
pub struct StaticEnterprisePolicyProvider {
    pub policies: Option<Value>,
}

impl EnterprisePolicyProvider for StaticEnterprisePolicyProvider {
    fn load_policies(&self) -> Result<Option<Value>, String> {
        Ok(self.policies.clone())
    }
}
