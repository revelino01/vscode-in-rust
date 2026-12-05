//! Import settings, keybindings, snippets, user tasks and extensions from an existing
//! VS Code-family editor installation (VS Code, VS Code Insiders, VSCodium, Cursor, Windsurf,
//! or portable / custom paths).
//!
//! Discovery and file handling are pure functions over a [`HostEnv`] and explicit paths, so
//! tests use fake home directories. Nothing is overwritten without a timestamped `.bak-<secs>`
//! copy, and `dry_run` reports what would change without writing.

use rustcode_platform::configuration::strip_json_comments;
use rustcode_platform::AppPaths;
use serde_json::{Map, Value};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// The VS Code-family distributions RustCode can discover and import from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VsCodeFlavor {
    Stable,
    Insiders,
    VSCodium,
    Cursor,
    Windsurf,
}

impl VsCodeFlavor {
    pub const ALL: [VsCodeFlavor; 5] = [
        Self::Stable,
        Self::Insiders,
        Self::VSCodium,
        Self::Cursor,
        Self::Windsurf,
    ];

    /// Short CLI slug used with `--from <editor>`.
    pub fn slug(self) -> &'static str {
        match self {
            Self::Stable => "code",
            Self::Insiders => "insiders",
            Self::VSCodium => "vscodium",
            Self::Cursor => "cursor",
            Self::Windsurf => "windsurf",
        }
    }

    /// Folder name under the OS config dir (`%APPDATA%`, `~/Library/Application Support`, `~/.config`).
    pub fn app_dir_name(self) -> &'static str {
        match self {
            Self::Stable => "Code",
            Self::Insiders => "Code - Insiders",
            Self::VSCodium => "VSCodium",
            Self::Cursor => "Cursor",
            Self::Windsurf => "Windsurf",
        }
    }

    /// Folder under the home directory holding `extensions/`.
    pub fn extensions_home_name(self) -> &'static str {
        match self {
            Self::Stable => ".vscode",
            Self::Insiders => ".vscode-insiders",
            Self::VSCodium => ".vscode-oss",
            Self::Cursor => ".cursor",
            Self::Windsurf => ".windsurf",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::Stable => "Visual Studio Code",
            Self::Insiders => "Visual Studio Code - Insiders",
            Self::VSCodium => "VSCodium",
            Self::Cursor => "Cursor",
            Self::Windsurf => "Windsurf",
        }
    }
}

/// The parts of the process environment discovery depends on.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HostEnv {
    /// `std::env::consts::OS` value (`windows`, `macos`, `linux`, ...).
    pub os: String,
    pub home: Option<PathBuf>,
    /// `%APPDATA%` on Windows.
    pub appdata: Option<PathBuf>,
    pub xdg_config_home: Option<PathBuf>,
    /// `VSCODE_PORTABLE` (portable-mode data folder).
    pub vscode_portable: Option<PathBuf>,
}

impl HostEnv {
    pub fn from_process() -> Self {
        let var = |key: &str| {
            std::env::var_os(key)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        };
        Self {
            os: std::env::consts::OS.to_string(),
            home: var("HOME").or_else(|| var("USERPROFILE")),
            appdata: var("APPDATA"),
            xdg_config_home: var("XDG_CONFIG_HOME"),
            vscode_portable: var("VSCODE_PORTABLE"),
        }
    }

    fn config_root(&self) -> Option<PathBuf> {
        match self.os.as_str() {
            "windows" => self
                .appdata
                .clone()
                .or_else(|| self.home.as_ref().map(|h| h.join("AppData").join("Roaming"))),
            "macos" => self
                .home
                .as_ref()
                .map(|h| h.join("Library").join("Application Support")),
            _ => self
                .xdg_config_home
                .clone()
                .or_else(|| self.home.as_ref().map(|h| h.join(".config"))),
        }
    }
}

/// A VS Code-family installation with user data on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VsCodeInstall {
    pub name: String,
    /// The `User` directory (`settings.json`, `keybindings.json`, `snippets/`, `tasks.json`).
    pub user_dir: PathBuf,
    pub extensions_dir: Option<PathBuf>,
    pub portable: bool,
}

/// Rich entry for interactive CLI or workbench Quick Pick multi-install selection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallPickerItem {
    /// 1-based picker index for CLI display.
    pub index: usize,
    pub slug: String,
    pub label: String,
    pub detail: String,
    pub has_settings: bool,
    pub has_keybindings: bool,
    pub has_snippets: bool,
    pub has_tasks: bool,
    pub extension_count: usize,
    pub install: VsCodeInstall,
}

/// Find all VS Code-family installations whose `User` directory exists on disk.
pub fn discover_installs(env: &HostEnv) -> Vec<VsCodeInstall> {
    let mut found = Vec::new();
    if let Some(portable) = &env.vscode_portable {
        let user_dir = portable.join("user-data").join("User");
        if user_dir.is_dir() {
            let ext = portable.join("extensions");
            found.push(VsCodeInstall {
                name: "Visual Studio Code (portable)".to_string(),
                user_dir,
                extensions_dir: ext.is_dir().then_some(ext),
                portable: true,
            });
        }
    }
    let Some(config_root) = env.config_root() else {
        return found;
    };
    for flavor in VsCodeFlavor::ALL {
        let user_dir = config_root.join(flavor.app_dir_name()).join("User");
        if !user_dir.is_dir() {
            continue;
        }
        let extensions_dir = env
            .home
            .as_ref()
            .map(|h| h.join(flavor.extensions_home_name()).join("extensions"))
            .filter(|p| p.is_dir());
        found.push(VsCodeInstall {
            name: flavor.display_name().to_string(),
            user_dir,
            extensions_dir,
            portable: false,
        });
    }
    found
}

