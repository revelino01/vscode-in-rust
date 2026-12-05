//! Multi-Root Workspace model representing workspace folders, `.code-workspace` JSONC/JSON
//! loading & saving, and multi-folder `ConfigurationService` wiring.

use rustcode_platform::configuration::ConfigurationService;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::path::{Component, Path, PathBuf};

/// Folder entry serialized inside a VS Code `.code-workspace` file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodeWorkspaceFolderEntry {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// Complete VS Code `.code-workspace` JSON schema (supporting `folders`, embedded `settings`,
/// `launch`, `tasks`, `extensions`, and preserving any additional top-level fields).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CodeWorkspaceDocument {
    #[serde(default)]
    pub folders: Vec<CodeWorkspaceFolderEntry>,
    #[serde(default = "default_empty_object", skip_serializing_if = "is_empty_object")]
    pub settings: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tasks: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extensions: Option<Value>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

fn default_empty_object() -> Value {
    Value::Object(Map::new())
}

fn is_empty_object(v: &Value) -> bool {
    v.as_object().is_some_and(|m| m.is_empty())
}

/// Strip `//` line comments, `/* ... */` block comments, and trailing commas from JSONC text
/// while preserving string literals verbatim (UTF-8 safe).
pub fn strip_jsonc_comments_and_trailing_commas(input: &str) -> String {
    let chars: Vec<char> = input.chars().collect();
    let len = chars.len();
    let mut no_comments = String::with_capacity(input.len());
    let mut i = 0;
    let mut in_string = false;

    while i < len {
        let c = chars[i];
        if in_string {
            no_comments.push(c);
            if c == '\\' && i + 1 < len {
                i += 1;
                no_comments.push(chars[i]);
            } else if c == '"' {
                in_string = false;
            }
            i += 1;
            continue;
        }
        if c == '"' {
            in_string = true;
            no_comments.push(c);
            i += 1;
            continue;
        }
        if c == '/' && i + 1 < len && chars[i + 1] == '/' {
            i += 2;
            while i < len && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if c == '/' && i + 1 < len && chars[i + 1] == '*' {
            i += 2;
            while i + 1 < len && !(chars[i] == '*' && chars[i + 1] == '/') {
                if chars[i] == '\n' {
                    no_comments.push('\n');
                }
                i += 1;
            }
            if i + 1 < len {
                i += 2;
            } else {
                i = len;
            }
            continue;
        }
        no_comments.push(c);
        i += 1;
    }

    // Second pass: remove trailing commas immediately before `}` or `]` outside strings.
    let chars2: Vec<char> = no_comments.chars().collect();
    let len2 = chars2.len();
    let mut out = String::with_capacity(no_comments.len());
    let mut j = 0;
    in_string = false;
    while j < len2 {
        let c = chars2[j];
        if in_string {
            out.push(c);
            if c == '\\' && j + 1 < len2 {
                j += 1;
                out.push(chars2[j]);
            } else if c == '"' {
                in_string = false;
            }
            j += 1;
            continue;
        }
        if c == '"' {
            in_string = true;
            out.push(c);
            j += 1;
            continue;
        }
        if c == ',' {
            let mut k = j + 1;
            while k < len2 && chars2[k].is_whitespace() {
                k += 1;
            }
            if k < len2 && matches!(chars2[k], '}' | ']') {
                j += 1;
                continue;
            }
        }
        out.push(c);
        j += 1;
    }
    out
}

/// Lexically normalize `.` and `..` components without requiring the path to exist on disk.
fn normalize_lexical_path(path: &Path) -> PathBuf {
    let mut stack: Vec<Component<'_>> = Vec::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => match stack.last() {
                Some(Component::Normal(_)) => {
                    stack.pop();
                }
                Some(Component::RootDir) | Some(Component::Prefix(_)) => {}
                _ => stack.push(comp),
            },
            other => stack.push(other),
        }
    }
    let mut out = PathBuf::new();
    for c in stack {
        out.push(c.as_os_str());
    }
    out
}

