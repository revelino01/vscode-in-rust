#![forbid(unsafe_code)]
//! OS terminal profile detection and user profile override resolution
//! (`terminal.integrated.profiles.<windows|osx|linux>` and `defaultProfile.<os>`).

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TerminalProfilePlatform {
    Windows,
    Osx,
    Linux,
}

impl TerminalProfilePlatform {
    pub const fn current() -> Self {
        #[cfg(target_os = "windows")]
        {
            Self::Windows
        }
        #[cfg(target_os = "macos")]
        {
            Self::Osx
        }
        #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
        {
            Self::Linux
        }
    }

    pub const fn profiles_setting_key(self) -> &'static str {
        match self {
            Self::Windows => "terminal.integrated.profiles.windows",
            Self::Osx => "terminal.integrated.profiles.osx",
            Self::Linux => "terminal.integrated.profiles.linux",
        }
    }

    pub const fn default_profile_setting_key(self) -> &'static str {
        match self {
            Self::Windows => "terminal.integrated.defaultProfile.windows",
            Self::Osx => "terminal.integrated.defaultProfile.osx",
            Self::Linux => "terminal.integrated.defaultProfile.linux",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalProfile {
    pub id: String,
    pub name: String,
    pub path: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, Option<String>>,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub color: Option<String>,
    #[serde(default)]
    pub override_name: bool,
    #[serde(default)]
    pub is_auto_detected: bool,
    #[serde(default)]
    pub is_contributed: bool,
    #[serde(default)]
    pub source: Option<String>,
}

/// User-configured override matching a single entry in `terminal.integrated.profiles.<os>`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserTerminalProfileOverride {
    /// When `true` (corresponding to `null` in settings.json), removes the auto-detected profile.
    #[serde(default)]
    pub disabled: bool,
    /// Candidate executable paths tried in order (matches VS Code `string | string[]`).
    #[serde(default)]
    pub paths: Vec<String>,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub args: Option<Vec<String>>,
    #[serde(default)]
    pub env: BTreeMap<String, Option<String>>,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub color: Option<String>,
    #[serde(default)]
    pub override_name: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalProfileRegistry {
    platform: TerminalProfilePlatform,
    profiles: Vec<TerminalProfile>,
    default_profile_name: Option<String>,
}

impl Default for TerminalProfileRegistry {
    fn default() -> Self {
        Self::detect()
    }
}

impl TerminalProfileRegistry {
    /// Auto-detect installed shells on the current OS.
    /// On Windows, PowerShell (`pwsh` preferred, else Windows PowerShell) is the default profile.
    pub fn detect() -> Self {
        let platform = TerminalProfilePlatform::current();
        Self::detect_for_platform_with_probe(
            platform,
            |key| std::env::var(key).ok(),
            |candidate| {
                let p = Path::new(candidate);
                if candidate.contains('/') || candidate.contains('\\') {
                    p.is_file()
                } else {
                    crate::find_in_path(candidate)
                }
            },
        )
    }

    /// Deterministic platform shell probe suitable for cross-platform unit testing.
    pub fn detect_for_platform_with_probe<E, P>(
        platform: TerminalProfilePlatform,
        env_var: E,
        exists: P,
    ) -> Self
    where
        E: Fn(&str) -> Option<String>,
        P: Fn(&str) -> bool,
    {
        let mut profiles = Vec::new();

        let default_name: Option<String> = match platform {
            TerminalProfilePlatform::Windows => {
                // 1. PowerShell 7+ (`pwsh`)
                let pwsh_candidates = [
                    r"C:\Program Files\PowerShell\7\pwsh.exe",
                    r"C:\Program Files\PowerShell\7-preview\pwsh.exe",
                    "pwsh.exe",
                    "pwsh",
                ];
                if let Some(found) = pwsh_candidates.iter().find(|c| exists(c)) {
                    profiles.push(TerminalProfile {
                        id: "pwsh".to_string(),
                        name: "PowerShell".to_string(),
                        path: (*found).to_string(),
                        args: Vec::new(),
                        env: BTreeMap::new(),
                        icon: Some("terminal-powershell".to_string()),
                        color: None,
                        override_name: false,
                        is_auto_detected: true,
                        is_contributed: false,
                        source: Some("PowerShell".to_string()),
                    });
                }

                // 2. Windows PowerShell 5.1
                let winps_candidates = [
                    r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe",
                    "powershell.exe",
                ];
                if let Some(found) = winps_candidates.iter().find(|c| exists(c)) {
                    let has_pwsh = profiles.iter().any(|p| p.id == "pwsh");
                    profiles.push(TerminalProfile {
                        id: "windows-powershell".to_string(),
                        name: if has_pwsh {
                            "Windows PowerShell".to_string()
                        } else {
                            "PowerShell".to_string()
                        },
                        path: (*found).to_string(),
                        args: Vec::new(),
                        env: BTreeMap::new(),
                        icon: Some("terminal-powershell".to_string()),
                        color: None,
                        override_name: false,
                        is_auto_detected: true,
                        is_contributed: false,
                        source: Some("PowerShell".to_string()),
                    });
                }

                // 3. Git Bash
                let git_bash_candidates = [
                    r"C:\Program Files\Git\bin\bash.exe",
                    r"C:\Program Files\Git\usr\bin\bash.exe",
                    r"C:\Program Files (x86)\Git\bin\bash.exe",
                ];
                if let Some(found) = git_bash_candidates.iter().find(|c| exists(c)) {
                    profiles.push(TerminalProfile {
                        id: "git-bash".to_string(),
                        name: "Git Bash".to_string(),
                        path: (*found).to_string(),
                        args: vec!["--login".to_string(), "-i".to_string()],
                        env: BTreeMap::new(),
                        icon: Some("terminal-bash".to_string()),
                        color: None,
                        override_name: false,
                        is_auto_detected: true,
                        is_contributed: false,
                        source: Some("Git Bash".to_string()),
                    });
                }

                // 4. Command Prompt (`COMSPEC` / `cmd.exe`)
                let comspec = env_var("COMSPEC")
                    .filter(|s| !s.trim().is_empty() && exists(s))
                    .unwrap_or_else(|| r"C:\Windows\System32\cmd.exe".to_string());
                let cmd_path = if exists(&comspec) {
                    comspec
                } else {
                    "cmd.exe".to_string()
                };
                profiles.push(TerminalProfile {
                    id: "cmd".to_string(),
                    name: "Command Prompt".to_string(),
                    path: cmd_path,
                    args: Vec::new(),
                    env: BTreeMap::new(),
                    icon: Some("terminal-cmd".to_string()),
                    color: None,
                    override_name: false,
                    is_auto_detected: true,
                    is_contributed: false,
                    source: None,
                });

                // 5. WSL
                let wsl_candidates = [r"C:\Windows\System32\wsl.exe", "wsl.exe"];
                if let Some(found) = wsl_candidates.iter().find(|c| exists(c)) {
                    profiles.push(TerminalProfile {
                        id: "wsl".to_string(),
                        name: "WSL".to_string(),
                        path: (*found).to_string(),
                        args: Vec::new(),
                        env: BTreeMap::new(),
                        icon: Some("terminal-linux".to_string()),
                        color: None,
                        override_name: false,
                        is_auto_detected: true,
                        is_contributed: false,
                        source: None,
                    });
                }

                // PowerShell (`pwsh` or `Windows PowerShell`) is ALWAYS the default on Windows when present.
                profiles
                    .iter()
                    .find(|p| p.id == "pwsh" || p.id == "windows-powershell")
                    .or_else(|| profiles.first())
                    .map(|p| p.name.clone())
            }
            TerminalProfilePlatform::Osx => {
                let specs: &[UnixProfileSpec] = &[
                    ("zsh", "zsh", &["/bin/zsh", "/usr/local/bin/zsh", "/opt/homebrew/bin/zsh"], &["-l"], "terminal"),
                    ("bash", "bash", &["/bin/bash", "/usr/local/bin/bash", "/opt/homebrew/bin/bash"], &["-l"], "terminal-bash"),
                    ("fish", "fish", &["/opt/homebrew/bin/fish", "/usr/local/bin/fish", "fish"], &["-l"], "terminal"),
                    ("pwsh", "pwsh", &["/usr/local/bin/pwsh", "/opt/homebrew/bin/pwsh", "pwsh"], &["-l"], "terminal-powershell"),
                    ("sh", "sh", &["/bin/sh"], &[], "terminal"),
                ];
                push_unix_profiles(&mut profiles, specs, &exists);
                pick_unix_default(&profiles, env_var("SHELL").as_deref(), "zsh")
            }
            TerminalProfilePlatform::Linux => {
                let specs: &[UnixProfileSpec] = &[
                    ("bash", "bash", &["/bin/bash", "/usr/bin/bash", "bash"], &[], "terminal-bash"),
                    ("zsh", "zsh", &["/bin/zsh", "/usr/bin/zsh", "zsh"], &[], "terminal"),
                    ("fish", "fish", &["/usr/bin/fish", "/bin/fish", "fish"], &[], "terminal"),
                    ("pwsh", "pwsh", &["/usr/bin/pwsh", "/usr/local/bin/pwsh", "pwsh"], &[], "terminal-powershell"),
                    ("dash", "dash", &["/bin/dash", "/usr/bin/dash"], &[], "terminal"),
                    ("sh", "sh", &["/bin/sh", "/usr/bin/sh"], &[], "terminal"),
                ];
                push_unix_profiles(&mut profiles, specs, &exists);
                pick_unix_default(&profiles, env_var("SHELL").as_deref(), "bash")
            }
        };

        Self {
            platform,
            profiles,
            default_profile_name: default_name,
        }
    }

    pub fn platform(&self) -> TerminalProfilePlatform {
        self.platform
    }

    pub fn profiles(&self) -> &[TerminalProfile] {
        &self.profiles
    }

    pub fn default_profile_name(&self) -> Option<&str> {
        self.default_profile_name.as_deref()
    }

    pub fn set_default_profile(&mut self, name_or_id: Option<String>) {
        self.default_profile_name = name_or_id.and_then(|s| {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        });
    }

    /// Resolve the active default profile (honoring `defaultProfile.<os>` if present and valid).
    pub fn default_profile(&self) -> Option<&TerminalProfile> {
        if let Some(ref target) = self.default_profile_name {
            if let Some(found) = self.resolve(target) {
                return Some(found);
            }
        }
        self.profiles.first()
    }

    /// Look up a profile by `id` or `name` (case-insensitive).
    pub fn resolve(&self, name_or_id: &str) -> Option<&TerminalProfile> {
        let needle = name_or_id.trim();
        self.profiles
            .iter()
            .find(|p| p.id.eq_ignore_ascii_case(needle) || p.name.eq_ignore_ascii_case(needle))
    }

    /// Apply user-configured `terminal.integrated.profiles.<os>` entries and optional default profile.
    pub fn apply_user_overrides<P>(
        &mut self,
        overrides: &BTreeMap<String, UserTerminalProfileOverride>,
        default_profile: Option<String>,
        path_exists: P,
    ) where
        P: Fn(&str) -> bool,
    {
        for (name, ov) in overrides {
            if ov.disabled {
                self.profiles
                    .retain(|p| !p.name.eq_ignore_ascii_case(name) && !p.id.eq_ignore_ascii_case(name));
                continue;
            }
            let resolved_path = ov
                .paths
                .iter()
                .find(|p| !p.trim().is_empty() && path_exists(p))
                .or_else(|| ov.paths.first().filter(|p| !p.trim().is_empty()))
                .cloned();

            if let Some(existing) = self
                .profiles
                .iter_mut()
                .find(|p| p.name.eq_ignore_ascii_case(name) || p.id.eq_ignore_ascii_case(name))
            {
                if let Some(path) = resolved_path {
                    existing.path = path;
                }
                if let Some(ref args) = ov.args {
                    existing.args = args.clone();
                }
                for (k, v) in &ov.env {
                    existing.env.insert(k.clone(), v.clone());
                }
                if ov.icon.is_some() {
                    existing.icon = ov.icon.clone();
                }
                if ov.color.is_some() {
                    existing.color = ov.color.clone();
                }
                if let Some(ov_name) = ov.override_name {
                    existing.override_name = ov_name;
                }
                if ov.source.is_some() {
                    existing.source = ov.source.clone();
                }
                existing.is_auto_detected = false;
            } else {
                let fallback_path = resolved_path.or_else(|| {
                    ov.source.as_deref().and_then(|src| {
                        self.profiles
                            .iter()
                            .find(|p| {
                                p.source
                                    .as_deref()
                                    .is_some_and(|s| s.eq_ignore_ascii_case(src))
                                    || p.name.eq_ignore_ascii_case(src)
                            })
                            .map(|p| p.path.clone())
                    })
                });
                if let Some(path) = fallback_path {
                    let id = slugify_profile_id(name);
                    self.profiles.push(TerminalProfile {
                        id,
                        name: name.clone(),
                        path,
                        args: ov.args.clone().unwrap_or_default(),
                        env: ov.env.clone(),
                        icon: ov.icon.clone().or_else(|| Some("terminal".to_string())),
                        color: ov.color.clone(),
                        override_name: ov.override_name.unwrap_or(false),
                        is_auto_detected: false,
                        is_contributed: false,
                        source: ov.source.clone(),
                    });
                }
            }
        }

        if let Some(def) = default_profile {
            self.set_default_profile(Some(def));
        }
    }

    /// Register or replace an extension-contributed terminal profile.
    pub fn upsert_contributed_profile(
        &mut self,
        id: String,
        title: String,
        icon: Option<String>,
        fallback_shell: Option<String>,
    ) {
        let path = fallback_shell.unwrap_or_else(|| {
            self.default_profile()
                .map(|p| p.path.clone())
                .unwrap_or_else(crate::default_shell)
        });
        if let Some(existing) = self.profiles.iter_mut().find(|p| p.id == id) {
            existing.name = title;
            existing.icon = icon;
            existing.is_contributed = true;
        } else {
            self.profiles.push(TerminalProfile {
                id,
                name: title,
                path,
                args: Vec::new(),
                env: BTreeMap::new(),
                icon,
                color: None,
                override_name: false,
                is_auto_detected: false,
                is_contributed: true,
                source: Some("extension".to_string()),
            });
        }
    }

    /// Apply a profile's `env` map (`Some(v)` sets, `None` removes) onto `target`.
    pub fn apply_profile_env(
        profile: &TerminalProfile,
        target: &mut BTreeMap<String, String>,
    ) {
        for (k, v) in &profile.env {
            match v {
                Some(val) => {
                    target.insert(k.clone(), val.clone());
                }
                None => {
                    target.remove(k);
                }
            }
        }
    }
}

type UnixProfileSpec<'a> = (&'a str, &'a str, &'a [&'a str], &'a [&'a str], &'a str);

fn push_unix_profiles<P: Fn(&str) -> bool>(
    out: &mut Vec<TerminalProfile>,
    specs: &[UnixProfileSpec<'_>],
    exists: &P,
) {
    for &(id, name, candidates, args, icon) in specs {
        if let Some(found) = candidates.iter().find(|c| exists(c)) {
            out.push(TerminalProfile {
                id: id.to_string(),
                name: name.to_string(),
                path: (*found).to_string(),
                args: args.iter().map(|s| (*s).to_string()).collect(),
                env: BTreeMap::new(),
                icon: Some(icon.to_string()),
                color: None,
                override_name: false,
                is_auto_detected: true,
                is_contributed: false,
                source: None,
            });
        }
    }
}

fn pick_unix_default(
    profiles: &[TerminalProfile],
    env_shell: Option<&str>,
    preferred_id: &str,
) -> Option<String> {
    if let Some(shell) = env_shell.map(str::trim).filter(|s| !s.is_empty()) {
        let base = shell.rsplit('/').next().unwrap_or(shell);
        if let Some(p) = profiles
            .iter()
            .find(|p| p.path == shell || p.id.eq_ignore_ascii_case(base))
        {
            return Some(p.name.clone());
        }
    }
    profiles
        .iter()
        .find(|p| p.id == preferred_id)
        .or_else(|| profiles.first())
        .map(|p| p.name.clone())
}

fn slugify_profile_id(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut prev_dash = false;
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    let trimmed = out.trim_end_matches('-');
    if trimmed.is_empty() {
        "custom-profile".to_string()
    } else {
        trimmed.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_windows_profile_detection_defaults_to_powershell() {
        let reg = TerminalProfileRegistry::detect_for_platform_with_probe(
            TerminalProfilePlatform::Windows,
            |k| (k == "COMSPEC").then(|| r"C:\Windows\System32\cmd.exe".to_string()),
            |p| {
                matches!(
                    p,
                    r"C:\Program Files\PowerShell\7\pwsh.exe"
                        | r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe"
                        | r"C:\Program Files\Git\bin\bash.exe"
                        | r"C:\Windows\System32\cmd.exe"
                )
            },
        );
        let def = reg.default_profile().expect("default profile");
        assert_eq!(def.name, "PowerShell");
        assert!(def.path.ends_with("pwsh.exe"));
        assert!(reg.resolve("Git Bash").is_some());
        assert!(reg.resolve("Command Prompt").is_some());

        // Without pwsh, Windows PowerShell is still default over cmd.exe.
        let reg_winps = TerminalProfileRegistry::detect_for_platform_with_probe(
            TerminalProfilePlatform::Windows,
            |_| None,
            |p| {
                matches!(
                    p,
                    r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe"
                        | r"C:\Windows\System32\cmd.exe"
                )
            },
        );
        let def2 = reg_winps.default_profile().expect("winps default");
        assert!(def2.path.ends_with("powershell.exe"));
    }

    #[test]
    fn test_user_profile_overrides_disable_and_default() {
        let mut reg = TerminalProfileRegistry::detect_for_platform_with_probe(
            TerminalProfilePlatform::Linux,
            |k| (k == "SHELL").then(|| "/bin/bash".to_string()),
            |p| matches!(p, "/bin/bash" | "/usr/bin/zsh" | "/usr/bin/fish"),
        );
        assert_eq!(reg.default_profile().unwrap().id, "bash");

        let mut overrides = BTreeMap::new();
        overrides.insert(
            "zsh".to_string(),
            UserTerminalProfileOverride {
                disabled: true,
                ..Default::default()
            },
        );
        overrides.insert(
            "Dev Fish".to_string(),
            UserTerminalProfileOverride {
                paths: vec!["/nonexistent/fish".to_string(), "/usr/bin/fish".to_string()],
                args: vec!["--interactive".to_string()].into(),
                icon: Some("beaker".to_string()),
                color: Some("terminal.ansiGreen".to_string()),
                override_name: Some(true),
                ..Default::default()
            },
        );
        reg.apply_user_overrides(&overrides, Some("Dev Fish".to_string()), |p| {
            p == "/usr/bin/fish"
        });
        assert!(reg.resolve("zsh").is_none());
        let def = reg.default_profile().unwrap();
        assert_eq!(def.name, "Dev Fish");
        assert_eq!(def.path, "/usr/bin/fish");
        assert_eq!(def.args, vec!["--interactive"]);
        assert_eq!(def.color.as_deref(), Some("terminal.ansiGreen"));
    }
}