fn slug_for_install(install: &VsCodeInstall) -> String {
    if install.portable {
        return "portable".to_string();
    }
    let lower = install.name.to_ascii_lowercase();
    for flavor in VsCodeFlavor::ALL {
        if flavor.display_name().eq_ignore_ascii_case(&lower) {
            return flavor.slug().to_string();
        }
    }
    lower.replace(' ', "-")
}

/// Build an ordered list of [`InstallPickerItem`]s summarizing every detected editor
/// installation (settings, keybindings, snippets, tasks, extension count).
pub fn build_install_picker_items(env: &HostEnv) -> Vec<InstallPickerItem> {
    discover_installs(env)
        .into_iter()
        .enumerate()
        .map(|(i, install)| {
            let has_settings = install.user_dir.join("settings.json").is_file();
            let has_keybindings = install.user_dir.join("keybindings.json").is_file();
            let has_snippets = install.user_dir.join("snippets").is_dir();
            let has_tasks = install.user_dir.join("tasks.json").is_file();
            let extension_count = install
                .extensions_dir
                .as_deref()
                .map(|d| list_installed_extensions(d).len())
                .unwrap_or(0);
            let mut parts = Vec::new();
            if has_settings {
                parts.push("settings".to_string());
            }
            if has_keybindings {
                parts.push("keybindings".to_string());
            }
            if has_snippets {
                parts.push("snippets".to_string());
            }
            if has_tasks {
                parts.push("tasks".to_string());
            }
            if extension_count > 0 {
                parts.push(format!("{extension_count} extension(s)"));
            }
            let detail = if parts.is_empty() {
                format!("{} (empty)", install.user_dir.display())
            } else {
                format!("{} — {}", install.user_dir.display(), parts.join(", "))
            };
            InstallPickerItem {
                index: i + 1,
                slug: slug_for_install(&install),
                label: install.name.clone(),
                detail,
                has_settings,
                has_keybindings,
                has_snippets,
                has_tasks,
                extension_count,
                install,
            }
        })
        .collect()
}

/// Format detected installations as a numbered picker list for CLI output.
pub fn format_install_picker(items: &[InstallPickerItem]) -> String {
    if items.is_empty() {
        return "No VS Code-family installations found.".to_string();
    }
    let mut lines = vec!["Detected editor installations:".to_string()];
    for item in items {
        lines.push(format!(
            "  [{}] {} (--from {}): {}",
            item.index, item.label, item.slug, item.detail
        ));
    }
    lines.join("\n")
}

/// Resolve a user's picker response (1-based number, flavor slug, or directory path).
pub fn pick_install_by_selection(
    items: &[InstallPickerItem],
    choice: &str,
) -> Option<VsCodeInstall> {
    let trimmed = choice.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(idx) = trimmed.parse::<usize>() {
        if let Some(item) = items.iter().find(|it| it.index == idx) {
            return Some(item.install.clone());
        }
    }
    let installs: Vec<VsCodeInstall> = items.iter().map(|it| it.install.clone()).collect();
    select_install(&installs, Some(trimmed))
}

fn infer_extensions_dir_for_custom_user_dir(user_dir: &Path) -> Option<PathBuf> {
    let parent = user_dir.parent()?;
    // `<root>/extensions` (custom folder) or `<portable>/user-data/User` -> `<portable>/extensions`.
    let candidates = [
        parent.join("extensions"),
        parent
            .parent()
            .map(|gp| gp.join("extensions"))
            .unwrap_or_default(),
    ];
    candidates
        .into_iter()
        .find(|p| !p.as_os_str().is_empty() && p.is_dir())
}

/// Resolve `--from`: an editor name (`code`, `stable`, `insiders`, `vscodium`, `cursor`,
/// `windsurf`, `portable`) or a path to a `User` directory (or the folder containing it).
pub fn select_install(installs: &[VsCodeInstall], from: Option<&str>) -> Option<VsCodeInstall> {
    let Some(from) = from.map(str::trim).filter(|f| !f.is_empty()) else {
        return installs.first().cloned();
    };
    let wanted = from.to_ascii_lowercase();
    let by_name = installs.iter().find(|i| {
        let name = i.name.to_ascii_lowercase();
        match wanted.as_str() {
            "code" | "stable" | "vscode" => name == "visual studio code",
            "insiders" | "code - insiders" | "code-insiders" | "vscode-insiders" => {
                name.ends_with("insiders")
            }
            "vscodium" | "codium" => name == "vscodium",
            "cursor" => name == "cursor",
            "windsurf" | "codeium-windsurf" => name == "windsurf",
            "portable" => i.portable,
            other => name == other,
        }
    });
    if let Some(install) = by_name {
        return Some(install.clone());
    }
    let path = PathBuf::from(from);
    let user_dir = if path.join("settings.json").is_file()
        || path.join("keybindings.json").is_file()
        || path.join("tasks.json").is_file()
    {
        path
    } else if path.join("User").is_dir() {
        path.join("User")
    } else if path.join("user-data").join("User").is_dir() {
        path.join("user-data").join("User")
    } else {
        return None;
    };
    let extensions_dir = infer_extensions_dir_for_custom_user_dir(&user_dir);
    Some(VsCodeInstall {
        name: format!("VS Code data at {}", user_dir.display()),
        user_dir,
        extensions_dir,
        portable: false,
    })
}