/// Compute a relative path from `base` to `target` using `/` separators when both share the
/// same root/prefix, or return `target` formatted cleanly if they live on different roots.
fn relative_path_from(target: &Path, base: &Path) -> String {
    let norm_target = normalize_lexical_path(&rustcode_platform::strip_windows_verbatim_prefix(
        target.to_path_buf(),
    ));
    let norm_base = normalize_lexical_path(&rustcode_platform::strip_windows_verbatim_prefix(
        base.to_path_buf(),
    ));

    let t_comps: Vec<Component<'_>> = norm_target.components().collect();
    let b_comps: Vec<Component<'_>> = norm_base.components().collect();

    // Ensure prefixes/roots match before computing a relative path.
    let same_root = match (t_comps.first(), b_comps.first()) {
        (Some(Component::Prefix(tp)), Some(Component::Prefix(bp))) => tp
            .as_os_str()
            .to_string_lossy()
            .eq_ignore_ascii_case(&bp.as_os_str().to_string_lossy()),
        (Some(Component::RootDir), Some(Component::RootDir)) => true,
        (Some(Component::Prefix(_)), _) | (_, Some(Component::Prefix(_))) => false,
        (Some(Component::RootDir), _) | (_, Some(Component::RootDir)) => false,
        _ => true,
    };

    if !same_root {
        return norm_target.to_string_lossy().replace('\\', "/");
    }

    let mut common = 0usize;
    while common < t_comps.len() && common < b_comps.len() {
        let eq = {
            #[cfg(windows)]
            {
                t_comps[common]
                    .as_os_str()
                    .to_string_lossy()
                    .eq_ignore_ascii_case(&b_comps[common].as_os_str().to_string_lossy())
            }
            #[cfg(not(windows))]
            {
                t_comps[common] == b_comps[common]
            }
        };
        if eq {
            common += 1;
        } else {
            break;
        }
    }

    let mut parts: Vec<String> = Vec::new();
    for _ in common..b_comps.len() {
        parts.push("..".to_string());
    }
    for comp in &t_comps[common..] {
        if let Component::Normal(s) = comp {
            parts.push(s.to_string_lossy().into_owned());
        }
    }
    if parts.is_empty() {
        ".".to_string()
    } else {
        parts.join("/")
    }
}

/// Represents a folder in a multi-root workspace (mirroring VS Code's `WorkspaceFolder`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceFolder {
    pub uri: String,
    pub name: String,
    pub path: PathBuf,
    pub index: usize,
}

impl WorkspaceFolder {
    pub fn new(path: PathBuf, name: Option<String>, index: usize) -> Self {
        let folder_name = name.unwrap_or_else(|| {
            path.file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| format!("folder_{}", index))
        });

        let uri = rustcode_platform::path_to_file_uri(&path);

        Self {
            uri,
            name: folder_name,
            path,
            index,
        }
    }

    /// Check if this workspace folder contains the given file path.
    pub fn contains_path(&self, file_path: &Path) -> bool {
        rustcode_platform::path_starts_with(file_path, &self.path)
    }

    /// Returns the relative path of `file_path` with respect to this workspace folder.
    pub fn relative_path(&self, file_path: &Path) -> Option<PathBuf> {
        rustcode_platform::path_strip_prefix(file_path, &self.path)
    }

    fn default_basename(&self) -> String {
        self.path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default()
    }
}

/// Represents the active workspace, which can contain one or more workspace folders and
/// optional `.code-workspace` embedded sections (`settings`, `launch`, `tasks`, `extensions`).
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Workspace {
    pub id: String,
    pub name: String,
    pub folders: Vec<WorkspaceFolder>,
    pub configuration_file: Option<PathBuf>,
    #[serde(default = "default_empty_object")]
    pub settings: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tasks: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extensions: Option<Value>,
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub extra_fields: Map<String, Value>,
}