/// Export/list the installed extension identifiers for a selected `--from <editor>` source.
pub fn discover_extensions_from(
    env: &HostEnv,
    from: Option<&str>,
) -> Result<(VsCodeInstall, Vec<ExtensionRef>), String> {
    let installs = discover_installs(env);
    let install = select_install(&installs, from).ok_or_else(|| match from {
        Some(src) => format!("No editor installation matched --from '{src}'"),
        None => "No VS Code-family installation found".to_string(),
    })?;
    let exts = install
        .extensions_dir
        .as_deref()
        .map(list_installed_extensions)
        .unwrap_or_default();
    Ok((install, exts))
}

/// What to import.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImportOptions {
    pub settings: bool,
    pub keybindings: bool,
    pub snippets: bool,
    pub tasks: bool,
    pub extensions: bool,
    pub dry_run: bool,
}

impl Default for ImportOptions {
    fn default() -> Self {
        Self {
            settings: true,
            keybindings: true,
            snippets: true,
            tasks: true,
            extensions: true,
            dry_run: false,
        }
    }
}

/// Where imported files go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportTarget {
    pub settings_file: PathBuf,
    pub keybindings_file: PathBuf,
    pub snippets_dir: PathBuf,
    pub tasks_file: PathBuf,
}

impl ImportTarget {
    pub fn from_app_paths(paths: &AppPaths) -> Self {
        Self {
            settings_file: paths.settings_file.clone(),
            keybindings_file: paths.keybindings_file.clone(),
            snippets_dir: user_snippets_dir(paths),
            tasks_file: user_tasks_file(paths),
        }
    }
}

/// `<user data>/snippets`, the VS Code layout (`<language>.json`, `*.code-snippets`).
pub fn user_snippets_dir(paths: &AppPaths) -> PathBuf {
    paths.user_data_dir.join("snippets")
}

/// `<user data>/tasks.json`, user-level global tasks matching VS Code's `User/tasks.json`.
pub fn user_tasks_file(paths: &AppPaths) -> PathBuf {
    paths.user_data_dir.join("tasks.json")
}

/// An installed VS Code-family extension.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtensionRef {
    /// `publisher.name`
    pub id: String,
    pub version: Option<String>,
}

impl ExtensionRef {
    pub fn publisher_and_name(&self) -> Option<(&str, &str)> {
        self.id.split_once('.')
    }
}

/// Outcome of an import (or dry run).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImportReport {
    pub source: String,
    pub dry_run: bool,
    pub settings_imported: usize,
    /// Imported setting keys RustCode has no default for (often extension settings).
    pub unknown_settings: Vec<String>,
    pub keybindings_added: usize,
    pub snippet_files: Vec<String>,
    pub tasks_imported: bool,
    pub tasks_added: usize,
    pub extensions: Vec<ExtensionRef>,
    pub written: Vec<PathBuf>,
    pub backups: Vec<PathBuf>,
    pub errors: Vec<String>,
}

impl ImportReport {
    pub fn summary(&self) -> String {
        let verb = if self.dry_run {
            "Would import"
        } else {
            "Imported"
        };
        let tasks_part = if self.tasks_imported {
            if self.tasks_added > 0 {
                format!(", {} user task(s)", self.tasks_added)
            } else {
                ", user tasks".to_string()
            }
        } else {
            String::new()
        };
        let mut lines = vec![format!(
            "{verb} from {}: {} setting(s), {} keybinding(s), {} snippet file(s){}, {} extension(s) listed.",
            self.source,
            self.settings_imported,
            self.keybindings_added,
            self.snippet_files.len(),
            tasks_part,
            self.extensions.len()
        )];
        if !self.unknown_settings.is_empty() {
            lines.push(format!(
                "{} setting(s) are not built into RustCode and only apply if an extension defines them: {}",
                self.unknown_settings.len(),
                self.unknown_settings.join(", ")
            ));
        }
        for backup in &self.backups {
            lines.push(format!("Backed up {}", backup.display()));
        }
        for err in &self.errors {
            lines.push(format!("Error: {err}"));
        }
        lines.join("\n")
    }
}

/// Parse JSON with comments and trailing commas (VS Code's settings/tasks format).
pub fn parse_jsonc(raw: &str) -> Result<Value, String> {
    serde_json::from_str(&strip_json_comments(raw)).map_err(|e| e.to_string())
}

/// All dotted keys of a nested settings object (`{"editor":{"fontSize":14}}` → `editor.fontSize`).
pub fn flatten_setting_keys(value: &Value) -> HashSet<String> {
    fn walk(prefix: &str, value: &Value, out: &mut HashSet<String>) {
        if let Value::Object(map) = value {
            for (key, child) in map {
                let full = if prefix.is_empty() {
                    key.clone()
                } else {
                    format!("{prefix}.{key}")
                };
                out.insert(full.clone());
                walk(&full, child, out);
            }
        }
    }
    let mut out = HashSet::new();
    walk("", value, &mut out);
    out
}

/// Keys of `imported` (flat VS Code style, e.g. `"editor.fontSize"`) unknown to `known`.
/// Language-specific blocks (`"[rust]"`) are always accepted.
pub fn unknown_setting_keys(
    imported: &Map<String, Value>,
    known: &HashSet<String>,
) -> Vec<String> {
    let mut unknown: Vec<String> = imported
        .keys()
        .filter(|k| !(k.starts_with('[') && k.ends_with(']')))
        .filter(|k| !known.contains(k.as_str()))
        .cloned()
        .collect();
    unknown.sort();
    unknown
}

/// Overlay `imported` onto `existing` (top-level keys; imported values win).
pub fn merge_settings(existing: &Value, imported: &Map<String, Value>) -> Value {
    let mut merged = existing.as_object().cloned().unwrap_or_default();
    for (key, value) in imported {
        merged.insert(key.clone(), value.clone());
    }
    Value::Object(merged)
}

fn keybinding_identity(entry: &Value) -> (String, String, String) {
    let field = |name: &str| {
        entry
            .get(name)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    (field("key"), field("command"), field("when"))
}

/// Append imported keybindings that are not already present (same key, command and `when`).
pub fn merge_keybindings(existing: &[Value], imported: &[Value]) -> (Vec<Value>, usize) {
    let mut seen: HashSet<(String, String, String)> =
        existing.iter().map(keybinding_identity).collect();
    let mut merged = existing.to_vec();
    let mut added = 0;
    for entry in imported {
        if entry.get("key").is_none() || entry.get("command").is_none() {
            continue;
        }
        if seen.insert(keybinding_identity(entry)) {
            merged.push(entry.clone());
            added += 1;
        }
    }
    (merged, added)
}

fn task_identity(entry: &Value) -> (String, String, String) {
    let field = |name: &str| {
        entry
            .get(name)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    (field("label"), field("type"), field("command"))
}

/// Merge an imported VS Code `User/tasks.json` object into `existing`, deduplicating tasks by
/// `(label, type, command)` and `inputs` by `id`. Returns `(merged_json, tasks_added)`.
pub fn merge_tasks(existing: &Value, imported: &Value) -> (Value, usize) {
    let mut root = existing.as_object().cloned().unwrap_or_default();
    if !root.contains_key("version") {
        let ver = imported
            .get("version")
            .and_then(Value::as_str)
            .unwrap_or("2.0.0");
        root.insert("version".to_string(), Value::String(ver.to_string()));
    }

    let mut tasks = root
        .get("tasks")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut seen_tasks: HashSet<(String, String, String)> =
        tasks.iter().map(task_identity).collect();
    let mut added = 0usize;
    if let Some(imported_tasks) = imported.get("tasks").and_then(Value::as_array) {
        for task in imported_tasks {
            if !task.is_object() {
                continue;
            }
            if seen_tasks.insert(task_identity(task)) {
                tasks.push(task.clone());
                added += 1;
            }
        }
    }
    root.insert("tasks".to_string(), Value::Array(tasks));

    if let Some(imported_inputs) = imported.get("inputs").and_then(Value::as_array) {
        let mut inputs = root
            .get("inputs")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut seen_ids: HashSet<String> = inputs
            .iter()
            .filter_map(|v| v.get("id").and_then(Value::as_str).map(str::to_string))
            .collect();
        for inp in imported_inputs {
            if let Some(id) = inp.get("id").and_then(Value::as_str) {
                if seen_ids.insert(id.to_string()) {
                    inputs.push(inp.clone());
                }
            }
        }
        if !inputs.is_empty() {
            root.insert("inputs".to_string(), Value::Array(inputs));
        }
    }

    (Value::Object(root), added)
}

/// Load user-level task entries from `User/tasks.json` (JSONC supported).
/// Returns an empty vector when the file does not exist.
pub fn load_user_tasks(tasks_file: &Path) -> Result<Vec<Value>, String> {
    let Some(val) = read_jsonc_file(tasks_file)? else {
        return Ok(Vec::new());
    };
    let Some(obj) = val.as_object() else {
        return Err(format!("{}: tasks.json must be a JSON object", tasks_file.display()));
    };
    Ok(obj
        .get("tasks")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default())
}

/// Installed extensions: `extensions.json` when present (VS Code 1.74+), otherwise the
/// `publisher.name-version` folders that contain a `package.json`.
pub fn list_installed_extensions(extensions_dir: &Path) -> Vec<ExtensionRef> {
    let mut refs = Vec::new();
    if let Ok(raw) = std::fs::read_to_string(extensions_dir.join("extensions.json")) {
        if let Ok(Value::Array(entries)) = parse_jsonc(&raw) {
            for entry in entries {
                let id = entry
                    .get("identifier")
                    .and_then(|i| i.get("id"))
                    .and_then(Value::as_str);
                if let Some(id) = id {
                    refs.push(ExtensionRef {
                        id: id.to_ascii_lowercase(),
                        version: entry
                            .get("version")
                            .and_then(Value::as_str)
                            .map(str::to_string),
                    });
                }
            }
        }
    }
    if refs.is_empty() {
        if let Ok(dir) = std::fs::read_dir(extensions_dir) {
            for entry in dir.flatten() {
                let path = entry.path();
                let Ok(raw) = std::fs::read_to_string(path.join("package.json")) else {
                    continue;
                };
                let Ok(manifest) = serde_json::from_str::<Value>(&raw) else {
                    continue;
                };
                let publisher = manifest.get("publisher").and_then(Value::as_str);
                let name = manifest.get("name").and_then(Value::as_str);
                if let (Some(publisher), Some(name)) = (publisher, name) {
                    refs.push(ExtensionRef {
                        id: format!("{publisher}.{name}").to_ascii_lowercase(),
                        version: manifest
                            .get("version")
                            .and_then(Value::as_str)
                            .map(str::to_string),
                    });
                }
            }
        }
    }
    refs.sort_by(|a, b| a.id.cmp(&b.id));
    refs.dedup_by(|a, b| a.id == b.id);
    refs
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Copy `path` to `<path>.bak-<secs>` if it exists.
fn backup_if_exists(path: &Path, report: &mut ImportReport) -> Result<(), String> {
    if !path.is_file() {
        return Ok(());
    }
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    let backup = path.with_file_name(format!("{file_name}.bak-{}", now_secs()));
    std::fs::copy(path, &backup).map_err(|e| format!("backing up {}: {e}", path.display()))?;
    report.backups.push(backup);
    Ok(())
}

fn write_file(path: &Path, contents: &str, report: &mut ImportReport) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("creating {}: {e}", parent.display()))?;
    }
    backup_if_exists(path, report)?;
    std::fs::write(path, contents).map_err(|e| format!("writing {}: {e}", path.display()))?;
    report.written.push(path.to_path_buf());
    Ok(())
}