impl Workspace {
    pub fn new(name: impl Into<String>) -> Self {
        let name_str = name.into();
        let id = uuid::Uuid::new_v4().to_string();
        Self {
            id,
            name: name_str,
            folders: Vec::new(),
            configuration_file: None,
            settings: default_empty_object(),
            launch: None,
            tasks: None,
            extensions: None,
            extra_fields: Map::new(),
        }
    }

    /// Creates a single-root workspace from a folder path.
    pub fn from_folder(path: PathBuf) -> Self {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "Workspace".to_string());
        let mut ws = Self::new(name);
        ws.add_folder(path, None);
        ws
    }

    /// Creates a multi-root workspace from a collection of folder paths.
    pub fn from_folders(paths: Vec<PathBuf>) -> Self {
        let mut ws = Self::new("Multi-Root Workspace");
        for p in paths {
            ws.add_folder(p, None);
        }
        ws
    }

    /// Parse a `.code-workspace` JSONC/JSON string, resolving relative folder paths against
    /// `workspace_file.parent()` when provided.
    pub fn from_code_workspace_str(
        content: &str,
        workspace_file: Option<&Path>,
    ) -> Result<Self, String> {
        let cleaned = strip_jsonc_comments_and_trailing_commas(content);
        let raw: Value = serde_json::from_str(&cleaned)
            .map_err(|e| format!("Failed to parse .code-workspace JSON: {e}"))?;
        if !raw.is_object() {
            return Err(".code-workspace root must be a JSON object".to_string());
        }
        let doc: CodeWorkspaceDocument = serde_json::from_value(raw)
            .map_err(|e| format!("Invalid .code-workspace structure: {e}"))?;
        if !doc.settings.is_object() {
            return Err(".code-workspace 'settings' field must be a JSON object".to_string());
        }

        let ws_name = workspace_file
            .and_then(|p| p.file_stem())
            .map(|s| s.to_string_lossy().into_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "Workspace".to_string());

        let base_dir = workspace_file.and_then(|p| p.parent());
        let mut ws = Self::new(ws_name);
        ws.settings = doc.settings;
        ws.launch = doc.launch;
        ws.tasks = doc.tasks;
        ws.extensions = doc.extensions;
        ws.extra_fields = doc.extra;

        for entry in doc.folders {
            let raw_path = PathBuf::from(&entry.path);
            let resolved = if raw_path.is_absolute() {
                normalize_lexical_path(&raw_path)
            } else if let Some(base) = base_dir {
                normalize_lexical_path(&base.join(&raw_path))
            } else {
                normalize_lexical_path(&raw_path)
            };
            ws.add_folder_in_memory(resolved, entry.name);
        }

        ws.configuration_file = workspace_file.map(Path::to_path_buf);
        Ok(ws)
    }

    /// Load a `.code-workspace` JSONC/JSON file from disk.
    pub fn from_code_workspace_file(path: &Path) -> Result<Self, String> {
        let content = std::fs::read_to_string(path).map_err(|e| {
            format!(
                "Failed to read .code-workspace file '{}': {e}",
                path.display()
            )
        })?;
        Self::from_code_workspace_str(&content, Some(path))
    }

    /// Build the serializable [`CodeWorkspaceDocument`] relative to `target_file.parent()`.
    pub fn to_code_workspace_document(&self, target_file: Option<&Path>) -> CodeWorkspaceDocument {
        let base_dir = target_file
            .or(self.configuration_file.as_deref())
            .and_then(|p| p.parent());

        let folders = self
            .folders
            .iter()
            .map(|f| {
                let path_str = if let Some(base) = base_dir {
                    relative_path_from(&f.path, base)
                } else {
                    f.path.to_string_lossy().replace('\\', "/")
                };
                let custom_name = if f.name != f.default_basename() {
                    Some(f.name.clone())
                } else {
                    None
                };
                CodeWorkspaceFolderEntry {
                    path: path_str,
                    name: custom_name,
                }
            })
            .collect();

        CodeWorkspaceDocument {
            folders,
            settings: if self.settings.is_object() {
                self.settings.clone()
            } else {
                default_empty_object()
            },
            launch: self.launch.clone(),
            tasks: self.tasks.clone(),
            extensions: self.extensions.clone(),
            extra: self.extra_fields.clone(),
        }
    }

    /// Serialize this workspace as pretty-formatted `.code-workspace` JSON.
    pub fn to_code_workspace_json(&self, target_file: Option<&Path>) -> Result<String, String> {
        let doc = self.to_code_workspace_document(target_file);
        serde_json::to_string_pretty(&doc)
            .map_err(|e| format!("Failed to serialize .code-workspace JSON: {e}"))
    }

    /// Save this workspace to its currently associated `.code-workspace` file on disk.
    pub fn save_code_workspace(&self) -> Result<(), String> {
        let path = self
            .configuration_file
            .as_deref()
            .ok_or_else(|| "Workspace has no associated .code-workspace file".to_string())?;
        let json = self.to_code_workspace_json(Some(path))?;
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).map_err(|e| {
                    format!("Failed to create directory '{}': {e}", parent.display())
                })?;
            }
        }
        std::fs::write(path, format!("{json}\n")).map_err(|e| {
            format!(
                "Failed to write .code-workspace file '{}': {e}",
                path.display()
            )
        })
    }

    /// Save this workspace to `path` as a `.code-workspace` file and bind `configuration_file`.
    pub fn save_code_workspace_as(&mut self, path: &Path) -> Result<(), String> {
        self.configuration_file = Some(path.to_path_buf());
        if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
            if !stem.is_empty() {
                self.name = stem.to_string();
            }
        }
        self.save_code_workspace()
    }

    /// Returns the path of the open `.code-workspace` file, if any.
    pub fn workspace_file(&self) -> Option<&Path> {
        self.configuration_file.as_deref()
    }

    /// Wire this workspace's embedded `.code-workspace` settings (or single-root workspace settings)
    /// and every folder's `<folder>/.vscode/settings.json` into `ConfigurationService`.
    /// Returns the number of folder settings files loaded from disk.
    pub fn apply_to_configuration(&self, config: &ConfigurationService) -> Result<usize, String> {
        config.clear_folder_settings();

        let has_embedded_settings = self
            .settings
            .as_object()
            .is_some_and(|m| !m.is_empty());

        if self.configuration_file.is_some() || has_embedded_settings {
            let embedded_json = serde_json::to_string(&self.settings)
                .map_err(|e| format!("Failed to serialize workspace settings: {e}"))?;
            config.load_workspace_settings(&embedded_json)?;
        } else if self.folders.len() == 1 {
            let _ = config.load_workspace_settings_from_disk(&self.folders[0].path)?;
        }

        let mut loaded_folders = 0usize;
        for folder in &self.folders {
            if config.load_folder_settings_from_disk(&folder.path)? {
                loaded_folders += 1;
            }
        }
        Ok(loaded_folders)
    }

    /// Load in-memory folder settings JSONC for a specific folder into `ConfigurationService`.
    pub fn load_folder_settings_into(
        &self,
        config: &ConfigurationService,
        folder: &Path,
        content: &str,
    ) -> Result<(), String> {
        config.load_folder_settings(folder, content)
    }

    fn add_folder_in_memory(&mut self, path: PathBuf, name: Option<String>) -> usize {
        if let Some(idx) = self
            .folders
            .iter()
            .position(|f| rustcode_platform::paths_equivalent(&f.path, &path))
        {
            return idx;
        }
        let index = self.folders.len();
        let folder = WorkspaceFolder::new(path, name, index);
        self.folders.push(folder);
        index
    }

    /// Adds a folder to the workspace. If the path already exists, returns the existing folder
    /// reference. When a `.code-workspace` file is open, updates it on disk automatically.
    pub fn add_folder(&mut self, path: PathBuf, name: Option<String>) -> &WorkspaceFolder {
        let prev_len = self.folders.len();
        let idx = self.add_folder_in_memory(path, name);
        if self.folders.len() != prev_len && self.configuration_file.is_some() {
            let _ = self.save_code_workspace();
        }
        &self.folders[idx]
    }

    /// Adds a folder and returns any I/O error when persisting to an open `.code-workspace` file.
    pub fn add_folder_persisted(
        &mut self,
        path: PathBuf,
        name: Option<String>,
    ) -> Result<&WorkspaceFolder, String> {
        let prev_len = self.folders.len();
        let idx = self.add_folder_in_memory(path, name);
        if self.folders.len() != prev_len && self.configuration_file.is_some() {
            self.save_code_workspace()?;
        }
        Ok(&self.folders[idx])
    }

    /// Removes a folder by path, reindexing the remaining folders. When a `.code-workspace`
    /// file is open, updates it on disk automatically.
    pub fn remove_folder(&mut self, path: &Path) -> Option<WorkspaceFolder> {
        let idx = self
            .folders
            .iter()
            .position(|f| rustcode_platform::paths_equivalent(&f.path, path))?;
        let removed = self.folders.remove(idx);
        self.reindex_folders();
        if self.configuration_file.is_some() {
            let _ = self.save_code_workspace();
        }
        Some(removed)
    }

    /// Removes a folder by path and returns any I/O error when updating an open `.code-workspace`.
    pub fn remove_folder_persisted(
        &mut self,
        path: &Path,
    ) -> Result<Option<WorkspaceFolder>, String> {
        let Some(idx) = self
            .folders
            .iter()
            .position(|f| rustcode_platform::paths_equivalent(&f.path, path))
        else {
            return Ok(None);
        };
        let removed = self.folders.remove(idx);
        self.reindex_folders();
        if self.configuration_file.is_some() {
            self.save_code_workspace()?;
        }
        Ok(Some(removed))
    }

    /// Removes a folder by URI, reindexing the remaining folders. When a `.code-workspace`
    /// file is open, updates it on disk automatically.
    pub fn remove_folder_by_uri(&mut self, uri: &str) -> Option<WorkspaceFolder> {
        let idx = self.folders.iter().position(|f| f.uri == uri)?;
        let removed = self.folders.remove(idx);
        self.reindex_folders();
        if self.configuration_file.is_some() {
            let _ = self.save_code_workspace();
        }
        Some(removed)
    }

    /// Finds the workspace folder that contains the given path.
    /// If nested folders exist, chooses the longest (deepest) matching prefix.
    pub fn get_folder_for_path(&self, path: &Path) -> Option<&WorkspaceFolder> {
        self.folders
            .iter()
            .filter(|f| f.contains_path(path))
            .max_by_key(|f| f.path.as_os_str().len())
    }

    /// Finds a workspace folder by its exact URI.
    pub fn get_folder_by_uri(&self, uri: &str) -> Option<&WorkspaceFolder> {
        self.folders.iter().find(|f| f.uri == uri)
    }

    /// Returns whether this workspace has multiple roots.
    pub fn is_multi_root(&self) -> bool {
        self.folders.len() > 1
    }

    /// Returns a slice of all workspace folders.
    pub fn folders(&self) -> &[WorkspaceFolder] {
        &self.folders
    }

    /// Returns an iterator over all workspace folders.
    pub fn iter(&self) -> impl Iterator<Item = &WorkspaceFolder> {
        self.folders.iter()
    }

    /// Checks if any workspace folder contains the given path.
    pub fn contains_path(&self, path: &Path) -> bool {
        self.folders.iter().any(|f| f.contains_path(path))
    }

    fn reindex_folders(&mut self) {
        for (i, folder) in self.folders.iter_mut().enumerate() {
            folder.index = i;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn test_single_and_multi_root_workspace() {
        let mut ws = Workspace::new("TestWorkspace");
        assert!(!ws.is_multi_root());
        assert_eq!(ws.folders().len(), 0);
        assert!(ws.workspace_file().is_none());

        // Add first folder
        ws.add_folder(
            PathBuf::from("/project/backend"),
            Some("Backend".to_string()),
        );
        assert_eq!(ws.folders().len(), 1);
        assert!(!ws.is_multi_root());

        // Add second folder
        ws.add_folder(
            PathBuf::from("/project/frontend"),
            Some("Frontend".to_string()),
        );
        assert_eq!(ws.folders().len(), 2);
        assert!(ws.is_multi_root());

        // Test path resolution
        let file1 = PathBuf::from("/project/backend/src/main.rs");
        let folder1 = ws
            .get_folder_for_path(&file1)
            .expect("found backend folder");
        assert_eq!(folder1.name, "Backend");
        assert_eq!(folder1.index, 0);
        assert_eq!(
            folder1.relative_path(&file1),
            Some(PathBuf::from("src/main.rs"))
        );

        let file2 = PathBuf::from("/project/frontend/package.json");
        let folder2 = ws
            .get_folder_for_path(&file2)
            .expect("found frontend folder");
        assert_eq!(folder2.name, "Frontend");
        assert_eq!(folder2.index, 1);

        // Outside path
        assert!(ws.get_folder_for_path(Path::new("/var/log")).is_none());
        assert!(ws.contains_path(&file1));
        assert!(!ws.contains_path(Path::new("/var/log")));

        // Remove folder and reindex
        let removed = ws.remove_folder(Path::new("/project/backend")).unwrap();
        assert_eq!(removed.name, "Backend");
        assert_eq!(ws.folders().len(), 1);
        assert!(!ws.is_multi_root());
        assert_eq!(ws.folders()[0].index, 0);
        assert_eq!(ws.folders()[0].name, "Frontend");
    }

    #[test]
    fn test_nested_folders_longest_prefix_match() {
        let mut ws = Workspace::new("NestedWorkspace");
        ws.add_folder(PathBuf::from("/monorepo"), Some("Root".to_string()));
        ws.add_folder(
            PathBuf::from("/monorepo/packages/core"),
            Some("Core".to_string()),
        );

        let file = PathBuf::from("/monorepo/packages/core/src/index.ts");
        let matched = ws.get_folder_for_path(&file).expect("matched folder");
        assert_eq!(matched.name, "Core");

        #[cfg(windows)]
        {
            let mut win_ws = Workspace::new("WinWorkspace");
            win_ws.add_folder(
                PathBuf::from(r"C:\Users\Dev\Project"),
                Some("Project".to_string()),
            );
            assert_eq!(win_ws.folders()[0].uri, "file:///C:/Users/Dev/Project");

            let decoded =
                rustcode_platform::file_uri_to_path("file:///c:/users/dev/project/src/lib.rs");
            let found = win_ws
                .get_folder_for_path(&decoded)
                .expect("matched win folder");
            assert_eq!(found.name, "Project");
            assert_eq!(
                found.relative_path(&decoded),
                Some(PathBuf::from(r"src\lib.rs"))
            );
        }
    }

    #[test]
    fn test_code_workspace_jsonc_load_save_add_remove_and_config_wiring() {
        let tmp = std::env::temp_dir().join(format!(
            "rustcode_ws_m52_{}",
            uuid::Uuid::new_v4().simple()
        ));
        let api_dir = tmp.join("services").join("api");
        let web_dir = tmp.join("apps").join("web");
        let cli_dir = tmp.join("tools").join("cli");
        std::fs::create_dir_all(api_dir.join(".vscode")).unwrap();
        std::fs::create_dir_all(web_dir.join(".vscode")).unwrap();
        std::fs::create_dir_all(&cli_dir).unwrap();

        // Folder-specific settings overrides
        std::fs::write(
            api_dir.join(".vscode").join("settings.json"),
            r#"{ "editor.tabSize": 4, "files.trimTrailingWhitespace": true }"#,
        )
        .unwrap();
        std::fs::write(
            web_dir.join(".vscode").join("settings.json"),
            r#"{ "editor.tabSize": 2 }"#,
        )
        .unwrap();

        let ws_file = tmp.join("monorepo.code-workspace");
        let jsonc = format!(
            r#"{{
                // Multi-root workspace with JSONC comments and trailing commas
                "folders": [
                    {{ "path": "services/api", "name": "API Server" }},
                    {{ "path": "{}" }},
                ],
                /* Embedded workspace-level settings */
                "settings": {{
                    "editor.tabSize": 8,
                    "editor.wordWrap": "on",
                    "custom.url": "https://example.com//not-a-comment",
                }},
                "launch": {{ "version": "0.2.0", "configurations": [] }},
                "tasks": {{ "version": "2.0.0", "tasks": [] }},
                "extensions": {{ "recommendations": ["rust-lang.rust-analyzer"] }},
            }}"#,
            web_dir.to_string_lossy().replace('\\', "/")
        );
        std::fs::write(&ws_file, jsonc).unwrap();

        // 1. Load from disk & verify folders, relative/absolute resolution, names, embedded sections
        let mut ws = Workspace::from_code_workspace_file(&ws_file).unwrap();
        assert_eq!(ws.workspace_file(), Some(ws_file.as_path()));
        assert_eq!(ws.name, "monorepo");
        assert!(ws.is_multi_root());
        assert_eq!(ws.folders.len(), 2);
        assert_eq!(ws.folders[0].name, "API Server");
        assert!(rustcode_platform::paths_equivalent(
            &ws.folders[0].path,
            &api_dir
        ));
        assert_eq!(ws.folders[1].name, "web");
        assert!(rustcode_platform::paths_equivalent(
            &ws.folders[1].path,
            &web_dir
        ));
        assert_eq!(
            ws.settings.get("custom.url"),
            Some(&json!("https://example.com//not-a-comment"))
        );
        assert!(ws.launch.is_some());
        assert!(ws.tasks.is_some());
        assert!(ws.extensions.is_some());

        // 2. Wire embedded workspace settings + multi-folder settings into ConfigurationService
        let cfg = ConfigurationService::new();
        let loaded = ws.apply_to_configuration(&cfg).unwrap();
        assert_eq!(loaded, 2);
        assert_eq!(cfg.get::<String>("editor.wordWrap"), Some("on".to_string()));
        assert_eq!(
            cfg.get_for_resource::<u64>("editor.tabSize", Some(&api_dir.join("src/main.rs"))),
            Some(4)
        );
        assert_eq!(
            cfg.get_for_resource::<u64>("editor.tabSize", Some(&web_dir.join("index.ts"))),
            Some(2)
        );
        // Outside any folder falls back to embedded .code-workspace setting (8)
        assert_eq!(cfg.get::<u64>("editor.tabSize"), Some(8));

        // 3. add_folder & remove_folder automatically update .code-workspace on disk!
        ws.add_folder(cli_dir.clone(), Some("CLI Tool".to_string()));
        assert_eq!(ws.folders.len(), 3);
        let reloaded = Workspace::from_code_workspace_file(&ws_file).unwrap();
        assert_eq!(reloaded.folders.len(), 3);
        assert_eq!(reloaded.folders[2].name, "CLI Tool");
        assert!(rustcode_platform::paths_equivalent(
            &reloaded.folders[2].path,
            &cli_dir
        ));

        ws.remove_folder(&web_dir).unwrap();
        let reloaded2 = Workspace::from_code_workspace_file(&ws_file).unwrap();
        assert_eq!(reloaded2.folders.len(), 2);
        assert_eq!(reloaded2.folders[0].name, "API Server");
        assert_eq!(reloaded2.folders[1].name, "CLI Tool");
        assert!(reloaded2.launch.is_some());
        assert!(reloaded2.tasks.is_some());
        assert!(reloaded2.extensions.is_some());

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