fn read_jsonc_file(path: &Path) -> Result<Option<Value>, String> {
    match std::fs::read_to_string(path) {
        Ok(raw) if raw.trim().is_empty() => Ok(None),
        Ok(raw) => parse_jsonc(&raw)
            .map(Some)
            .map_err(|e| format!("{}: {e}", path.display())),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(format!("{}: {err}", path.display())),
    }
}

/// Run an import. `known_settings` are RustCode's built-in setting keys (see
/// [`flatten_setting_keys`] over the configuration defaults) used for the unknown-key report.
/// Extensions are only listed here; install them with [`install_extensions`].
pub fn import_from(
    install: &VsCodeInstall,
    target: &ImportTarget,
    options: ImportOptions,
    known_settings: &HashSet<String>,
) -> ImportReport {
    let mut report = ImportReport {
        source: install.name.clone(),
        dry_run: options.dry_run,
        ..ImportReport::default()
    };

    if options.settings {
        match read_jsonc_file(&install.user_dir.join("settings.json")) {
            Ok(Some(Value::Object(imported))) => {
                report.settings_imported = imported.len();
                report.unknown_settings = unknown_setting_keys(&imported, known_settings);
                if !options.dry_run {
                    let existing = read_jsonc_file(&target.settings_file)
                        .unwrap_or(None)
                        .unwrap_or_else(|| Value::Object(Map::new()));
                    let merged = merge_settings(&existing, &imported);
                    let text =
                        serde_json::to_string_pretty(&merged).unwrap_or_else(|_| "{}".to_string());
                    if let Err(err) =
                        write_file(&target.settings_file, &format!("{text}\n"), &mut report)
                    {
                        report.errors.push(err);
                    }
                }
            }
            Ok(Some(_)) => report
                .errors
                .push("settings.json is not a JSON object".to_string()),
            Ok(None) => {}
            Err(err) => report.errors.push(err),
        }
    }

    if options.keybindings {
        match read_jsonc_file(&install.user_dir.join("keybindings.json")) {
            Ok(Some(Value::Array(imported))) => {
                let existing = match read_jsonc_file(&target.keybindings_file) {
                    Ok(Some(Value::Array(existing))) => existing,
                    _ => Vec::new(),
                };
                let (merged, added) = merge_keybindings(&existing, &imported);
                report.keybindings_added = added;
                if !options.dry_run && added > 0 {
                    let text = serde_json::to_string_pretty(&Value::Array(merged))
                        .unwrap_or_else(|_| "[]".to_string());
                    if let Err(err) =
                        write_file(&target.keybindings_file, &format!("{text}\n"), &mut report)
                    {
                        report.errors.push(err);
                    }
                }
            }
            Ok(Some(_)) => report
                .errors
                .push("keybindings.json is not a JSON array".to_string()),
            Ok(None) => {}
            Err(err) => report.errors.push(err),
        }
    }

    if options.snippets {
        if let Ok(entries) = std::fs::read_dir(install.user_dir.join("snippets")) {
            let mut files: Vec<PathBuf> = entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.is_file()
                        && p.extension()
                            .and_then(|e| e.to_str())
                            .is_some_and(|e| e == "json" || e == "code-snippets")
                })
                .collect();
            files.sort();
            for src in files {
                let Some(name) = src.file_name().map(|n| n.to_string_lossy().to_string()) else {
                    continue;
                };
                let contents = match std::fs::read_to_string(&src) {
                    Ok(c) => c,
                    Err(err) => {
                        report.errors.push(format!("{}: {err}", src.display()));
                        continue;
                    }
                };
                if let Err(err) = parse_jsonc(&contents) {
                    report.errors.push(format!("{}: {err}", src.display()));
                    continue;
                }
                report.snippet_files.push(name.clone());
                if !options.dry_run {
                    if let Err(err) =
                        write_file(&target.snippets_dir.join(&name), &contents, &mut report)
                    {
                        report.errors.push(err);
                    }
                }
            }
        }
    }

    if options.tasks {
        let src = install.user_dir.join("tasks.json");
        match read_jsonc_file(&src) {
            Ok(Some(imported_tasks)) if imported_tasks.is_object() => {
                let existing = read_jsonc_file(&target.tasks_file)
                    .unwrap_or(None)
                    .filter(Value::is_object);
                let (merged, added) = match existing {
                    Some(ref ex) => merge_tasks(ex, &imported_tasks),
                    None => merge_tasks(&Value::Object(Map::new()), &imported_tasks),
                };
                report.tasks_imported = true;
                report.tasks_added = added;
                if !options.dry_run && (existing.is_none() || added > 0) {
                    let text =
                        serde_json::to_string_pretty(&merged).unwrap_or_else(|_| "{}".to_string());
                    if let Err(err) =
                        write_file(&target.tasks_file, &format!("{text}\n"), &mut report)
                    {
                        report.errors.push(err);
                    }
                }
            }
            Ok(Some(_)) => report
                .errors
                .push("tasks.json is not a JSON object".to_string()),
            Ok(None) => {}
            Err(err) => report.errors.push(err),
        }
    }

    if options.extensions {
        if let Some(dir) = &install.extensions_dir {
            report.extensions = list_installed_extensions(dir);
        }
    }

    report
}

/// Install `extensions` from Open VSX. Returns `(installed ids, (id, reason) for the rest)`.
pub async fn install_extensions(
    installer: &rustcode_ext_host::marketplace::ExtensionInstaller,
    extensions: &[ExtensionRef],
) -> (Vec<String>, Vec<(String, String)>) {
    let mut installed = Vec::new();
    let mut unavailable = Vec::new();
    for ext in extensions {
        let Some((publisher, name)) = ext.publisher_and_name() else {
            unavailable.push((
                ext.id.clone(),
                "not a publisher.name identifier".to_string(),
            ));
            continue;
        };
        match installer
            .install_from_marketplace(publisher, name, None)
            .await
        {
            Ok(_) => installed.push(ext.id.clone()),
            Err(err) => unavailable.push((ext.id.clone(), err.to_string())),
        }
    }
    (installed, unavailable)
}

/// Load user snippets from `dir` (`<language>.json` and global `*.code-snippets`; global snippets
/// without a `scope` apply to every language in `languages`).
pub fn load_user_snippets(
    registry: &mut rustcode_editor::SnippetRegistry,
    dir: &Path,
    languages: &[&str],
) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut loaded = 0;
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(raw) = std::fs::read_to_string(&path) else {
            continue;
        };
        match path.extension().and_then(|e| e.to_str()) {
            Some("json") => {
                if let Some(lang) = path.file_stem().and_then(|s| s.to_str()) {
                    loaded += registry.load_vscode_json(lang, &raw).unwrap_or(0);
                }
            }
            Some("code-snippets") => {
                let Ok(Value::Object(snippets)) = parse_jsonc(&raw) else {
                    continue;
                };
                for (name, snippet) in snippets {
                    let scopes: Vec<String> = match snippet.get("scope").and_then(Value::as_str) {
                        Some(scope) => scope
                            .split(',')
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty())
                            .collect(),
                        None => languages.iter().map(|l| l.to_string()).collect(),
                    };
                    let mut single = Map::new();
                    single.insert(name.clone(), snippet.clone());
                    let single = Value::Object(single).to_string();
                    for lang in scopes {
                        loaded += registry.load_vscode_json(&lang, &single).unwrap_or(0);
                    }
                }
            }
            _ => {}
        }
    }
    loaded
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::tempdir;

    fn write(path: &Path, contents: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, contents).unwrap();
    }

    #[test]
    fn discovers_installs_for_each_os_layout_cursor_windsurf_and_picker() {
        let tmp = tempdir().unwrap();
        let home = tmp.path().to_path_buf();

        // Windows layout with VS Code, Cursor, and Windsurf
        let appdata = home.join("AppData").join("Roaming");
        std::fs::create_dir_all(appdata.join("Code").join("User")).unwrap();
        std::fs::create_dir_all(home.join(".vscode").join("extensions")).unwrap();
        write(
            &appdata.join("Cursor").join("User").join("settings.json"),
            r#"{ "editor.fontSize": 15 }"#,
        );
        write(
            &home
                .join(".cursor")
                .join("extensions")
                .join("extensions.json"),
            r#"[{ "identifier": { "id": "rust-lang.rust-analyzer" }, "version": "0.3.2" }]"#,
        );
        write(
            &appdata.join("Windsurf").join("User").join("tasks.json"),
            r#"{ "version": "2.0.0", "tasks": [{ "label": "build", "type": "shell", "command": "cargo build" }] }"#,
        );
        write(
            &home
                .join(".windsurf")
                .join("extensions")
                .join("extensions.json"),
            r#"[{ "identifier": { "id": "vadimcn.vscode-lldb" }, "version": "1.10.0" }]"#,
        );

        let win = HostEnv {
            os: "windows".into(),
            home: Some(home.clone()),
            appdata: Some(appdata),
            ..HostEnv::default()
        };
        let found = discover_installs(&win);
        assert_eq!(found.len(), 3);
        assert_eq!(found[0].name, "Visual Studio Code");
        assert_eq!(found[1].name, "Cursor");
        assert_eq!(found[2].name, "Windsurf");
        assert_eq!(
            select_install(&found, Some("cursor")).unwrap().name,
            "Cursor"
        );
        assert_eq!(
            select_install(&found, Some("windsurf")).unwrap().name,
            "Windsurf"
        );

        let (src, exts) = discover_extensions_from(&win, Some("cursor")).unwrap();
        assert_eq!(src.name, "Cursor");
        assert_eq!(exts.len(), 1);
        assert_eq!(exts[0].id, "rust-lang.rust-analyzer");

        let picker = build_install_picker_items(&win);
        assert_eq!(picker.len(), 3);
        assert_eq!(picker[1].extension_count, 1);
        assert!(picker[2].has_tasks);
        let rendered = format_install_picker(&picker);
        assert!(rendered.contains("--from cursor"));
        assert!(rendered.contains("--from windsurf"));
        assert_eq!(
            pick_install_by_selection(&picker, "2").unwrap().name,
            "Cursor"
        );
        assert_eq!(
            pick_install_by_selection(&picker, "windsurf").unwrap().name,
            "Windsurf"
        );

        // macOS layout with Insiders
        let support = home.join("Library").join("Application Support");
        std::fs::create_dir_all(support.join("Code - Insiders").join("User")).unwrap();
        let mac = HostEnv {
            os: "macos".into(),
            home: Some(home.clone()),
            ..HostEnv::default()
        };
        let found = discover_installs(&mac);
        assert_eq!(found.len(), 1);
        assert!(found[0].name.ends_with("Insiders"));
        assert_eq!(found[0].extensions_dir, None);

        // Linux with XDG_CONFIG_HOME and VSCodium, plus portable mode first
        let xdg = home.join("xdg");
        std::fs::create_dir_all(xdg.join("VSCodium").join("User")).unwrap();
        let portable = home.join("portable-data");
        std::fs::create_dir_all(portable.join("user-data").join("User")).unwrap();
        let linux = HostEnv {
            os: "linux".into(),
            home: Some(home),
            xdg_config_home: Some(xdg),
            vscode_portable: Some(portable.clone()),
            ..HostEnv::default()
        };
        let found = discover_installs(&linux);
        assert_eq!(found.len(), 2);
        assert!(found[0].portable);
        assert_eq!(found[1].name, "VSCodium");
        assert_eq!(
            select_install(&found, Some("vscodium")).unwrap().name,
            "VSCodium"
        );
        assert!(select_install(&found, Some("portable")).unwrap().portable);
        assert!(select_install(&found, Some("insiders")).is_none());
        assert_eq!(select_install(&found, None), Some(found[0].clone()));

        // Custom path `--from` discovers sibling `extensions/` automatically.
        std::fs::create_dir_all(portable.join("extensions")).unwrap();
        let custom = select_install(&[], Some(&portable.to_string_lossy())).unwrap();
        assert_eq!(custom.extensions_dir, Some(portable.join("extensions")));
    }

    #[test]
    fn merges_and_loads_user_tasks_json_without_clobbering_existing() {
        let tmp = tempdir().unwrap();
        let existing_path = tmp.path().join("tasks.json");
        write(
            &existing_path,
            r#"{
                // user tasks
                "version": "2.0.0",
                "tasks": [
                    { "label": "check", "type": "shell", "command": "cargo check" }
                ],
                "inputs": [
                    { "id": "envName", "type": "promptString" }
                ]
            }"#,
        );
        let imported = parse_jsonc(
            r#"{
                "version": "2.0.0",
                "tasks": [
                    { "label": "check", "type": "shell", "command": "cargo check" },
                    { "label": "test", "type": "shell", "command": "cargo test" }
                ],
                "inputs": [
                    { "id": "envName", "type": "promptString" },
                    { "id": "targetTriple", "type": "pickString" }
                ]
            }"#,
        )
        .unwrap();
        let existing = parse_jsonc(&std::fs::read_to_string(&existing_path).unwrap()).unwrap();
        let (merged, added) = merge_tasks(&existing, &imported);
        assert_eq!(added, 1);
        assert_eq!(merged["tasks"].as_array().unwrap().len(), 2);
        assert_eq!(merged["inputs"].as_array().unwrap().len(), 2);

        std::fs::write(&existing_path, serde_json::to_string_pretty(&merged).unwrap()).unwrap();
        let loaded = load_user_tasks(&existing_path).unwrap();
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded[1]["label"], json!("test"));
        assert!(load_user_tasks(&tmp.path().join("missing.json"))
            .unwrap()
            .is_empty());
    }

    #[test]
    fn imports_with_merge_backup_unknown_keys_and_dry_run() {
        let tmp = tempdir().unwrap();
        let root = tmp.path().to_path_buf();
        let user = root.join("Code").join("User");
        write(
            &user.join("settings.json"),
            "{\n  // comment\n  \"editor.fontSize\": 16,\n  \"workbench.colorTheme\": \"Default Light+\",\n  \"rust-analyzer.check.command\": \"clippy\",\n  \"[rust]\": { \"editor.tabSize\": 4 },\n}\n",
        );
        write(
            &user.join("keybindings.json"),
            r#"[ { "key": "ctrl+alt+t", "command": "workbench.action.terminal.new" }, { "key": "ctrl+s", "command": "workbench.action.files.save" }, ]"#,
        );
        write(
            &user.join("snippets").join("rust.json"),
            r#"{ "Main": { "prefix": "mainfn", "body": ["fn main() {", "    $0", "}"] } }"#,
        );
        write(
            &user.join("snippets").join("global.code-snippets"),
            r#"{ "Todo": { "prefix": "todo", "body": "TODO: $0" } }"#,
        );
        write(
            &user.join("tasks.json"),
            r#"{ "version": "2.0.0", "tasks": [] }"#,
        );
        let ext_dir = root.join(".vscode").join("extensions");
        write(
            &ext_dir.join("extensions.json"),
            r#"[ { "identifier": { "id": "rust-lang.rust-analyzer" }, "version": "0.3.1" }, { "identifier": { "id": "esbenp.prettier-vscode" }, "version": "10.1.0" } ]"#,
        );
        let install = VsCodeInstall {
            name: "Visual Studio Code".into(),
            user_dir: user,
            extensions_dir: Some(ext_dir),
            portable: false,
        };

        let data = root.join("rustcode-data");
        let target = ImportTarget {
            settings_file: data.join("settings.json"),
            keybindings_file: data.join("keybindings.json"),
            snippets_dir: data.join("snippets"),
            tasks_file: data.join("tasks.json"),
        };
        write(
            &target.settings_file,
            r#"{ "editor.fontSize": 12, "files.autoSave": "afterDelay" }"#,
        );
        write(
            &target.keybindings_file,
            r#"[ { "key": "ctrl+s", "command": "workbench.action.files.save" } ]"#,
        );
        let known = flatten_setting_keys(&json!({
            "editor": { "fontSize": 14, "tabSize": 4 },
            "workbench": { "colorTheme": "Dark+" },
            "files": { "autoSave": "off" }
        }));

        let dry = import_from(
            &install,
            &target,
            ImportOptions {
                dry_run: true,
                ..ImportOptions::default()
            },
            &known,
        );
        assert!(dry.dry_run);
        assert_eq!(dry.settings_imported, 4);
        assert_eq!(dry.keybindings_added, 1);
        assert_eq!(
            dry.snippet_files,
            vec!["global.code-snippets".to_string(), "rust.json".to_string()]
        );
        assert!(dry.written.is_empty() && dry.backups.is_empty());
        assert!(!target.snippets_dir.exists());
        assert_eq!(
            parse_jsonc(&std::fs::read_to_string(&target.settings_file).unwrap()).unwrap()
                ["editor.fontSize"],
            json!(12)
        );

        let report = import_from(&install, &target, ImportOptions::default(), &known);
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(
            report.unknown_settings,
            vec!["rust-analyzer.check.command".to_string()]
        );
        let settings =
            parse_jsonc(&std::fs::read_to_string(&target.settings_file).unwrap()).unwrap();
        assert_eq!(settings["editor.fontSize"], json!(16));
        assert_eq!(settings["files.autoSave"], json!("afterDelay"));
        assert_eq!(settings["[rust]"]["editor.tabSize"], json!(4));
        let keybindings =
            parse_jsonc(&std::fs::read_to_string(&target.keybindings_file).unwrap()).unwrap();
        assert_eq!(keybindings.as_array().unwrap().len(), 2);
        assert!(target.snippets_dir.join("rust.json").is_file());
        assert!(report.tasks_imported && target.tasks_file.is_file());
        assert_eq!(
            report.backups.len(),
            2,
            "settings and keybindings were backed up"
        );
        assert!(report.backups.iter().all(|b| b.is_file()));
        assert_eq!(
            report
                .extensions
                .iter()
                .map(|e| e.id.as_str())
                .collect::<Vec<_>>(),
            vec!["esbenp.prettier-vscode", "rust-lang.rust-analyzer"]
        );
        assert_eq!(
            report.extensions[1].publisher_and_name(),
            Some(("rust-lang", "rust-analyzer"))
        );
        assert!(report.summary().contains("Imported from Visual Studio Code"));
    }

    #[test]
    fn lists_extensions_from_folders_and_loads_user_snippets() {
        let tmp = tempdir().unwrap();
        let root = tmp.path().to_path_buf();
        write(
            &root.join("ms-python.python-2024.1.0").join("package.json"),
            r#"{ "name": "python", "publisher": "ms-python", "version": "2024.1.0" }"#,
        );
        write(&root.join("not-an-extension").join("readme.md"), "hi");
        let refs = list_installed_extensions(&root);
        assert_eq!(
            refs,
            vec![ExtensionRef {
                id: "ms-python.python".into(),
                version: Some("2024.1.0".into())
            }]
        );

        let snippets = root.join("snippets");
        write(
            &snippets.join("rust.json"),
            r#"{ "Main": { "prefix": "mainfn", "body": "fn main() {}" } }"#,
        );
        write(
            &snippets.join("shared.code-snippets"),
            r#"{ "Todo": { "prefix": "todo", "body": "TODO" }, "Py": { "prefix": "pyx", "body": "x", "scope": "python" } }"#,
        );
        let mut registry = rustcode_editor::SnippetRegistry::new();
        let loaded = load_user_snippets(&mut registry, &snippets, &["rust", "python"]);
        assert_eq!(loaded, 4);
        assert_eq!(registry.matching_prefix("rust", "main").len(), 1);
        assert_eq!(registry.matching_prefix("python", "todo").len(), 1);
        assert_eq!(registry.matching_prefix("python", "pyx").len(), 1);
        assert!(registry.matching_prefix("rust", "pyx").is_empty());
    }
}
