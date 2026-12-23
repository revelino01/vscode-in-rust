//! Built-in core language intelligence (offline fallback) and managed LSP server discovery.
//!
//! Covers TypeScript/JavaScript, HTML, CSS/SCSS/Less, JSON/JSONC, Markdown, and Emmet
//! alongside auto-discovery for standard open-source language servers:
//! `typescript-language-server`, `vscode-html-language-server`, `vscode-css-language-server`,
//! `vscode-json-language-server`, `marksman`, `rust-analyzer`, `pyright-langserver`,
//! `gopls`, and `clangd`.

use super::manager::LspServerConfig;
use super::types::*;
use crate::dap::launch::strip_jsonc;
use parking_lot::RwLock;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

// ============================================================================
// Auto-Discovery & Managed Language Server Resolution
// ============================================================================

/// Where a discovered language server binary was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerBinarySource {
    WorkspaceLocal,
    ManagedDir,
    PathEnv,
    ToolchainBin,
}

/// A resolved language server executable on the local machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedServerBinary {
    pub command: String,
    pub path: PathBuf,
    pub source: ServerBinarySource,
}

/// Availability status for a standard language server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredServerStatus {
    pub language_id: String,
    pub command: String,
    pub args: Vec<String>,
    pub resolved: Option<ResolvedServerBinary>,
}

/// Returns the standard built-in default `LspServerConfig` catalog covering core languages
/// and major ecosystems.
pub fn default_language_server_configs() -> Vec<LspServerConfig> {
    vec![
        LspServerConfig::new("rust", "rust-analyzer", Vec::new(), vec!['.', ':']),
        LspServerConfig::new(
            "typescript",
            "typescript-language-server",
            vec!["--stdio".to_string()],
            vec!['.', '/', '@', '<'],
        ),
        LspServerConfig::new(
            "typescriptreact",
            "typescript-language-server",
            vec!["--stdio".to_string()],
            vec!['.', '/', '@', '<'],
        ),
        LspServerConfig::new(
            "javascript",
            "typescript-language-server",
            vec!["--stdio".to_string()],
            vec!['.', '/', '@'],
        ),
        LspServerConfig::new(
            "javascriptreact",
            "typescript-language-server",
            vec!["--stdio".to_string()],
            vec!['.', '/', '@', '<'],
        ),
        LspServerConfig::new(
            "html",
            "vscode-html-language-server",
            vec!["--stdio".to_string()],
            vec!['<', '/', '=', '"', '.'],
        ),
        LspServerConfig::new(
            "css",
            "vscode-css-language-server",
            vec!["--stdio".to_string()],
            vec![':', '.', '#', '@'],
        ),
        LspServerConfig::new(
            "scss",
            "vscode-css-language-server",
            vec!["--stdio".to_string()],
            vec![':', '.', '#', '@', '$'],
        ),
        LspServerConfig::new(
            "less",
            "vscode-css-language-server",
            vec!["--stdio".to_string()],
            vec![':', '.', '#', '@'],
        ),
        LspServerConfig::new(
            "json",
            "vscode-json-language-server",
            vec!["--stdio".to_string()],
            vec!['"', ':'],
        ),
        LspServerConfig::new(
            "jsonc",
            "vscode-json-language-server",
            vec!["--stdio".to_string()],
            vec!['"', ':'],
        ),
        LspServerConfig::new(
            "markdown",
            "marksman",
            vec!["server".to_string()],
            vec!['[', '#', '('],
        ),
        LspServerConfig::new(
            "python",
            "pyright-langserver",
            vec!["--stdio".to_string()],
            vec!['.', '@'],
        ),
        LspServerConfig::new("go", "gopls", Vec::new(), vec!['.']),
        LspServerConfig::new("c", "clangd", Vec::new(), vec!['.', '>', ':']),
        LspServerConfig::new("cpp", "clangd", Vec::new(), vec!['.', '>', ':']),
    ]
}

fn candidate_executable_names(command: &str) -> Vec<String> {
    #[cfg(windows)]
    {
        let mut names = vec![command.to_string()];
        let lower = command.to_ascii_lowercase();
        if !lower.ends_with(".exe") && !lower.ends_with(".cmd") && !lower.ends_with(".bat") {
            names.push(format!("{}.exe", command));
            names.push(format!("{}.cmd", command));
            names.push(format!("{}.bat", command));
        }
        names
    }
    #[cfg(not(windows))]
    {
        vec![command.to_string()]
    }
}

fn find_in_dir(dir: &Path, command: &str) -> Option<PathBuf> {
    for name in candidate_executable_names(command) {
        let p = dir.join(&name);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

fn user_home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
}

/// Resolves a language server command across workspace `node_modules/.bin`, managed server
/// directories, `PATH`, and well-known language toolchain bin folders.
pub fn resolve_server_binary(
    command: &str,
    workspace_root: Option<&Path>,
    managed_dirs: &[PathBuf],
) -> Option<ResolvedServerBinary> {
    let cmd_path = Path::new(command);
    if cmd_path.is_absolute() && cmd_path.is_file() {
        return Some(ResolvedServerBinary {
            command: command.to_string(),
            path: cmd_path.to_path_buf(),
            source: ServerBinarySource::PathEnv,
        });
    }

    // 1. Workspace-local node_modules/.bin
    if let Some(ws) = workspace_root {
        let local_bin = ws.join("node_modules").join(".bin");
        if let Some(found) = find_in_dir(&local_bin, command) {
            return Some(ResolvedServerBinary {
                command: command.to_string(),
                path: found,
                source: ServerBinarySource::WorkspaceLocal,
            });
        }
    }

    // 2. Managed / extension server directories
    let mut search_managed = managed_dirs.to_vec();
    if let Some(home) = user_home_dir() {
        search_managed.push(home.join(".rustcode").join("lsp-servers"));
        search_managed.push(home.join(".rustcode").join("lsp-servers").join("node_modules").join(".bin"));
    }
    for dir in &search_managed {
        if let Some(found) = find_in_dir(dir, command) {
            return Some(ResolvedServerBinary {
                command: command.to_string(),
                path: found,
                source: ServerBinarySource::ManagedDir,
            });
        }
    }

    // 3. System PATH
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            if let Some(found) = find_in_dir(&dir, command) {
                return Some(ResolvedServerBinary {
                    command: command.to_string(),
                    path: found,
                    source: ServerBinarySource::PathEnv,
                });
            }
        }
    }

    // 4. Well-known toolchain bin directories (~/.cargo/bin, ~/go/bin, npm global bin)
    let mut toolchain_dirs = Vec::new();
    if let Some(home) = user_home_dir() {
        toolchain_dirs.push(home.join(".cargo").join("bin"));
        toolchain_dirs.push(home.join("go").join("bin"));
        toolchain_dirs.push(home.join(".npm-global").join("bin"));
        toolchain_dirs.push(home.join(".local").join("bin"));
    }
    if let Some(appdata) = std::env::var_os("APPDATA") {
        toolchain_dirs.push(PathBuf::from(appdata).join("npm"));
    }
    for dir in &toolchain_dirs {
        if let Some(found) = find_in_dir(dir, command) {
            return Some(ResolvedServerBinary {
                command: command.to_string(),
                path: found,
                source: ServerBinarySource::ToolchainBin,
            });
        }
    }

    None
}

/// Discovers availability of all standard language servers for a workspace.
pub fn discover_standard_servers(
    workspace_root: Option<&Path>,
    managed_dirs: &[PathBuf],
) -> Vec<DiscoveredServerStatus> {
    default_language_server_configs()
        .into_iter()
        .map(|cfg| {
            let resolved = resolve_server_binary(&cfg.command, workspace_root, managed_dirs);
            DiscoveredServerStatus {
                language_id: cfg.language_id,
                command: cfg.command,
                args: cfg.args,
                resolved,
            }
        })
        .collect()
}

// ============================================================================
// Built-in Offline Core Language Service (JSON, HTML, CSS, Markdown, JS/TS, Emmet)
// ============================================================================

#[derive(Debug, Clone)]
struct TrackedDocument {
    language_id: String,
    text: String,
}

/// Lightweight offline language intelligence service for JSON, HTML, CSS, Markdown, JS/TS,
/// and Emmet abbreviations when no external LSP server is running.
pub struct BuiltinLanguageService {
    documents: RwLock<HashMap<String, TrackedDocument>>,
    json_schemas: RwLock<HashMap<String, Value>>,
}

impl Default for BuiltinLanguageService {
    fn default() -> Self {
        Self::new()
    }
}

impl BuiltinLanguageService {
    pub fn new() -> Self {
        let mut schemas = HashMap::new();
        schemas.insert("package.json".to_string(), builtin_package_json_schema());
        schemas.insert("tsconfig.json".to_string(), builtin_tsconfig_json_schema());
        schemas.insert("launch.json".to_string(), builtin_launch_json_schema());
        schemas.insert("tasks.json".to_string(), builtin_tasks_json_schema());
        schemas.insert("settings.json".to_string(), builtin_settings_json_schema());

        Self {
            documents: RwLock::new(HashMap::new()),
            json_schemas: RwLock::new(schemas),
        }
    }

    /// Registers a JSON Schema keyed by filename pattern (e.g. `"myconfig.json"`).
    pub fn register_json_schema(&self, filename_suffix: impl Into<String>, schema: Value) {
        self.json_schemas
            .write()
            .insert(filename_suffix.into().to_ascii_lowercase(), schema);
    }

    /// Returns `true` if `language_id` is handled by the built-in offline engine.
    pub fn supports_language(language_id: &str) -> bool {
        matches!(
            language_id,
            "json"
                | "jsonc"
                | "html"
                | "css"
                | "scss"
                | "less"
                | "markdown"
                | "javascript"
                | "typescript"
                | "javascriptreact"
                | "typescriptreact"
        )
    }

    pub fn open_document(&self, uri: &str, language_id: &str, text: &str) {
        self.documents.write().insert(
            uri.to_string(),
            TrackedDocument {
                language_id: language_id.to_string(),
                text: text.to_string(),
            },
        );
    }

    pub fn update_document(&self, uri: &str, text: &str) {
        if let Some(doc) = self.documents.write().get_mut(uri) {
            doc.text = text.to_string();
        }
    }

    pub fn close_document(&self, uri: &str) {
        self.documents.write().remove(uri);
    }

    pub fn get_document_text(&self, uri: &str) -> Option<String> {
        self.documents.read().get(uri).map(|d| d.text.clone())
    }

    pub fn diagnostics(&self, uri: &str) -> Vec<LspDiagnostic> {
        let Some(doc) = self.documents.read().get(uri).cloned() else {
            return Vec::new();
        };
        self.diagnostics_for_text(uri, &doc.language_id, &doc.text)
    }

    pub fn diagnostics_for_text(
        &self,
        uri: &str,
        language_id: &str,
        text: &str,
    ) -> Vec<LspDiagnostic> {
        match language_id {
            "json" | "jsonc" => {
                let schema = self.schema_for_uri(uri);
                json_diagnostics(text, language_id == "jsonc", schema.as_ref())
            }
            "html" => html_diagnostics(text),
            "css" | "scss" | "less" => css_diagnostics(text),
            "javascript" | "typescript" | "javascriptreact" | "typescriptreact" => {
                js_ts_diagnostics(text)
            }
            _ => Vec::new(),
        }
    }

    pub fn completions(
        &self,
        uri: &str,
        language_id: &str,
        position: LspPosition,
    ) -> Vec<LspCompletionItem> {
        let text = self.get_document_text(uri).unwrap_or_default();
        self.completions_for_text(uri, language_id, &text, position)
    }

    pub fn completions_for_text(
        &self,
        uri: &str,
        language_id: &str,
        text: &str,
        position: LspPosition,
    ) -> Vec<LspCompletionItem> {
        match language_id {
            "json" | "jsonc" => {
                let schema = self.schema_for_uri(uri);
                json_completions(text, position, schema.as_ref())
            }
            "html" => html_completions(text, position),
            "css" | "scss" | "less" => css_completions(text, position),
            "markdown" => markdown_completions(text, position),
            "javascript" | "typescript" | "javascriptreact" | "typescriptreact" => {
                js_ts_completions(text, position, language_id.starts_with("typescript"))
            }
            _ => Vec::new(),
        }
    }

    pub fn hover(&self, uri: &str, language_id: &str, position: LspPosition) -> Option<Hover> {
        let text = self.get_document_text(uri)?;
        self.hover_for_text(uri, language_id, &text, position)
    }

    pub fn hover_for_text(
        &self,
        uri: &str,
        language_id: &str,
        text: &str,
        position: LspPosition,
    ) -> Option<Hover> {
        match language_id {
            "json" | "jsonc" => {
                let schema = self.schema_for_uri(uri)?;
                json_hover(text, position, &schema)
            }
            "markdown" => markdown_hover(text, position),
            "javascript" | "typescript" | "javascriptreact" | "typescriptreact" => {
                js_ts_hover(text, position)
            }
            _ => None,
        }
    }

    pub fn formatting(
        &self,
        uri: &str,
        language_id: &str,
        options: &FormattingOptions,
    ) -> Vec<LspTextEdit> {
        let Some(text) = self.get_document_text(uri) else {
            return Vec::new();
        };
        self.formatting_for_text(language_id, &text, options)
    }

    /// Languages the built-in service can format (VS Code ships its own formatters
    /// for these through the bundled language features extensions).
    pub fn supports_formatting(language_id: &str) -> bool {
        matches!(language_id, "json" | "jsonc")
    }

    pub fn formatting_for_text(
        &self,
        language_id: &str,
        text: &str,
        options: &FormattingOptions,
    ) -> Vec<LspTextEdit> {
        match language_id {
            "json" | "jsonc" => format_json_document(text, language_id == "jsonc", options),
            _ => Vec::new(),
        }
    }

    pub fn document_symbols(&self, uri: &str, language_id: &str) -> Vec<SymbolInformation> {
        let Some(text) = self.get_document_text(uri) else {
            return Vec::new();
        };
        self.document_symbols_for_text(uri, language_id, &text)
    }

    pub fn document_symbols_for_text(
        &self,
        uri: &str,
        language_id: &str,
        text: &str,
    ) -> Vec<SymbolInformation> {
        match language_id {
            "json" | "jsonc" => json_symbols(uri, text),
            "html" => html_symbols(uri, text),
            "css" | "scss" | "less" => css_symbols(uri, text),
            "markdown" => markdown_symbols(uri, text),
            "javascript" | "typescript" | "javascriptreact" | "typescriptreact" => {
                js_ts_symbols(uri, text)
            }
            _ => Vec::new(),
        }
    }

    pub fn folding_ranges(&self, uri: &str, language_id: &str) -> Vec<FoldingRange> {
        let Some(text) = self.get_document_text(uri) else {
            return Vec::new();
        };
        self.folding_ranges_for_text(language_id, &text)
    }

    pub fn folding_ranges_for_text(&self, language_id: &str, text: &str) -> Vec<FoldingRange> {
        match language_id {
            "json" | "jsonc" | "css" | "scss" | "less" | "javascript" | "typescript"
            | "javascriptreact" | "typescriptreact" => brace_folding_ranges(text),
            "html" => html_folding_ranges(text),
            "markdown" => markdown_folding_ranges(text),
            _ => Vec::new(),
        }
    }

    pub fn document_links(&self, uri: &str, language_id: &str) -> Vec<DocumentLink> {
        let Some(text) = self.get_document_text(uri) else {
            return Vec::new();
        };
        self.document_links_for_text(language_id, &text)
    }

    pub fn document_links_for_text(&self, language_id: &str, text: &str) -> Vec<DocumentLink> {
        match language_id {
            "markdown" => markdown_links(text),
            _ => Vec::new(),
        }
    }

    pub fn document_colors(&self, uri: &str, language_id: &str) -> Vec<ColorInformation> {
        let Some(text) = self.get_document_text(uri) else {
            return Vec::new();
        };
        self.document_colors_for_text(language_id, &text)
    }

    pub fn document_colors_for_text(&self, language_id: &str, text: &str) -> Vec<ColorInformation> {
        match language_id {
            "css" | "scss" | "less" | "html" => css_extract_colors(text),
            _ => Vec::new(),
        }
    }

    pub fn color_presentations(&self, color: LspColor, range: LspRange) -> Vec<ColorPresentation> {
        css_color_presentations(color, range)
    }

    pub fn linked_editing_range(
        &self,
        uri: &str,
        language_id: &str,
        position: LspPosition,
    ) -> Option<LinkedEditingRanges> {
        let text = self.get_document_text(uri)?;
        self.linked_editing_range_for_text(language_id, &text, position)
    }

    pub fn linked_editing_range_for_text(
        &self,
        language_id: &str,
        text: &str,
        position: LspPosition,
    ) -> Option<LinkedEditingRanges> {
        match language_id {
            "html" | "javascriptreact" | "typescriptreact" => {
                html_linked_editing_range(text, position)
            }
            _ => None,
        }
    }

    fn schema_for_uri(&self, uri: &str) -> Option<Value> {
        let lower = uri.to_ascii_lowercase();
        let schemas = self.json_schemas.read();
        for (suffix, schema) in schemas.iter() {
            if lower.ends_with(suffix) {
                return Some(schema.clone());
            }
        }
        None
    }
}

// ============================================================================
// Built-in JSON Schemas + Diagnostics + Formatting + Symbols
// ============================================================================

fn builtin_package_json_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "name": { "type": "string", "description": "Package name (lowercase, URL-safe)." },
            "version": { "type": "string", "description": "SemVer package version." },
            "description": { "type": "string", "description": "Package description." },
            "main": { "type": "string", "description": "Primary entry point module." },
            "type": { "type": "string", "enum": ["commonjs", "module"], "description": "Module format for .js files." },
            "scripts": { "type": "object", "description": "NPM lifecycle and custom scripts." },
            "dependencies": { "type": "object", "description": "Runtime package dependencies." },
            "devDependencies": { "type": "object", "description": "Development-only package dependencies." },
            "private": { "type": "boolean", "description": "Prevent accidental publishing to npm." },
            "license": { "type": "string", "description": "SPDX license identifier." }
        }
    })
}

fn builtin_tsconfig_json_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "compilerOptions": { "type": "object", "description": "TypeScript compiler configuration options." },
            "include": { "type": "array", "description": "Glob patterns of files to include." },
            "exclude": { "type": "array", "description": "Glob patterns of files to exclude." },
            "extends": { "type": "string", "description": "Path to a base tsconfig file to inherit from." },
            "references": { "type": "array", "description": "Project references for composite builds." }
        }
    })
}

fn builtin_launch_json_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "version": { "type": "string", "description": "Schema version of launch.json (e.g. 0.2.0)." },
            "configurations": { "type": "array", "description": "List of debug launch/attach configurations." },
            "compounds": { "type": "array", "description": "Multi-target compound debug configurations." },
            "inputs": { "type": "array", "description": "Interactive input variable definitions." }
        }
    })
}

fn builtin_tasks_json_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "version": { "type": "string", "description": "Task configuration version (2.0.0)." },
            "tasks": { "type": "array", "description": "Configured workspace tasks." },
            "inputs": { "type": "array", "description": "Interactive input variables for tasks." }
        }
    })
}

fn builtin_settings_json_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "editor.tabSize": { "type": "integer", "minimum": 1, "description": "Number of spaces a tab is equal to." },
            "editor.insertSpaces": { "type": "boolean", "description": "Insert spaces when pressing Tab." },
            "editor.fontSize": { "type": "number", "minimum": 6, "description": "Editor font size in pixels." },
            "editor.wordWrap": { "type": "string", "enum": ["off", "on", "wordWrapColumn", "bounded"], "description": "Controls how lines should wrap." },
            "files.autoSave": { "type": "string", "enum": ["off", "afterDelay", "onFocusChange", "onWindowChange"], "description": "Controls auto save of editors." },
            "files.eol": { "type": "string", "enum": ["\n", "\r\n", "auto"], "description": "Default end of line character." }
        }
    })
}

pub fn json_diagnostics(text: &str, allow_jsonc: bool, schema: Option<&Value>) -> Vec<LspDiagnostic> {
    let mut diags = Vec::new();
    let parse_src = if allow_jsonc {
        match strip_jsonc(text) {
            Ok(clean) => clean,
            Err(err) => {
                diags.push(LspDiagnostic {
                    range: LspRange::new(LspPosition::new(0, 0), LspPosition::new(0, 1)),
                    severity: Some(DiagnosticSeverity::Error),
                    message: err.to_string(),
                    source: Some("rustcode-json".to_string()),
                    code: Some(DiagnosticCode::String("jsonc-syntax".to_string())),
                });
                return diags;
            }
        }
    } else {
        text.to_string()
    };

    let parsed: Value = match serde_json::from_str(&parse_src) {
        Ok(v) => v,
        Err(err) => {
            let line = err.line().saturating_sub(1) as u32;
            let col = err.column().saturating_sub(1) as u32;
            diags.push(LspDiagnostic {
                range: LspRange::new(LspPosition::new(line, col), LspPosition::new(line, col + 1)),
                severity: Some(DiagnosticSeverity::Error),
                message: err.to_string(),
                source: Some("rustcode-json".to_string()),
                code: Some(DiagnosticCode::String("json-syntax".to_string())),
            });
            return diags;
        }
    };

    // Detect duplicate top-level / line-level object keys
    let mut seen_at_depth: Vec<HashSet<String>> = vec![HashSet::new()];
    let mut depth = 0usize;
    for (line_idx, line) in text.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.starts_with("//") {
            continue;
        }
        if let Some(key) = extract_json_key_on_line(trimmed) {
            if let Some(set) = seen_at_depth.get_mut(depth) {
                if !set.insert(key.clone()) {
                    let col = line.find(&format!("\"{}\"", key)).unwrap_or(0) as u32;
                    diags.push(LspDiagnostic {
                        range: LspRange::new(
                            LspPosition::new(line_idx as u32, col),
                            LspPosition::new(line_idx as u32, col + key.len() as u32 + 2),
                        ),
                        severity: Some(DiagnosticSeverity::Warning),
                        message: format!("Duplicate object key \"{}\"", key),
                        source: Some("rustcode-json".to_string()),
                        code: Some(DiagnosticCode::String("duplicate-key".to_string())),
                    });
                }
            }
        }
        for ch in trimmed.chars() {
            if ch == '{' {
                depth += 1;
                if seen_at_depth.len() <= depth {
                    seen_at_depth.push(HashSet::new());
                } else {
                    seen_at_depth[depth].clear();
                }
            } else if ch == '}' && depth > 0 {
                seen_at_depth[depth].clear();
                depth -= 1;
            }
        }
    }

    // Validate against JSON schema if available
    if let Some(sch) = schema {
        validate_value_against_schema(&parsed, sch, text, "", &mut diags);
    }

    diags
}

fn validate_value_against_schema(
    value: &Value,
    schema: &Value,
    raw_text: &str,
    path: &str,
    diags: &mut Vec<LspDiagnostic>,
) {
    if let Some(expected_type) = schema.get("type").and_then(|t| t.as_str()) {
        let ok = match expected_type {
            "object" => value.is_object(),
            "array" => value.is_array(),
            "string" => value.is_string(),
            "boolean" => value.is_boolean(),
            "integer" => value.as_i64().is_some() || value.as_u64().is_some(),
            "number" => value.is_number(),
            "null" => value.is_null(),
            _ => true,
        };
        if !ok {
            let range = find_key_range_in_text(raw_text, path);
            diags.push(LspDiagnostic {
                range,
                severity: Some(DiagnosticSeverity::Warning),
                message: format!(
                    "Incorrect type for '{}': expected {}",
                    if path.is_empty() { "$" } else { path },
                    expected_type
                ),
                source: Some("rustcode-json-schema".to_string()),
                code: Some(DiagnosticCode::String("schema-type".to_string())),
            });
            return;
        }
    }

    if let Some(enum_vals) = schema.get("enum").and_then(|e| e.as_array()) {
        if !enum_vals.contains(value) {
            let range = find_key_range_in_text(raw_text, path);
            diags.push(LspDiagnostic {
                range,
                severity: Some(DiagnosticSeverity::Warning),
                message: format!(
                    "Value for '{}' is not one of the allowed enum values",
                    if path.is_empty() { "$" } else { path }
                ),
                source: Some("rustcode-json-schema".to_string()),
                code: Some(DiagnosticCode::String("schema-enum".to_string())),
            });
        }
    }

    if let Some(min) = schema.get("minimum").and_then(|m| m.as_f64()) {
        if let Some(num) = value.as_f64() {
            if num < min {
                diags.push(LspDiagnostic {
                    range: find_key_range_in_text(raw_text, path),
                    severity: Some(DiagnosticSeverity::Warning),
                    message: format!("Value {} for '{}' is below minimum {}", num, path, min),
                    source: Some("rustcode-json-schema".to_string()),
                    code: Some(DiagnosticCode::String("schema-minimum".to_string())),
                });
            }
        }
    }

    if let Some(max) = schema.get("maximum").and_then(|m| m.as_f64()) {
        if let Some(num) = value.as_f64() {
            if num > max {
                diags.push(LspDiagnostic {
                    range: find_key_range_in_text(raw_text, path),
                    severity: Some(DiagnosticSeverity::Warning),
                    message: format!("Value {} for '{}' exceeds maximum {}", num, path, max),
                    source: Some("rustcode-json-schema".to_string()),
                    code: Some(DiagnosticCode::String("schema-maximum".to_string())),
                });
            }
        }
    }

    if let Some(obj) = value.as_object() {
        if let Some(required) = schema.get("required").and_then(|r| r.as_array()) {
            for req in required.iter().filter_map(|v| v.as_str()) {
                if !obj.contains_key(req) {
                    diags.push(LspDiagnostic {
                        range: LspRange::new(LspPosition::new(0, 0), LspPosition::new(0, 1)),
                        severity: Some(DiagnosticSeverity::Warning),
                        message: format!("Missing required property \"{}\"", req),
                        source: Some("rustcode-json-schema".to_string()),
                        code: Some(DiagnosticCode::String("schema-required".to_string())),
                    });
                }
            }
        }

        let props = schema.get("properties").and_then(|p| p.as_object());
        let disallow_additional = schema
            .get("additionalProperties")
            .and_then(|a| a.as_bool())
            == Some(false);

        for (k, v) in obj {
            if let Some(prop_schema) = props.and_then(|p| p.get(k)) {
                validate_value_against_schema(v, prop_schema, raw_text, k, diags);
            } else if disallow_additional {
                diags.push(LspDiagnostic {
                    range: find_key_range_in_text(raw_text, k),
                    severity: Some(DiagnosticSeverity::Warning),
                    message: format!("Property \"{}\" is not allowed by schema", k),
                    source: Some("rustcode-json-schema".to_string()),
                    code: Some(DiagnosticCode::String("schema-additional".to_string())),
                });
            }
        }
    }
}

fn find_key_range_in_text(text: &str, key: &str) -> LspRange {
    if !key.is_empty() {
        let needle = format!("\"{}\"", key);
        for (idx, line) in text.lines().enumerate() {
            if let Some(col) = line.find(&needle) {
                return LspRange::new(
                    LspPosition::new(idx as u32, col as u32),
                    LspPosition::new(idx as u32, (col + needle.len()) as u32),
                );
            }
        }
    }
    LspRange::new(LspPosition::new(0, 0), LspPosition::new(0, 1))
}

fn extract_json_key_on_line(trimmed: &str) -> Option<String> {
    if !trimmed.starts_with('"') {
        return None;
    }
    let rest = &trimmed[1..];
    let end_quote = rest.find('"')?;
    let after = rest[end_quote + 1..].trim_start();
    if after.starts_with(':') {
        Some(rest[..end_quote].to_string())
    } else {
        None
    }
}

pub fn format_json_document(
    text: &str,
    allow_jsonc: bool,
    options: &FormattingOptions,
) -> Vec<LspTextEdit> {
    let parse_src = if allow_jsonc {
        match strip_jsonc(text) {
            Ok(clean) => clean,
            Err(_) => return Vec::new(),
        }
    } else {
        text.to_string()
    };

    // Only format documents that parse, but format from the source tokens rather than the
    // parsed value: re-printing a `serde_json::Value` sorts object keys and drops comments,
    // number spellings and duplicate keys. Like VS Code, only whitespace changes.
    if serde_json::from_str::<serde::de::IgnoredAny>(&parse_src).is_err() {
        return Vec::new();
    }

    let indent_unit = if options.insert_spaces {
        " ".repeat(options.tab_size.max(1) as usize)
    } else {
        "\t".to_string()
    };
    let Some(mut formatted) = format_json_tokens(text, &indent_unit) else {
        return Vec::new();
    };
    if options.insert_final_newline.unwrap_or(true) {
        formatted.push('\n');
    }

    if formatted == text {
        return Vec::new();
    }

    let end_pos = byte_offset_to_lsp_position(text, text.len());
    vec![LspTextEdit::new(
        LspRange::new(LspPosition::new(0, 0), end_pos),
        formatted,
    )]
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum JsonTok<'a> {
    Open(char),
    Close(char),
    Comma,
    Colon,
    LineComment(&'a str),
    BlockComment(&'a str),
    Value(&'a str),
}

/// Split JSON/JSONC source into tokens, each tagged with whether a line break preceded it.
fn scan_json_tokens(text: &str) -> Option<Vec<(JsonTok<'_>, bool)>> {
    let bytes = text.as_bytes();
    let mut toks = Vec::new();
    let mut i = 0;
    let mut newline_before = false;
    while i < bytes.len() {
        let c = bytes[i];
        match c {
            b' ' | b'\t' | b'\r' => i += 1,
            b'\n' => {
                newline_before = true;
                i += 1;
            }
            b'{' | b'[' => {
                toks.push((JsonTok::Open(c as char), newline_before));
                i += 1;
            }
            b'}' | b']' => {
                toks.push((JsonTok::Close(c as char), newline_before));
                i += 1;
            }
            b',' => {
                toks.push((JsonTok::Comma, newline_before));
                i += 1;
            }
            b':' => {
                toks.push((JsonTok::Colon, newline_before));
                i += 1;
            }
            b'/' if bytes.get(i + 1) == Some(&b'/') => {
                let end = text[i..].find('\n').map_or(text.len(), |n| i + n);
                toks.push((JsonTok::LineComment(text[i..end].trim_end()), newline_before));
                i = end;
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                let end = text[i + 2..].find("*/").map(|n| i + 2 + n + 2)?;
                toks.push((JsonTok::BlockComment(&text[i..end]), newline_before));
                i = end;
            }
            b'"' => {
                let mut j = i + 1;
                loop {
                    match bytes.get(j)? {
                        b'\\' => j += 2,
                        b'"' => break,
                        _ => j += 1,
                    }
                }
                toks.push((JsonTok::Value(&text[i..=j]), newline_before));
                i = j + 1;
            }
            _ => {
                let start = i;
                while i < bytes.len()
                    && !matches!(
                        bytes[i],
                        b' ' | b'\t' | b'\r' | b'\n' | b'{' | b'}' | b'[' | b']' | b',' | b':' | b'"'
                    )
                    && !(bytes[i] == b'/' && matches!(bytes.get(i + 1), Some(b'/') | Some(b'*')))
                {
                    i += 1;
                }
                toks.push((JsonTok::Value(&text[start..i]), newline_before));
            }
        }
        if !matches!(c, b' ' | b'\t' | b'\r' | b'\n') {
            newline_before = false;
        }
    }
    Some(toks)
}

/// Re-indent JSON/JSONC source, changing whitespace only: keys keep their order, and
/// comments, number spellings, string escapes and duplicate keys are kept as written.
fn format_json_tokens(text: &str, indent: &str) -> Option<String> {
    let toks = scan_json_tokens(text.strip_prefix('\u{feff}').unwrap_or(text))?;
    let mut out = String::with_capacity(text.len() + text.len() / 4);
    let mut level: usize = 0;
    let mut need_newline = false;
    let mut prev: Option<JsonTok<'_>> = None;
    let newline = |out: &mut String, level: usize| {
        while out.ends_with(' ') {
            out.pop();
        }
        out.push('\n');
        for _ in 0..level {
            out.push_str(indent);
        }
    };
    let mut idx = 0;
    while idx < toks.len() {
        let (tok, nl_before) = toks[idx];
        let after_comment = matches!(
            prev,
            Some(JsonTok::LineComment(_)) | Some(JsonTok::BlockComment(_))
        );
        match tok {
            JsonTok::LineComment(c) | JsonTok::BlockComment(c) => {
                // A comment keeps its place: on its own line if it had one, otherwise
                // trailing the token before it (`"a": 1, // note`).
                let is_line = matches!(tok, JsonTok::LineComment(_));
                if out.is_empty() {
                    need_newline = is_line;
                } else if nl_before {
                    newline(&mut out, level);
                    need_newline = is_line;
                } else {
                    out.push(' ');
                    need_newline |= is_line;
                }
                out.push_str(c);
            }
            JsonTok::Close(c) => {
                level = level.saturating_sub(1);
                if matches!(prev, Some(JsonTok::Open(_))) {
                    out.push(c);
                } else {
                    newline(&mut out, level);
                    out.push(c);
                }
                need_newline = false;
            }
            _ => {
                if need_newline || (after_comment && nl_before) {
                    newline(&mut out, level);
                } else if after_comment && !matches!(tok, JsonTok::Comma) {
                    out.push(' ');
                }
                need_newline = false;
                match tok {
                    JsonTok::Open(c) => {
                        out.push(c);
                        level += 1;
                        need_newline =
                            !matches!(toks.get(idx + 1), Some((JsonTok::Close(_), _)));
                    }
                    JsonTok::Comma => {
                        out.push(',');
                        need_newline = true;
                    }
                    JsonTok::Colon => out.push_str(": "),
                    JsonTok::Value(v) => out.push_str(v),
                    _ => {}
                }
            }
        }
        prev = Some(tok);
        idx += 1;
    }
    while out.ends_with(' ') {
        out.pop();
    }
    Some(out)
}

fn json_symbols(uri: &str, text: &str) -> Vec<SymbolInformation> {
    let mut syms = Vec::new();
    for (idx, line) in text.lines().enumerate() {
        let trimmed = line.trim();
        if let Some(key) = extract_json_key_on_line(trimmed) {
            let after_colon = trimmed
                .split_once(':')
                .map(|(_, r)| r.trim_start())
                .unwrap_or("");
            let kind = if after_colon.starts_with('{') {
                SymbolKind::Object
            } else if after_colon.starts_with('[') {
                SymbolKind::Array
            } else if after_colon.starts_with('"') {
                SymbolKind::String
            } else if after_colon.starts_with("true") || after_colon.starts_with("false") {
                SymbolKind::Boolean
            } else if after_colon.starts_with("null") {
                SymbolKind::Null
            } else {
                SymbolKind::Number
            };
            let col = line.find(&format!("\"{}\"", key)).unwrap_or(0) as u32;
            syms.push(SymbolInformation {
                name: key.clone(),
                kind,
                tags: None,
                deprecated: None,
                location: LspLocation {
                    uri: uri.to_string(),
                    range: LspRange::new(
                        LspPosition::new(idx as u32, col),
                        LspPosition::new(idx as u32, col + key.len() as u32 + 2),
                    ),
                },
                container_name: None,
            });
        }
    }
    syms
}

fn json_completions(
    _text: &str,
    _position: LspPosition,
    schema: Option<&Value>,
) -> Vec<LspCompletionItem> {
    let Some(props) = schema.and_then(|s| s.get("properties")).and_then(|p| p.as_object()) else {
        return Vec::new();
    };
    props
        .iter()
        .map(|(k, v)| {
            let detail = v
                .get("type")
                .and_then(|t| t.as_str())
                .map(ToString::to_string);
            let doc = v
                .get("description")
                .and_then(|d| d.as_str())
                .map(ToString::to_string);
            let insert = match v.get("type").and_then(|t| t.as_str()) {
                Some("object") => format!("\"{}\": {{$0}}", k),
                Some("array") => format!("\"{}\": [$0]", k),
                Some("boolean") => format!("\"{}\": true", k),
                Some("number") | Some("integer") => format!("\"{}\": 0", k),
                _ => format!("\"{}\": \"$0\"", k),
            };
            let mut item = LspCompletionItem::new(k.clone())
                .with_kind(CompletionItemKind::Property)
                .with_insert_text(insert);
            item.insert_text_format = Some(InsertTextFormat::Snippet);
            if let Some(d) = detail {
                item = item.with_detail(d);
            }
            if let Some(doc_str) = doc {
                item = item.with_doc(doc_str);
            }
            item
        })
        .collect()
}

fn json_hover(text: &str, position: LspPosition, schema: &Value) -> Option<Hover> {
    let line = text.lines().nth(position.line as usize)?;
    let key = extract_json_key_on_line(line.trim())?;
    let prop = schema.get("properties")?.get(&key)?;
    let desc = prop.get("description").and_then(|d| d.as_str()).unwrap_or("");
    let typ = prop.get("type").and_then(|t| t.as_str()).unwrap_or("any");
    Some(Hover {
        contents: MarkupContent::markdown(format!("**`{}`** (`{}`)\n\n{}", key, typ, desc)),
        range: None,
    })
}

// ============================================================================
// Emmet HTML & CSS Abbreviation Expander
// ============================================================================

const HTML_VOID_ELEMENTS: &[&str] = &[
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source",
    "track", "wbr",
];

#[derive(Debug, Clone)]
struct EmmetNode {
    tag: String,
    id: Option<String>,
    classes: Vec<String>,
    attrs: Vec<(String, Option<String>)>,
    text: Option<String>,
    repeat: usize,
    children: Vec<EmmetNode>,
}

/// Expands an Emmet HTML abbreviation such as `ul#nav>li.item*3>a[href="#"]{Item $}` or `!`.
pub fn expand_emmet_html(abbr: &str) -> Option<String> {
    let trimmed = abbr.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed == "!" {
        return Some(
            "<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n  <meta charset=\"UTF-8\">\n  <meta name=\"viewport\" content=\"width=device-width, initial-scale=1.0\">\n  <title>Document</title>\n</head>\n<body>\n  \n</body>\n</html>"
                .to_string(),
        );
    }

    // Must start with valid tag/id/class char and not already be raw HTML
    let first = trimmed.chars().next()?;
    if !(first.is_ascii_alphabetic() || first == '.' || first == '#') {
        return None;
    }
    if trimmed.contains('<') || trimmed.contains(';') {
        return None;
    }

    let roots = parse_emmet_tree(trimmed)?;
    if roots.is_empty() {
        return None;
    }

    let mut out = String::new();
    for (idx, root) in roots.iter().enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        render_emmet_node(root, 1, 0, &mut out);
    }
    Some(out)
}

fn parse_emmet_tree(expr: &str) -> Option<Vec<EmmetNode>> {
    // Tokenize into node specs and operators ('>', '+', '^') outside [...] and {...}
    #[derive(Debug)]
    enum Token {
        Node(EmmetNode),
        Child,
        Sibling,
        Climb,
    }

    let mut tokens = Vec::new();
    let bytes = expr.as_bytes();
    let mut i = 0usize;
    let mut start = 0usize;
    let mut in_bracket = 0usize;
    let mut in_brace = 0usize;

    while i < bytes.len() {
        let b = bytes[i];
        match b {
            b'[' if in_brace == 0 => in_bracket += 1,
            b']' if in_brace == 0 && in_bracket > 0 => in_bracket -= 1,
            b'{' if in_bracket == 0 => in_brace += 1,
            b'}' if in_bracket == 0 && in_brace > 0 => in_brace -= 1,
            b'>' | b'+' | b'^' if in_bracket == 0 && in_brace == 0 => {
                if i > start {
                    tokens.push(Token::Node(parse_emmet_node(&expr[start..i])?));
                }
                tokens.push(match b {
                    b'>' => Token::Child,
                    b'+' => Token::Sibling,
                    _ => Token::Climb,
                });
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    if start < bytes.len() {
        tokens.push(Token::Node(parse_emmet_node(&expr[start..])?));
    }
    if in_bracket != 0 || in_brace != 0 {
        return None;
    }

    // Build tree using an explicit parent path stack of indices into nested children
    let mut roots: Vec<EmmetNode> = Vec::new();
    let mut path: Vec<usize> = Vec::new();
    let mut expect_child = false;

    for tok in tokens {
        match tok {
            Token::Child => {
                expect_child = true;
            }
            Token::Sibling => {
                if !path.is_empty() {
                    path.pop();
                }
                expect_child = false;
            }
            Token::Climb => {
                if !path.is_empty() {
                    path.pop();
                }
                if !path.is_empty() {
                    path.pop();
                }
                expect_child = false;
            }
            Token::Node(node) => {
                if !expect_child && !path.is_empty() {
                    path.pop();
                }
                expect_child = false;

                let parent_children = navigate_children_mut(&mut roots, &path);
                let new_idx = parent_children.len();
                parent_children.push(node);
                path.push(new_idx);
            }
        }
    }

    Some(roots)
}

fn navigate_children_mut<'a>(
    roots: &'a mut Vec<EmmetNode>,
    path: &[usize],
) -> &'a mut Vec<EmmetNode> {
    let mut current = roots;
    for &idx in path {
        current = &mut current[idx].children;
    }
    current
}

fn parse_emmet_node(spec: &str) -> Option<EmmetNode> {
    let s = spec.trim();
    if s.is_empty() {
        return None;
    }
    let mut tag = String::new();
    let mut id: Option<String> = None;
    let mut classes = Vec::new();
    let mut attrs = Vec::new();
    let mut text: Option<String> = None;
    let mut repeat = 1usize;

    let chars: Vec<char> = s.chars().collect();
    let mut i = 0usize;

    // Parse optional tag name at start
    if i < chars.len() && chars[i].is_ascii_alphabetic() {
        let start = i;
        while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '-' || chars[i] == ':')
        {
            i += 1;
        }
        tag = chars[start..i].iter().collect();
    }

    while i < chars.len() {
        match chars[i] {
            '#' => {
                i += 1;
                let start = i;
                while i < chars.len()
                    && (chars[i].is_ascii_alphanumeric()
                        || matches!(chars[i], '-' | '_' | '$'))
                {
                    i += 1;
                }
                if i > start {
                    id = Some(chars[start..i].iter().collect());
                }
            }
            '.' => {
                i += 1;
                let start = i;
                while i < chars.len()
                    && (chars[i].is_ascii_alphanumeric()
                        || matches!(chars[i], '-' | '_' | '$'))
                {
                    i += 1;
                }
                if i > start {
                    classes.push(chars[start..i].iter().collect());
                }
            }
            '[' => {
                i += 1;
                let start = i;
                while i < chars.len() && chars[i] != ']' {
                    i += 1;
                }
                let inner: String = chars[start..i].iter().collect();
                if i < chars.len() && chars[i] == ']' {
                    i += 1;
                }
                for part in inner.split_whitespace() {
                    if let Some((k, v)) = part.split_once('=') {
                        let cleaned = v.trim_matches(|c| c == '"' || c == '\'').to_string();
                        attrs.push((k.to_string(), Some(cleaned)));
                    } else if !part.is_empty() {
                        attrs.push((part.to_string(), None));
                    }
                }
            }
            '{' => {
                i += 1;
                let start = i;
                while i < chars.len() && chars[i] != '}' {
                    i += 1;
                }
                text = Some(chars[start..i].iter().collect());
                if i < chars.len() && chars[i] == '}' {
                    i += 1;
                }
            }
            '*' => {
                i += 1;
                let start = i;
                while i < chars.len() && chars[i].is_ascii_digit() {
                    i += 1;
                }
                let num_str: String = chars[start..i].iter().collect();
                repeat = num_str.parse::<usize>().ok()?.clamp(1, 50);
            }
            _ => return None,
        }
    }

    if tag.is_empty() {
        tag = "div".to_string();
    }

    Some(EmmetNode {
        tag,
        id,
        classes,
        attrs,
        text,
        repeat,
        children: Vec::new(),
    })
}

fn expand_emmet_numbering(input: &str, index: usize) -> String {
    let mut out = String::with_capacity(input.len());
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '$' {
            let start = i;
            while i < chars.len() && chars[i] == '$' {
                i += 1;
            }
            let width = i - start;
            out.push_str(&format!("{:0width$}", index, width = width));
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    out
}

/// Attributes Emmet writes without a value when the abbreviation gives none (`input[disabled]`).
const EMMET_BOOLEAN_ATTRIBUTES: &[&str] = &[
    "async", "autofocus", "autoplay", "checked", "controls", "default", "defer", "disabled",
    "hidden", "loop", "multiple", "muted", "novalidate", "open", "readonly", "required",
    "reversed", "selected",
];

/// Attributes Emmet adds to a bare tag (`a` gives `<a href="">`), as VS Code does.
const EMMET_DEFAULT_ATTRIBUTES: &[(&str, &[(&str, &str)])] = &[
    ("a", &[("href", "")]),
    ("img", &[("src", ""), ("alt", "")]),
    ("input", &[("type", "text")]),
    ("link", &[("rel", "stylesheet"), ("href", "")]),
    ("form", &[("action", "")]),
    ("label", &[("for", "")]),
];

fn render_emmet_node(node: &EmmetNode, parent_index: usize, depth: usize, out: &mut String) {
    let count = node.repeat.max(1);
    for r in 1..=count {
        if r > 1 {
            out.push('\n');
        }
        let num = if count > 1 { r } else { parent_index };
        let indent = "  ".repeat(depth);
        out.push_str(&indent);
        out.push('<');
        out.push_str(&node.tag);
        let attr_text = |k: &str, v: &Option<String>| match v {
            Some(val) => format!(" {}=\"{}\"", k, expand_emmet_numbering(val, num)),
            None if EMMET_BOOLEAN_ATTRIBUTES.contains(&k.to_ascii_lowercase().as_str()) => {
                format!(" {k}")
            }
            // `a[href]` gives `<a href="">`, as in VS Code.
            None => format!(" {k}=\"\""),
        };
        // Emmet's default attributes for a few tags come first; the abbreviation may set them.
        let defaults = EMMET_DEFAULT_ATTRIBUTES
            .iter()
            .find(|(tag, _)| tag.eq_ignore_ascii_case(&node.tag))
            .map_or(&[][..], |(_, attrs)| *attrs);
        for (k, default) in defaults {
            match node.attrs.iter().find(|(name, _)| name.eq_ignore_ascii_case(k)) {
                Some((name, v)) => out.push_str(&attr_text(name, v)),
                None => out.push_str(&format!(" {k}=\"{default}\"")),
            }
        }
        if let Some(id) = &node.id {
            out.push_str(&format!(" id=\"{}\"", expand_emmet_numbering(id, num)));
        }
        if !node.classes.is_empty() {
            let cls: Vec<String> = node
                .classes
                .iter()
                .map(|c| expand_emmet_numbering(c, num))
                .collect();
            out.push_str(&format!(" class=\"{}\"", cls.join(" ")));
        }
        for (k, v) in &node.attrs {
            if !defaults.iter().any(|(d, _)| d.eq_ignore_ascii_case(k)) {
                out.push_str(&attr_text(k, v));
            }
        }
        out.push('>');

        if HTML_VOID_ELEMENTS.contains(&node.tag.to_ascii_lowercase().as_str()) {
            continue;
        }

        if let Some(txt) = &node.text {
            out.push_str(&expand_emmet_numbering(txt, num));
        }

        if !node.children.is_empty() {
            out.push('\n');
            for (ci, child) in node.children.iter().enumerate() {
                if ci > 0 {
                    out.push('\n');
                }
                render_emmet_node(child, num, depth + 1, out);
            }
            out.push('\n');
            out.push_str(&indent);
        }

        out.push_str(&format!("</{}>", node.tag));
    }
}

/// Expands common Emmet CSS abbreviations (e.g. `df`, `jcc`, `m10`, `p8-16`, `w100p`, `bgc`).
pub fn expand_emmet_css(abbr: &str) -> Option<String> {
    let trimmed = abbr.trim();
    if trimmed.is_empty() {
        return None;
    }

    let exact = match trimmed {
        "df" => Some("display: flex;"),
        "dg" => Some("display: grid;"),
        "db" => Some("display: block;"),
        "di" => Some("display: inline;"),
        "dib" => Some("display: inline-block;"),
        "dn" => Some("display: none;"),
        "jcc" => Some("justify-content: center;"),
        "jcsb" => Some("justify-content: space-between;"),
        "jcsa" => Some("justify-content: space-around;"),
        "jcfe" => Some("justify-content: flex-end;"),
        "jcfs" => Some("justify-content: flex-start;"),
        "aic" => Some("align-items: center;"),
        "aifs" => Some("align-items: flex-start;"),
        "aife" => Some("align-items: flex-end;"),
        "fdc" => Some("flex-direction: column;"),
        "fdr" => Some("flex-direction: row;"),
        "fww" => Some("flex-wrap: wrap;"),
        "posr" => Some("position: relative;"),
        "posa" => Some("position: absolute;"),
        "posf" => Some("position: fixed;"),
        "poss" => Some("position: sticky;"),
        "tac" => Some("text-align: center;"),
        "tal" => Some("text-align: left;"),
        "tar" => Some("text-align: right;"),
        "tdn" => Some("text-decoration: none;"),
        "oh" => Some("overflow: hidden;"),
        "oa" => Some("overflow: auto;"),
        "cp" => Some("cursor: pointer;"),
        "bgc" => Some("background-color: #fff;"),
        "bd" => Some("border: 1px solid #000;"),
        _ => None,
    };
    if let Some(res) = exact {
        return Some(res.to_string());
    }

    // Numeric shorthand patterns: m10, p8-16, w100p, h100vh, fz16, fw700, bdrs4, g12
    let numeric_prefixes: &[(&str, &str)] = &[
        ("bdrs", "border-radius"),
        ("mt", "margin-top"),
        ("mr", "margin-right"),
        ("mb", "margin-bottom"),
        ("ml", "margin-left"),
        ("pt", "padding-top"),
        ("pr", "padding-right"),
        ("pb", "padding-bottom"),
        ("pl", "padding-left"),
        ("fz", "font-size"),
        ("fw", "font-weight"),
        ("lh", "line-height"),
        ("z", "z-index"),
        ("m", "margin"),
        ("p", "padding"),
        ("w", "width"),
        ("h", "height"),
        ("g", "gap"),
    ];
    for &(prefix, prop) in numeric_prefixes {
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            if !rest.is_empty() && rest.chars().next().is_some_and(|c| c.is_ascii_digit()) {
                let unitless = matches!(prop, "font-weight" | "z-index");
                let values: Vec<String> = rest
                    .split('-')
                    .filter(|p| !p.is_empty())
                    .map(|part| format_css_emmet_unit(part, unitless))
                    .collect();
                if !values.is_empty() {
                    return Some(format!("{}: {};", prop, values.join(" ")));
                }
            }
        }
    }

    None
}

fn format_css_emmet_unit(part: &str, unitless: bool) -> String {
    if let Some(num) = part.strip_suffix('p') {
        return format!("{}%", num);
    }
    if part.ends_with("vh")
        || part.ends_with("vw")
        || part.ends_with("rem")
        || part.ends_with("em")
        || part.ends_with("px")
    {
        return part.to_string();
    }
    if unitless || part == "0" {
        part.to_string()
    } else {
        format!("{}px", part)
    }
}

// ============================================================================
// HTML Offline Provider
// ============================================================================

const HTML_TAGS: &[&str] = &[
    "div", "span", "p", "a", "img", "ul", "ol", "li", "nav", "header", "footer", "main",
    "section", "article", "aside", "h1", "h2", "h3", "h4", "h5", "h6", "button", "input", "form",
    "label", "textarea", "select", "option", "table", "thead", "tbody", "tr", "th", "td",
    "script", "style", "link", "meta", "canvas", "svg", "pre", "code",
];

/// Byte index in `before` (the line up to the cursor) where the HTML Emmet abbreviation typed
/// before the cursor starts: after the last whitespace and after any tag that ends there, so
/// `<p>ul>li*3` gives `ul>li*3` and `<li><a` gives `a` (right after a `<`).
pub fn emmet_html_abbreviation_start(before: &str) -> usize {
    let word_start = before
        .rfind(char::is_whitespace)
        .map_or(0, |i| i + before[i..].chars().next().map_or(1, char::len_utf8));
    let word = &before[word_start..];
    match word.rfind('<') {
        Some(lt) => match word[lt..].find('>') {
            Some(gt) => word_start + lt + gt + 1,
            None => word_start + lt + 1,
        },
        None => word_start,
    }
}

fn html_completions(text: &str, position: LspPosition) -> Vec<LspCompletionItem> {
    let mut items = Vec::new();
    let line = text.lines().nth(position.line as usize).unwrap_or("");
    let prefix_chars = (position.character as usize).min(line.len());
    let before = &line[..line.floor_char_boundary_compat(prefix_chars)];

    // The Emmet abbreviation (or tag name after `<`) typed right before the cursor.
    let token_start = emmet_html_abbreviation_start(before);
    let token = &before[token_start..];
    let lead = &before[..token_start];

    if lead.ends_with('<') {
        // `<di|`: tag names, completing the tag the `<` started (as VS Code's HTML support).
        for &tag in HTML_TAGS {
            let insert = if HTML_VOID_ELEMENTS.contains(&tag) {
                format!("{tag}>")
            } else {
                format!("{tag}>$0</{tag}>")
            };
            let mut item = LspCompletionItem::new(tag)
                .with_kind(CompletionItemKind::Property)
                .with_detail("HTML element")
                .with_insert_text(insert);
            item.insert_text_format = Some(InsertTextFormat::Snippet);
            items.push(item);
        }
        return items;
    }

    // Outside a tag, VS Code offers the Emmet expansion of the whole abbreviation, never tag
    // names matched against a fragment of it (`h3` for the `3` of `ul>li*3`).
    let inside_tag = matches!(
        (lead.rfind('<'), lead.rfind('>')),
        (Some(open), close) if close.is_none_or(|c| c < open)
    );
    if token.is_empty() || inside_tag {
        return items;
    }
    if let Some(expanded) = expand_emmet_html(token) {
        // The editor gives later lines of an inserted completion the line's indentation.
        let start = LspPosition::new(position.line, lead.encode_utf16().count() as u32);
        let end = LspPosition::new(position.line, before.encode_utf16().count() as u32);
        let mut emmet_item = LspCompletionItem::new(token)
            .with_kind(CompletionItemKind::Snippet)
            .with_detail("Emmet Abbreviation")
            .with_doc(format!("```html\n{}\n```", expanded))
            .with_insert_text(expanded.clone());
        emmet_item.filter_text = Some(token.to_string());
        emmet_item.sort_text = Some(format!("0_{}", token));
        emmet_item.text_edit = Some(LspTextEdit {
            range: LspRange::new(start, end),
            new_text: expanded,
        });
        items.push(emmet_item);
    }

    items
}

fn html_symbols(uri: &str, text: &str) -> Vec<SymbolInformation> {
    let mut syms = Vec::new();
    for (idx, line) in text.lines().enumerate() {
        let mut rest = line;
        let mut col = 0usize;
        while let Some(pos) = rest.find('<') {
            let after = &rest[pos + 1..];
            if !after.starts_with('/') && !after.starts_with('!') && !after.starts_with('?') {
                let tag: String = after
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == ':')
                    .collect();
                if !tag.is_empty() {
                    let c = (col + pos) as u32;
                    syms.push(SymbolInformation {
                        name: format!("<{}>", tag),
                        kind: SymbolKind::Property,
                        tags: None,
                        deprecated: None,
                        location: LspLocation {
                            uri: uri.to_string(),
                            range: LspRange::new(
                                LspPosition::new(idx as u32, c),
                                LspPosition::new(idx as u32, c + tag.len() as u32 + 1),
                            ),
                        },
                        container_name: None,
                    });
                }
            }
            col += pos + 1;
            rest = after;
        }
    }
    syms
}

fn html_diagnostics(text: &str) -> Vec<LspDiagnostic> {
    let mut stack: Vec<(String, u32, u32)> = Vec::new();
    let mut diags = Vec::new();

    for (line_idx, line) in text.lines().enumerate() {
        let bytes = line.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'<' {
                let Some(rel_end) = line[i..].find('>') else {
                    break;
                };
                let inside = line[i + 1..i + rel_end].trim();
                if inside.starts_with('!') || inside.starts_with('?') || inside.is_empty() {
                    i += rel_end + 1;
                    continue;
                }
                let self_closing = inside.ends_with('/');
                if let Some(close_rest) = inside.strip_prefix('/') {
                    let close_tag: String = close_rest
                        .trim()
                        .chars()
                        .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == ':')
                        .collect();
                    let lower = close_tag.to_ascii_lowercase();
                    if let Some((open_tag, _, _)) = stack.last() {
                        if open_tag == &lower {
                            stack.pop();
                        } else {
                            diags.push(LspDiagnostic {
                                range: LspRange::new(
                                    LspPosition::new(line_idx as u32, i as u32),
                                    LspPosition::new(line_idx as u32, (i + rel_end + 1) as u32),
                                ),
                                severity: Some(DiagnosticSeverity::Error),
                                message: format!(
                                    "Mismatched closing tag </{}> (expected </{}>)",
                                    close_tag, open_tag
                                ),
                                source: Some("rustcode-html".to_string()),
                                code: Some(DiagnosticCode::String("mismatched-tag".to_string())),
                            });
                        }
                    }
                } else if !self_closing {
                    let open_tag: String = inside
                        .chars()
                        .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == ':')
                        .collect();
                    let lower = open_tag.to_ascii_lowercase();
                    if !lower.is_empty() && !HTML_VOID_ELEMENTS.contains(&lower.as_str()) {
                        stack.push((lower, line_idx as u32, i as u32));
                    }
                }
                i += rel_end + 1;
            } else {
                i += 1;
            }
        }
    }

    for (tag, line, col) in stack {
        diags.push(LspDiagnostic {
            range: LspRange::new(
                LspPosition::new(line, col),
                LspPosition::new(line, col + tag.len() as u32 + 1),
            ),
            severity: Some(DiagnosticSeverity::Warning),
            message: format!("Unclosed HTML tag <{}>", tag),
            source: Some("rustcode-html".to_string()),
            code: Some(DiagnosticCode::String("unclosed-tag".to_string())),
        });
    }

    diags
}

fn html_folding_ranges(text: &str) -> Vec<FoldingRange> {
    let mut stack: Vec<(String, u32)> = Vec::new();
    let mut folds = Vec::new();
    for (line_idx, line) in text.lines().enumerate() {
        let mut i = 0;
        let bytes = line.as_bytes();
        while i < bytes.len() {
            if bytes[i] == b'<' {
                let Some(rel_end) = line[i..].find('>') else {
                    break;
                };
                let inside = line[i + 1..i + rel_end].trim();
                if let Some(close_rest) = inside.strip_prefix('/') {
                    let close_tag: String = close_rest
                        .trim()
                        .chars()
                        .take_while(|c| c.is_ascii_alphanumeric() || *c == '-')
                        .collect();
                    let lower = close_tag.to_ascii_lowercase();
                    if let Some(pos) = stack.iter().rposition(|(t, _)| t == &lower) {
                        let (_, start_line) = stack.remove(pos);
                        if (line_idx as u32) > start_line {
                            folds.push(FoldingRange {
                                start_line,
                                start_character: None,
                                end_line: line_idx as u32,
                                end_character: None,
                                kind: Some("region".to_string()),
                                collapsed_text: None,
                            });
                        }
                    }
                } else if !inside.starts_with('!')
                    && !inside.starts_with('?')
                    && !inside.ends_with('/')
                {
                    let open_tag: String = inside
                        .chars()
                        .take_while(|c| c.is_ascii_alphanumeric() || *c == '-')
                        .collect();
                    let lower = open_tag.to_ascii_lowercase();
                    if !lower.is_empty() && !HTML_VOID_ELEMENTS.contains(&lower.as_str()) {
                        stack.push((lower, line_idx as u32));
                    }
                }
                i += rel_end + 1;
            } else {
                i += 1;
            }
        }
    }
    folds
}

fn html_linked_editing_range(text: &str, position: LspPosition) -> Option<LinkedEditingRanges> {
    let line = text.lines().nth(position.line as usize)?;
    let col = position.character as usize;
    // Check if cursor sits inside `<tagName`
    let before = &line[..line.floor_char_boundary_compat(col.min(line.len()))];
    let open_lt = before.rfind('<')?;
    if before[open_lt + 1..].contains('>') || before[open_lt + 1..].starts_with('/') {
        return None;
    }
    let after_lt = &line[open_lt + 1..];
    let tag: String = after_lt
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == ':')
        .collect();
    if tag.is_empty() {
        return None;
    }
    let open_start = open_lt + 1;
    let open_end = open_start + tag.len();
    if col < open_start || col > open_end {
        return None;
    }

    // Find matching closing tag `</tag>`
    let close_needle = format!("</{}>", tag);
    for (li, l) in text.lines().enumerate().skip(position.line as usize) {
        let search_from = if li == position.line as usize {
            open_end
        } else {
            0
        };
        if let Some(rel) = l[search_from..].find(&close_needle) {
            let c_start = search_from + rel + 2;
            let c_end = c_start + tag.len();
            return Some(LinkedEditingRanges {
                ranges: vec![
                    LspRange::new(
                        LspPosition::new(position.line, open_start as u32),
                        LspPosition::new(position.line, open_end as u32),
                    ),
                    LspRange::new(
                        LspPosition::new(li as u32, c_start as u32),
                        LspPosition::new(li as u32, c_end as u32),
                    ),
                ],
                word_pattern: Some("[a-zA-Z0-9:-]+".to_string()),
            });
        }
    }
    None
}

// ============================================================================
// CSS / SCSS / Less Offline Provider + Colors
// ============================================================================

const CSS_PROPERTIES: &[&str] = &[
    "display",
    "position",
    "flex",
    "flex-direction",
    "justify-content",
    "align-items",
    "gap",
    "grid-template-columns",
    "width",
    "height",
    "margin",
    "padding",
    "color",
    "background-color",
    "border",
    "border-radius",
    "font-family",
    "font-size",
    "font-weight",
    "line-height",
    "text-align",
    "opacity",
    "overflow",
    "z-index",
    "box-shadow",
    "transition",
    "transform",
    "cursor",
    "align-content",
    "align-self",
    "animation",
    "background",
    "bottom",
    "box-sizing",
    "clear",
    "content",
    "flex-wrap",
    "float",
    "font-style",
    "grid-template-rows",
    "left",
    "letter-spacing",
    "list-style-type",
    "max-height",
    "max-width",
    "min-height",
    "min-width",
    "object-fit",
    "outline",
    "overflow-x",
    "overflow-y",
    "pointer-events",
    "right",
    "text-decoration",
    "text-transform",
    "top",
    "user-select",
    "vertical-align",
    "visibility",
    "white-space",
    "word-break",
];

/// Values VS Code's CSS support lists for common properties (keywords only; every property
/// also takes the CSS-wide keywords).
const CSS_PROPERTY_VALUES: &[(&str, &[&str])] = &[
    (
        "display",
        &[
            "block",
            "contents",
            "flex",
            "flow",
            "flow-root",
            "grid",
            "inline",
            "inline-block",
            "inline-flex",
            "inline-grid",
            "inline-table",
            "list-item",
            "none",
            "run-in",
            "table",
            "table-caption",
            "table-cell",
            "table-column",
            "table-column-group",
            "table-footer-group",
            "table-header-group",
            "table-row",
            "table-row-group",
        ],
    ),
    (
        "position",
        &["absolute", "fixed", "relative", "static", "sticky"],
    ),
    (
        "float",
        &["inline-end", "inline-start", "left", "none", "right"],
    ),
    ("clear", &["both", "left", "none", "right"]),
    ("visibility", &["collapse", "hidden", "visible"]),
    ("overflow", &["auto", "clip", "hidden", "scroll", "visible"]),
    (
        "overflow-x",
        &["auto", "clip", "hidden", "scroll", "visible"],
    ),
    (
        "overflow-y",
        &["auto", "clip", "hidden", "scroll", "visible"],
    ),
    ("box-sizing", &["border-box", "content-box"]),
    (
        "flex-direction",
        &["column", "column-reverse", "row", "row-reverse"],
    ),
    ("flex-wrap", &["nowrap", "wrap", "wrap-reverse"]),
    (
        "justify-content",
        &[
            "center",
            "end",
            "flex-end",
            "flex-start",
            "left",
            "normal",
            "right",
            "space-around",
            "space-between",
            "space-evenly",
            "start",
            "stretch",
        ],
    ),
    (
        "align-items",
        &[
            "baseline",
            "center",
            "end",
            "flex-end",
            "flex-start",
            "normal",
            "start",
            "stretch",
        ],
    ),
    (
        "align-content",
        &[
            "baseline",
            "center",
            "end",
            "flex-end",
            "flex-start",
            "normal",
            "space-around",
            "space-between",
            "space-evenly",
            "start",
            "stretch",
        ],
    ),
    (
        "align-self",
        &[
            "auto",
            "baseline",
            "center",
            "end",
            "flex-end",
            "flex-start",
            "normal",
            "start",
            "stretch",
        ],
    ),
    (
        "text-align",
        &[
            "center",
            "end",
            "justify",
            "left",
            "match-parent",
            "right",
            "start",
        ],
    ),
    (
        "text-decoration",
        &[
            "dashed",
            "dotted",
            "double",
            "line-through",
            "none",
            "overline",
            "solid",
            "underline",
            "wavy",
        ],
    ),
    (
        "text-transform",
        &["capitalize", "full-width", "lowercase", "none", "uppercase"],
    ),
    (
        "font-weight",
        &[
            "100", "200", "300", "400", "500", "600", "700", "800", "900", "bold", "bolder",
            "lighter", "normal",
        ],
    ),
    ("font-style", &["italic", "normal", "oblique"]),
    (
        "font-family",
        &[
            "cursive",
            "fantasy",
            "monospace",
            "sans-serif",
            "serif",
            "system-ui",
        ],
    ),
    (
        "white-space",
        &[
            "break-spaces",
            "normal",
            "nowrap",
            "pre",
            "pre-line",
            "pre-wrap",
        ],
    ),
    (
        "word-break",
        &["break-all", "break-word", "keep-all", "normal"],
    ),
    (
        "vertical-align",
        &[
            "baseline",
            "bottom",
            "middle",
            "sub",
            "super",
            "text-bottom",
            "text-top",
            "top",
        ],
    ),
    (
        "cursor",
        &[
            "auto",
            "crosshair",
            "default",
            "grab",
            "grabbing",
            "help",
            "move",
            "not-allowed",
            "pointer",
            "progress",
            "text",
            "wait",
            "zoom-in",
            "zoom-out",
        ],
    ),
    ("pointer-events", &["all", "auto", "none"]),
    ("user-select", &["all", "auto", "none", "text"]),
    (
        "object-fit",
        &["contain", "cover", "fill", "none", "scale-down"],
    ),
    (
        "list-style-type",
        &[
            "circle",
            "decimal",
            "disc",
            "lower-alpha",
            "lower-roman",
            "none",
            "square",
            "upper-alpha",
            "upper-roman",
        ],
    ),
    (
        "border",
        &[
            "dashed", "dotted", "double", "groove", "hidden", "inset", "none", "outset", "ridge",
            "solid",
        ],
    ),
    (
        "outline",
        &[
            "auto", "dashed", "dotted", "double", "groove", "inset", "none", "outset", "ridge",
            "solid",
        ],
    ),
    (
        "width",
        &["auto", "fit-content", "max-content", "min-content"],
    ),
    (
        "height",
        &["auto", "fit-content", "max-content", "min-content"],
    ),
    (
        "min-width",
        &["auto", "fit-content", "max-content", "min-content"],
    ),
    (
        "min-height",
        &["auto", "fit-content", "max-content", "min-content"],
    ),
    (
        "max-width",
        &["fit-content", "max-content", "min-content", "none"],
    ),
    (
        "max-height",
        &["fit-content", "max-content", "min-content", "none"],
    ),
    ("margin", &["auto"]),
    ("color", &["currentcolor", "transparent"]),
    ("background-color", &["currentcolor", "transparent"]),
    ("background", &["none", "transparent"]),
    ("z-index", &["auto"]),
    ("box-shadow", &["inset", "none"]),
    ("transform", &["none"]),
    (
        "transition",
        &[
            "all",
            "ease",
            "ease-in",
            "ease-in-out",
            "ease-out",
            "linear",
            "none",
        ],
    ),
    (
        "content",
        &[
            "close-quote",
            "no-close-quote",
            "no-open-quote",
            "none",
            "normal",
            "open-quote",
        ],
    ),
    ("gap", &["normal"]),
    ("line-height", &["normal"]),
    ("letter-spacing", &["normal"]),
];

/// CSS-wide keywords every property takes.
const CSS_WIDE_KEYWORDS: &[&str] = &["inherit", "initial", "revert", "revert-layer", "unset"];

/// Brace depth at the end of `text`, ignoring braces in comments and strings: above zero
/// means inside a declaration block.
fn css_brace_depth(text: &str) -> usize {
    let mut depth = 0usize;
    let mut chars = text.chars().peekable();
    let mut in_str: Option<char> = None;
    while let Some(c) = chars.next() {
        if let Some(q) = in_str {
            if c == '\\' {
                chars.next();
            } else if c == q {
                in_str = None;
            }
            continue;
        }
        match c {
            '"' | '\'' => in_str = Some(c),
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                let mut prev = ' ';
                for c in chars.by_ref() {
                    if prev == '*' && c == '/' {
                        break;
                    }
                    prev = c;
                }
            }
            '{' => depth += 1,
            '}' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    depth
}

fn css_completions(text: &str, position: LspPosition) -> Vec<LspCompletionItem> {
    let mut items = Vec::new();
    let line = text.lines().nth(position.line as usize).unwrap_or("");
    let prefix_chars = (position.character as usize).min(line.len());
    let cut = line.floor_char_boundary_compat(prefix_chars);
    let before = &line[..cut];
    let after = &line[cut..];
    let token = before
        .rsplit(|c: char| c.is_whitespace() || matches!(c, '{' | ';'))
        .next()
        .unwrap_or("");

    // `display: |` or `display: fl|` inside a rule: the property's values, as VS Code lists them.
    let text_before: String = text
        .lines()
        .take(position.line as usize)
        .chain(std::iter::once(before))
        .collect::<Vec<_>>()
        .join("\n");
    let declaration = before.rsplit(['{', ';']).next().unwrap_or(before);
    if let Some((property, _value)) = declaration.split_once(':') {
        let property = property.trim().to_ascii_lowercase();
        let is_property_name = !property.is_empty()
            && property
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-');
        if is_property_name && css_brace_depth(&text_before) > 0 {
            let values = CSS_PROPERTY_VALUES
                .iter()
                .find(|(p, _)| *p == property)
                .map_or(&[][..], |(_, values)| *values);
            for &value in values.iter().chain(CSS_WIDE_KEYWORDS) {
                items.push(
                    LspCompletionItem::new(value)
                        .with_kind(CompletionItemKind::Value)
                        .with_detail(format!("{property} value")),
                );
            }
            return items;
        }
    }

    if let Some(expanded) = expand_emmet_css(token) {
        let mut emmet_item = LspCompletionItem::new(token)
            .with_kind(CompletionItemKind::Snippet)
            .with_detail("Emmet CSS")
            .with_doc(expanded.clone())
            .with_insert_text(expanded);
        emmet_item.sort_text = Some(format!("0_{}", token));
        items.push(emmet_item);
    }

    // Like VS Code, choosing a property writes `name: |;` and opens its values at once; when a
    // `:` already follows, only the name is replaced.
    let has_colon = after.trim_start().starts_with(':');
    let has_semicolon = after.trim_start().starts_with(';');
    for &prop in CSS_PROPERTIES {
        let mut item = LspCompletionItem::new(prop)
            .with_kind(CompletionItemKind::Property)
            .with_detail("CSS property");
        if has_colon {
            item.insert_text = Some(prop.to_string());
        } else {
            let semicolon = if has_semicolon { "" } else { ";" };
            item.insert_text = Some(format!("{prop}: $0{semicolon}"));
            item.insert_text_format = Some(InsertTextFormat::Snippet);
            item.command = Some(LspCommand {
                title: "Suggest".to_string(),
                command: "editor.action.triggerSuggest".to_string(),
                arguments: None,
            });
        }
        items.push(item);
    }
    items
}

fn css_symbols(uri: &str, text: &str) -> Vec<SymbolInformation> {
    let mut syms = Vec::new();
    for (idx, line) in text.lines().enumerate() {
        let trimmed = line.trim();
        if let Some(sel) = trimmed.strip_suffix('{') {
            let name = sel.trim();
            if !name.is_empty() {
                let kind = if name.starts_with('@') {
                    SymbolKind::Namespace
                } else {
                    SymbolKind::Class
                };
                syms.push(SymbolInformation {
                    name: name.to_string(),
                    kind,
                    tags: None,
                    deprecated: None,
                    location: LspLocation {
                        uri: uri.to_string(),
                        range: LspRange::new(
                            LspPosition::new(idx as u32, 0),
                            LspPosition::new(idx as u32, line.len() as u32),
                        ),
                    },
                    container_name: None,
                });
            }
        }
    }
    syms
}

fn css_diagnostics(text: &str) -> Vec<LspDiagnostic> {
    balance_brace_diagnostics(text, "rustcode-css")
}

/// Extracts `#hex` and `rgb()`/`rgba()` colors from CSS/HTML text. Ranges use UTF-16
/// columns, as LSP positions do. A `#` must follow a property value or attribute
/// (`:`, `=` or `(` earlier on the line), so id selectors such as `#add` are not colours.
pub fn css_extract_colors(text: &str) -> Vec<ColorInformation> {
    let mut colors = Vec::new();
    for (line_idx, line) in text.lines().enumerate() {
        let bytes = line.as_bytes();
        let utf16_col = |byte: usize| line[..byte].encode_utf16().count() as u32;
        let mut push = |start: usize, end: usize, color: LspColor| {
            colors.push(ColorInformation {
                range: LspRange::new(
                    LspPosition::new(line_idx as u32, utf16_col(start)),
                    LspPosition::new(line_idx as u32, utf16_col(end)),
                ),
                color,
            });
        };
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'#' {
                let start = i;
                i += 1;
                while i < bytes.len() && bytes[i].is_ascii_hexdigit() {
                    i += 1;
                }
                let ends_word = i >= bytes.len()
                    || !(bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'-' | b'_'));
                let in_value = line[..start].contains([':', '=', '(']);
                if ends_word && in_value {
                    if let Some(color) = parse_hex_color(&line[start + 1..i]) {
                        push(start, i, color);
                    }
                }
            } else if bytes[i..].starts_with(b"rgb(") || bytes[i..].starts_with(b"rgba(") {
                let start = i;
                if let Some(rel_close) = line[i..].find(')') {
                    let end = i + rel_close + 1;
                    if let Some(color) = parse_rgb_color(&line[start..end]) {
                        push(start, end, color);
                    }
                    i = end;
                } else {
                    i += 1;
                }
            } else {
                i += 1;
            }
        }
    }
    colors
}

fn parse_hex_color(hex: &str) -> Option<LspColor> {
    match hex.len() {
        3 => {
            let r = u8::from_str_radix(&hex[0..1], 16).ok()? * 17;
            let g = u8::from_str_radix(&hex[1..2], 16).ok()? * 17;
            let b = u8::from_str_radix(&hex[2..3], 16).ok()? * 17;
            Some(LspColor {
                red: r as f64 / 255.0,
                green: g as f64 / 255.0,
                blue: b as f64 / 255.0,
                alpha: 1.0,
            })
        }
        6 => {
            let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
            let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
            let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
            Some(LspColor {
                red: r as f64 / 255.0,
                green: g as f64 / 255.0,
                blue: b as f64 / 255.0,
                alpha: 1.0,
            })
        }
        8 => {
            let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
            let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
            let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
            let a = u8::from_str_radix(&hex[6..8], 16).ok()?;
            Some(LspColor {
                red: r as f64 / 255.0,
                green: g as f64 / 255.0,
                blue: b as f64 / 255.0,
                alpha: a as f64 / 255.0,
            })
        }
        _ => None,
    }
}

fn parse_rgb_color(expr: &str) -> Option<LspColor> {
    let inner = expr
        .strip_prefix("rgba(")
        .or_else(|| expr.strip_prefix("rgb("))?
        .strip_suffix(')')?;
    let parts: Vec<&str> = inner.split(',').map(str::trim).collect();
    if parts.len() < 3 || parts.len() > 4 {
        return None;
    }
    let r = parts[0].parse::<f64>().ok()?.clamp(0.0, 255.0) / 255.0;
    let g = parts[1].parse::<f64>().ok()?.clamp(0.0, 255.0) / 255.0;
    let b = parts[2].parse::<f64>().ok()?.clamp(0.0, 255.0) / 255.0;
    let a = if parts.len() == 4 {
        parts[3].parse::<f64>().ok()?.clamp(0.0, 1.0)
    } else {
        1.0
    };
    Some(LspColor {
        red: r,
        green: g,
        blue: b,
        alpha: a,
    })
}

pub fn css_color_presentations(color: LspColor, range: LspRange) -> Vec<ColorPresentation> {
    let r = (color.red.clamp(0.0, 1.0) * 255.0).round() as u8;
    let g = (color.green.clamp(0.0, 1.0) * 255.0).round() as u8;
    let b = (color.blue.clamp(0.0, 1.0) * 255.0).round() as u8;
    let a = (color.alpha.clamp(0.0, 1.0) * 255.0).round() as u8;

    let hex = if a == 255 {
        format!("#{:02x}{:02x}{:02x}", r, g, b)
    } else {
        format!("#{:02x}{:02x}{:02x}{:02x}", r, g, b, a)
    };
    let rgb = if a == 255 {
        format!("rgb({}, {}, {})", r, g, b)
    } else {
        format!("rgba({}, {}, {}, {:.2})", r, g, b, color.alpha.clamp(0.0, 1.0))
    };

    vec![
        ColorPresentation {
            label: hex.clone(),
            text_edit: Some(LspTextEdit::new(range, hex)),
            additional_text_edits: None,
        },
        ColorPresentation {
            label: rgb.clone(),
            text_edit: Some(LspTextEdit::new(range, rgb)),
            additional_text_edits: None,
        },
    ]
}

// ============================================================================
// Markdown Offline Provider (Outline, Links, Folding, Hover)
// ============================================================================

fn markdown_headings(text: &str) -> Vec<(usize, u32, String)> {
    let mut headings = Vec::new();
    let mut in_fence = false;
    for (idx, line) in text.lines().enumerate() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
        if (1..=6).contains(&hashes) && trimmed.as_bytes().get(hashes) == Some(&b' ') {
            let title = trimmed[hashes + 1..].trim().trim_end_matches('#').trim();
            if !title.is_empty() {
                headings.push((hashes, idx as u32, title.to_string()));
            }
        }
    }
    headings
}

fn markdown_symbols(uri: &str, text: &str) -> Vec<SymbolInformation> {
    let total_lines = text.lines().count() as u32;
    let headings = markdown_headings(text);
    headings
        .iter()
        .enumerate()
        .map(|(i, &(level, line, ref title))| {
            let end_line = headings
                .iter()
                .skip(i + 1)
                .find(|&&(next_lvl, _, _)| next_lvl <= level)
                .map(|&(_, next_line, _)| next_line.saturating_sub(1))
                .unwrap_or_else(|| total_lines.saturating_sub(1));
            SymbolInformation {
                name: format!("{} {}", "#".repeat(level), title),
                kind: SymbolKind::String,
                tags: None,
                deprecated: None,
                location: LspLocation {
                    uri: uri.to_string(),
                    range: LspRange::new(
                        LspPosition::new(line, 0),
                        LspPosition::new(end_line.max(line), 0),
                    ),
                },
                container_name: None,
            }
        })
        .collect()
}

fn markdown_folding_ranges(text: &str) -> Vec<FoldingRange> {
    let mut folds = Vec::new();
    let lines: Vec<&str> = text.lines().collect();
    let total = lines.len() as u32;

    // 1. Heading sections
    let headings = markdown_headings(text);
    for (i, &(level, start_line, _)) in headings.iter().enumerate() {
        let end_line = headings
            .iter()
            .skip(i + 1)
            .find(|&&(next_lvl, _, _)| next_lvl <= level)
            .map(|&(_, next_line, _)| next_line.saturating_sub(1))
            .unwrap_or_else(|| total.saturating_sub(1));
        if end_line > start_line {
            folds.push(FoldingRange {
                start_line,
                start_character: None,
                end_line,
                end_character: None,
                kind: Some("region".to_string()),
                collapsed_text: None,
            });
        }
    }

    // 2. Fenced code blocks
    let mut fence_start: Option<u32> = None;
    for (idx, line) in lines.iter().enumerate() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            if let Some(start) = fence_start.take() {
                if (idx as u32) > start {
                    folds.push(FoldingRange {
                        start_line: start,
                        start_character: None,
                        end_line: idx as u32,
                        end_character: None,
                        kind: Some("region".to_string()),
                        collapsed_text: None,
                    });
                }
            } else {
                fence_start = Some(idx as u32);
            }
        }
    }

    folds
}

fn markdown_links(text: &str) -> Vec<DocumentLink> {
    let mut links = Vec::new();
    let mut in_fence = false;
    for (line_idx, line) in text.lines().enumerate() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }

        // Inline markdown links: [label](target)
        let mut cursor = 0usize;
        while let Some(rel_open) = line[cursor..].find('[') {
            let open = cursor + rel_open;
            if let Some(rel_mid) = line[open..].find("](") {
                let url_start = open + rel_mid + 2;
                if let Some(rel_close) = line[url_start..].find(')') {
                    let url_end = url_start + rel_close;
                    let target = line[url_start..url_end].trim();
                    if !target.is_empty() {
                        links.push(DocumentLink {
                            range: LspRange::new(
                                LspPosition::new(line_idx as u32, url_start as u32),
                                LspPosition::new(line_idx as u32, url_end as u32),
                            ),
                            target: Some(target.to_string()),
                            tooltip: Some(format!("Follow link: {}", target)),
                            data: None,
                        });
                    }
                    cursor = url_end + 1;
                    continue;
                }
            }
            cursor = open + 1;
        }

        // Autolinks: <https://...>
        let mut a_cur = 0usize;
        while let Some(rel) = line[a_cur..].find("<http") {
            let start = a_cur + rel + 1;
            if let Some(rel_end) = line[start..].find('>') {
                let end = start + rel_end;
                let url = &line[start..end];
                links.push(DocumentLink {
                    range: LspRange::new(
                        LspPosition::new(line_idx as u32, start as u32),
                        LspPosition::new(line_idx as u32, end as u32),
                    ),
                    target: Some(url.to_string()),
                    tooltip: Some(format!("Open {}", url)),
                    data: None,
                });
                a_cur = end + 1;
            } else {
                break;
            }
        }
    }
    links
}

fn markdown_completions(text: &str, _position: LspPosition) -> Vec<LspCompletionItem> {
    markdown_headings(text)
        .into_iter()
        .map(|(_, _, title)| {
            let slug = title
                .to_ascii_lowercase()
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
                .collect::<String>();
            LspCompletionItem::new(format!("#{}", slug))
                .with_kind(CompletionItemKind::Reference)
                .with_detail(format!("Heading: {}", title))
        })
        .collect()
}

fn markdown_hover(text: &str, position: LspPosition) -> Option<Hover> {
    let links = markdown_links(text);
    for link in links {
        if link.range.start.line == position.line
            && position.character >= link.range.start.character
            && position.character <= link.range.end.character
        {
            if let Some(target) = link.target {
                return Some(Hover {
                    contents: MarkupContent::markdown(format!("Link target: `{}`", target)),
                    range: Some(link.range),
                });
            }
        }
    }
    None
}

// ============================================================================
// JavaScript / TypeScript Offline Provider (Symbols, Diagnostics, Completions)
// ============================================================================

fn js_ts_symbols(uri: &str, text: &str) -> Vec<SymbolInformation> {
    let mut syms = Vec::new();
    for (idx, line) in text.lines().enumerate() {
        let trimmed = line.trim();
        let stripped = trimmed
            .strip_prefix("export default ")
            .or_else(|| trimmed.strip_prefix("export "))
            .unwrap_or(trimmed);
        let stripped = stripped
            .strip_prefix("declare ")
            .or_else(|| stripped.strip_prefix("abstract "))
            .unwrap_or(stripped);
        let stripped = stripped.strip_prefix("async ").unwrap_or(stripped);

        let extracted = if let Some(rest) = stripped.strip_prefix("function ") {
            extract_ident(rest).map(|n| (n, SymbolKind::Function))
        } else if let Some(rest) = stripped.strip_prefix("class ") {
            extract_ident(rest).map(|n| (n, SymbolKind::Class))
        } else if let Some(rest) = stripped.strip_prefix("interface ") {
            extract_ident(rest).map(|n| (n, SymbolKind::Interface))
        } else if let Some(rest) = stripped.strip_prefix("type ") {
            extract_ident(rest).map(|n| (n, SymbolKind::TypeParameter))
        } else if let Some(rest) = stripped.strip_prefix("enum ") {
            extract_ident(rest).map(|n| (n, SymbolKind::Enum))
        } else if let Some(rest) = stripped
            .strip_prefix("const ")
            .or_else(|| stripped.strip_prefix("let "))
            .or_else(|| stripped.strip_prefix("var "))
        {
            extract_ident(rest).map(|n| {
                let kind = if stripped.contains("=>") || stripped.contains("function(") {
                    SymbolKind::Function
                } else if stripped.starts_with("const ") {
                    SymbolKind::Constant
                } else {
                    SymbolKind::Variable
                };
                (n, kind)
            })
        } else {
            None
        };

        if let Some((name, kind)) = extracted {
            let col = line.find(&name).unwrap_or(0) as u32;
            syms.push(SymbolInformation {
                name: name.clone(),
                kind,
                tags: None,
                deprecated: None,
                location: LspLocation {
                    uri: uri.to_string(),
                    range: LspRange::new(
                        LspPosition::new(idx as u32, col),
                        LspPosition::new(idx as u32, col + name.len() as u32),
                    ),
                },
                container_name: None,
            });
        }
    }
    syms
}

fn extract_ident(rest: &str) -> Option<String> {
    let trimmed = rest.trim_start();
    let ident: String = trimmed
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '$')
        .collect();
    if ident.is_empty() {
        None
    } else {
        Some(ident)
    }
}

fn js_ts_diagnostics(text: &str) -> Vec<LspDiagnostic> {
    let mut diags = balance_brace_diagnostics(text, "rustcode-ts");

    // Check duplicate top-level const/let declarations
    let mut top_decls: HashSet<String> = HashSet::new();
    let mut brace_depth = 0usize;
    for (idx, line) in text.lines().enumerate() {
        let trimmed = line.trim();
        if brace_depth == 0 {
            let stripped = trimmed.strip_prefix("export ").unwrap_or(trimmed);
            if let Some(rest) = stripped
                .strip_prefix("const ")
                .or_else(|| stripped.strip_prefix("let "))
            {
                if let Some(ident) = extract_ident(rest) {
                    if !top_decls.insert(ident.clone()) {
                        let col = line.find(&ident).unwrap_or(0) as u32;
                        diags.push(LspDiagnostic {
                            range: LspRange::new(
                                LspPosition::new(idx as u32, col),
                                LspPosition::new(idx as u32, col + ident.len() as u32),
                            ),
                            severity: Some(DiagnosticSeverity::Error),
                            message: format!("Cannot redeclare block-scoped variable '{}'", ident),
                            source: Some("rustcode-ts".to_string()),
                            code: Some(DiagnosticCode::String("TS2451".to_string())),
                        });
                    }
                }
            }
        }
        for ch in trimmed.chars() {
            if ch == '{' {
                brace_depth += 1;
            } else if ch == '}' {
                brace_depth = brace_depth.saturating_sub(1);
            }
        }
    }

    diags
}

/// Members offered after `name.` for a few standard globals.
const JS_GLOBAL_MEMBERS: &[(&str, &[&str])] = &[
    ("console", &["log", "info", "warn", "error", "debug", "table", "time", "timeEnd", "trace", "assert", "group", "groupEnd", "dir", "count", "clear"]),
    ("Math", &["abs", "ceil", "floor", "round", "trunc", "sign", "max", "min", "pow", "sqrt", "cbrt", "random", "sin", "cos", "tan", "atan2", "log", "log2", "log10", "exp", "hypot", "PI", "E"]),
    ("JSON", &["parse", "stringify"]),
    ("Object", &["keys", "values", "entries", "assign", "freeze", "fromEntries", "create", "defineProperty", "getPrototypeOf", "hasOwn", "is"]),
    ("Array", &["from", "isArray", "of"]),
    ("Promise", &["all", "allSettled", "any", "race", "resolve", "reject"]),
    ("Number", &["isFinite", "isInteger", "isNaN", "parseFloat", "parseInt", "MAX_SAFE_INTEGER", "MIN_SAFE_INTEGER", "EPSILON"]),
    ("String", &["fromCharCode", "fromCodePoint", "raw"]),
    ("document", &["getElementById", "querySelector", "querySelectorAll", "createElement", "addEventListener", "body", "head", "title"]),
    ("window", &["addEventListener", "setTimeout", "setInterval", "clearTimeout", "clearInterval", "location", "localStorage", "fetch", "innerWidth", "innerHeight"]),
];

/// Members of every array value (`Array.prototype`), as TypeScript lists them.
const JS_ARRAY_MEMBERS: &[&str] = &[
    "at",
    "concat",
    "copyWithin",
    "entries",
    "every",
    "fill",
    "filter",
    "find",
    "findIndex",
    "findLast",
    "findLastIndex",
    "flat",
    "flatMap",
    "forEach",
    "includes",
    "indexOf",
    "join",
    "keys",
    "lastIndexOf",
    "length",
    "map",
    "pop",
    "push",
    "reduce",
    "reduceRight",
    "reverse",
    "shift",
    "slice",
    "some",
    "sort",
    "splice",
    "toLocaleString",
    "toString",
    "unshift",
    "values",
];

/// Members of every string value (`String.prototype`), as TypeScript lists them.
const JS_STRING_MEMBERS: &[&str] = &[
    "at",
    "charAt",
    "charCodeAt",
    "codePointAt",
    "concat",
    "endsWith",
    "includes",
    "indexOf",
    "lastIndexOf",
    "length",
    "localeCompare",
    "match",
    "matchAll",
    "normalize",
    "padEnd",
    "padStart",
    "repeat",
    "replace",
    "replaceAll",
    "search",
    "slice",
    "split",
    "startsWith",
    "substring",
    "toLocaleLowerCase",
    "toLocaleUpperCase",
    "toLowerCase",
    "toString",
    "toUpperCase",
    "trim",
    "trimEnd",
    "trimStart",
    "valueOf",
];

/// What stands before the `.` of a member access being completed.
#[derive(Debug, PartialEq)]
enum JsReceiver<'a> {
    /// A plain identifier: `obj.`
    Name(&'a str),
    /// An array literal: `[1, 2].`
    ArrayLiteral,
    /// A string or template literal: `"a".`
    StringLiteral,
    /// Anything not resolved here (`a.b.`, `f().`, `1.`).
    Unknown,
}

/// The type of a value, read from how it is written.
#[derive(Debug, PartialEq)]
enum JsValueShape {
    /// An object literal, with its top-level keys in source order.
    Object(Vec<String>),
    Array,
    String,
}

fn is_js_ident_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '$'
}

/// The receiver of the member access the cursor is completing (`obj.` or `obj.pa`), or `None`
/// when the cursor isn't after a `.`.
fn js_member_receiver(line_before: &str) -> Option<JsReceiver<'_>> {
    let trimmed = line_before.trim_end_matches(is_js_ident_char);
    let before_dot = trimmed.strip_suffix('.')?;
    let before_dot_trim = before_dot.trim_end();
    match before_dot_trim.chars().last() {
        Some(']') => {
            // `[...]` is an array literal unless it indexes something (`a[0].`, `f()[0].`).
            let open = matching_open_bracket(before_dot_trim)?;
            let lead = before_dot_trim[..open].trim_end();
            let indexes = lead.chars().last().is_some_and(|c| {
                is_js_ident_char(c) || matches!(c, ')' | ']' | '}' | '"' | '\'' | '`')
            });
            let keyword_before = lead
                .rsplit(|c: char| !is_js_ident_char(c))
                .next()
                .is_some_and(|w| {
                    matches!(
                        w,
                        "return" | "typeof" | "in" | "of" | "case" | "yield" | "await"
                    )
                });
            return Some(if indexes && !keyword_before {
                JsReceiver::Unknown
            } else {
                JsReceiver::ArrayLiteral
            });
        }
        Some('"' | '\'' | '`') => return Some(JsReceiver::StringLiteral),
        _ => {}
    }
    let start = before_dot
        .rfind(|c: char| !is_js_ident_char(c))
        .map_or(0, |i| i + 1);
    let name = &before_dot[start..];
    // `a.b.`, calls like `f().` and numbers like `1.` aren't resolved here.
    if name.is_empty()
        || before_dot[..start].ends_with('.')
        || name.chars().next().is_some_and(|c| c.is_ascii_digit())
    {
        return Some(JsReceiver::Unknown);
    }
    Some(JsReceiver::Name(name))
}

/// Byte index of the `[` that the `]` ending `s` closes, skipping nested brackets and strings.
fn matching_open_bracket(s: &str) -> Option<usize> {
    let mut depth = 0usize;
    let mut in_str: Option<char> = None;
    let chars: Vec<(usize, char)> = s.char_indices().collect();
    let mut i = chars.len();
    while i > 0 {
        i -= 1;
        let (at, c) = chars[i];
        if let Some(q) = in_str {
            let escaped = i > 0 && chars[i - 1].1 == '\\';
            if c == q && !escaped {
                in_str = None;
            }
            continue;
        }
        match c {
            '"' | '\'' | '`' => in_str = Some(c),
            ']' | ')' | '}' => depth += 1,
            '[' | '(' | '{' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return (c == '[').then_some(at);
                }
            }
            _ => {}
        }
    }
    None
}

/// The shape of the value that `init` (the text after `=`) starts with: only the outer value
/// counts, so `{ three: [1, 2] }` is an object and `[{ a: 1 }]` is an array.
fn js_value_shape(init: &str) -> Option<JsValueShape> {
    let init = init.trim_start();
    match init.chars().next()? {
        '{' => {
            let keys = js_object_literal_body_keys(&init[1..]);
            Some(JsValueShape::Object(keys))
        }
        '[' => Some(JsValueShape::Array),
        '"' | '\'' | '`' => Some(JsValueShape::String),
        _ => None,
    }
}

/// Top-level keys of an object literal, given the text after its `{`, in source order.
fn js_object_literal_body_keys(body: &str) -> Vec<String> {
    let mut keys = Vec::new();
    let mut depth = 1usize;
    let mut token = String::new();
    let mut in_str: Option<char> = None;
    let mut escaped = false;
    let mut in_value = false;
    let push_key = |keys: &mut Vec<String>, key: &str| {
        let key = key.trim();
        if !key.is_empty() && !keys.iter().any(|k| k == key) {
            keys.push(key.to_string());
        }
    };
    for c in body.chars() {
        if let Some(q) = in_str {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
                continue;
            } else if c == q {
                in_str = None;
                continue;
            }
            if depth == 1 && !in_value {
                token.push(c);
            }
            continue;
        }
        match c {
            '"' | '\'' | '`' => in_str = Some(c),
            '{' | '[' | '(' => depth += 1,
            '}' | ']' | ')' => {
                depth -= 1;
                if depth == 0 {
                    break;
                }
            }
            ':' if depth == 1 && !in_value => {
                push_key(&mut keys, &token);
                token.clear();
                in_value = true;
            }
            ',' if depth == 1 => {
                // Shorthand `{ a, b }`.
                let was_value = std::mem::take(&mut in_value);
                let key = token.trim();
                if !was_value && key.chars().all(is_js_ident_char) {
                    push_key(&mut keys, key);
                }
                token.clear();
            }
            _ if depth == 1 && !in_value => token.push(c),
            _ => {}
        }
    }
    // A last shorthand entry without a trailing comma: `{ a, b }`.
    let key = token.trim();
    if !in_value && !key.is_empty() && key.chars().all(is_js_ident_char) {
        push_key(&mut keys, key);
    }
    keys
}

/// The shape of the value bound by `const|let|var name = ...` in `text` (the last such
/// declaration wins, as the nearest one before the cursor usually does).
fn js_declared_value_shape(text: &str, name: &str) -> Option<JsValueShape> {
    let mut found = None;
    for kw in ["const", "let", "var"] {
        let mut from = 0;
        while let Some(rel) = text[from..].find(kw) {
            let kw_at = from + rel;
            from = kw_at + kw.len();
            let starts_word = text[..kw_at]
                .chars()
                .last()
                .is_none_or(|c| !is_js_ident_char(c));
            if !starts_word {
                continue;
            }
            let rest = &text[kw_at + kw.len()..];
            let after_kw = rest.trim_start();
            if after_kw.len() == rest.len() {
                continue; // `constant`, not `const `
            }
            let Some(after_name) = after_kw.strip_prefix(name) else {
                continue;
            };
            if after_name.chars().next().is_some_and(is_js_ident_char) {
                continue; // `const objective` is not `obj`
            }
            let mut after_name = after_name.trim_start();
            if let Some(typed) = after_name.strip_prefix(':') {
                // `const obj: Shape = ...`: skip the type annotation.
                after_name = typed.find('=').map_or("", |i| &typed[i..]);
            }
            let Some(init) = after_name.strip_prefix('=') else {
                continue;
            };
            if init.starts_with(['=', '>']) {
                continue;
            }
            if let Some(shape) = js_value_shape(init) {
                found = Some((kw_at, shape));
            }
        }
    }
    found
        .into_iter()
        .max_by_key(|(at, _)| *at)
        .map(|(_, shape)| shape)
}

fn js_ts_completions(text: &str, position: LspPosition, is_ts: bool) -> Vec<LspCompletionItem> {
    let mut items = Vec::new();
    let mut seen = HashSet::new();

    // After `obj.`, offer only that object's members, never global names (hand-test note
    // L1: wrong suggestions are worse than none).
    let line = text.lines().nth(position.line as usize).unwrap_or("");
    let cut = line.floor_char_boundary_compat((position.character as usize).min(line.len()));
    if let Some(receiver) = js_member_receiver(&line[..cut]) {
        // Only the text before the cursor declares what the receiver is.
        let before: String = text
            .lines()
            .take(position.line as usize)
            .chain(std::iter::once(&line[..cut]))
            .collect::<Vec<_>>()
            .join("\n");
        let shape = match receiver {
            JsReceiver::ArrayLiteral => Some(JsValueShape::Array),
            JsReceiver::StringLiteral => Some(JsValueShape::String),
            JsReceiver::Unknown => None,
            JsReceiver::Name(name) => js_declared_value_shape(&before, name),
        };
        if let (None, JsReceiver::Name(name)) = (&shape, &receiver) {
            if let Some((_, members)) = JS_GLOBAL_MEMBERS.iter().find(|(g, _)| g == name) {
                for &m in *members {
                    let kind = if m.chars().next().is_some_and(char::is_uppercase) {
                        CompletionItemKind::Constant
                    } else {
                        CompletionItemKind::Method
                    };
                    items.push(LspCompletionItem::new(m).with_kind(kind));
                }
                return items;
            }
        }
        let methods = |members: &[&str], items: &mut Vec<LspCompletionItem>| {
            for &m in members {
                let kind = if m == "length" {
                    CompletionItemKind::Property
                } else {
                    CompletionItemKind::Method
                };
                items.push(LspCompletionItem::new(m).with_kind(kind));
            }
        };
        match shape {
            Some(JsValueShape::Object(keys)) => {
                for key in keys {
                    items.push(LspCompletionItem::new(key).with_kind(CompletionItemKind::Property));
                }
            }
            Some(JsValueShape::Array) => methods(JS_ARRAY_MEMBERS, &mut items),
            Some(JsValueShape::String) => methods(JS_STRING_MEMBERS, &mut items),
            None => {}
        }
        return items;
    }

    for sym in js_ts_symbols("", text) {
        if seen.insert(sym.name.clone()) {
            let kind = match sym.kind {
                SymbolKind::Function => CompletionItemKind::Function,
                SymbolKind::Class => CompletionItemKind::Class,
                SymbolKind::Interface => CompletionItemKind::Interface,
                SymbolKind::Enum => CompletionItemKind::Enum,
                SymbolKind::Constant => CompletionItemKind::Constant,
                _ => CompletionItemKind::Variable,
            };
            items.push(LspCompletionItem::new(sym.name).with_kind(kind));
        }
    }

    let keywords = if is_ts {
        &[
            "const", "let", "function", "async", "await", "return", "class", "interface", "type",
            "enum", "import", "export", "implements", "extends", "readonly", "public", "private",
            "console", "Promise", "Array", "Object", "Map", "Set", "JSON", "Math", "fetch",
        ][..]
    } else {
        &[
            "const", "let", "function", "async", "await", "return", "class", "import", "export",
            "extends", "console", "Promise", "Array", "Object", "Map", "Set", "JSON", "Math",
            "fetch",
        ][..]
    };

    for &kw in keywords {
        if seen.insert(kw.to_string()) {
            items.push(LspCompletionItem::new(kw).with_kind(CompletionItemKind::Keyword));
        }
    }

    items
}

fn js_ts_hover(text: &str, position: LspPosition) -> Option<Hover> {
    let line = text.lines().nth(position.line as usize)?;
    let word = word_at_column(line, position.character as usize)?;
    for sym in js_ts_symbols("", text) {
        if sym.name == word {
            let decl_line = text
                .lines()
                .nth(sym.location.range.start.line as usize)
                .unwrap_or("")
                .trim();
            return Some(Hover {
                contents: MarkupContent::markdown(format!("```ts\n{}\n```", decl_line)),
                range: None,
            });
        }
    }
    None
}

// ============================================================================
// Shared Helpers (Brace Diagnostics, Folding, Word Lookup)
// ============================================================================

fn balance_brace_diagnostics(text: &str, source: &str) -> Vec<LspDiagnostic> {
    let mut stack: Vec<(char, u32, u32)> = Vec::new();
    let mut diags = Vec::new();
    let mut in_block_comment = false;

    for (line_idx, line) in text.lines().enumerate() {
        let chars: Vec<char> = line.chars().collect();
        let mut i = 0;
        let mut in_string: Option<char> = None;
        let mut escaped = false;

        while i < chars.len() {
            let c = chars[i];
            if in_block_comment {
                if c == '*' && i + 1 < chars.len() && chars[i + 1] == '/' {
                    in_block_comment = false;
                    i += 2;
                    continue;
                }
                i += 1;
                continue;
            }
            if let Some(q) = in_string {
                if escaped {
                    escaped = false;
                } else if c == '\\' {
                    escaped = true;
                } else if c == q {
                    in_string = None;
                }
                i += 1;
                continue;
            }
            if c == '/' && i + 1 < chars.len() {
                if chars[i + 1] == '/' {
                    break;
                }
                if chars[i + 1] == '*' {
                    in_block_comment = true;
                    i += 2;
                    continue;
                }
            }
            if matches!(c, '"' | '\'' | '`') {
                in_string = Some(c);
                i += 1;
                continue;
            }
            match c {
                '{' | '(' | '[' => stack.push((c, line_idx as u32, i as u32)),
                '}' | ')' | ']' => {
                    let expected = match c {
                        '}' => '{',
                        ')' => '(',
                        _ => '[',
                    };
                    if let Some(&(open, _, _)) = stack.last() {
                        if open == expected {
                            stack.pop();
                        } else {
                            diags.push(LspDiagnostic {
                                range: LspRange::new(
                                    LspPosition::new(line_idx as u32, i as u32),
                                    LspPosition::new(line_idx as u32, i as u32 + 1),
                                ),
                                severity: Some(DiagnosticSeverity::Error),
                                message: format!("Unexpected closing '{}'", c),
                                source: Some(source.to_string()),
                                code: Some(DiagnosticCode::String("unmatched-delimiter".to_string())),
                            });
                        }
                    } else {
                        diags.push(LspDiagnostic {
                            range: LspRange::new(
                                LspPosition::new(line_idx as u32, i as u32),
                                LspPosition::new(line_idx as u32, i as u32 + 1),
                            ),
                            severity: Some(DiagnosticSeverity::Error),
                            message: format!("Unmatched closing '{}'", c),
                            source: Some(source.to_string()),
                            code: Some(DiagnosticCode::String("unmatched-delimiter".to_string())),
                        });
                    }
                }
                _ => {}
            }
            i += 1;
        }

        if let Some(q) = in_string {
            if q != '`' {
                diags.push(LspDiagnostic {
                    range: LspRange::new(
                        LspPosition::new(line_idx as u32, chars.len().saturating_sub(1) as u32),
                        LspPosition::new(line_idx as u32, chars.len() as u32),
                    ),
                    severity: Some(DiagnosticSeverity::Error),
                    message: "Unterminated string literal".to_string(),
                    source: Some(source.to_string()),
                    code: Some(DiagnosticCode::String("unterminated-string".to_string())),
                });
            }
        }
    }

    for (open, line, col) in stack {
        diags.push(LspDiagnostic {
            range: LspRange::new(LspPosition::new(line, col), LspPosition::new(line, col + 1)),
            severity: Some(DiagnosticSeverity::Error),
            message: format!("Unclosed '{}'", open),
            source: Some(source.to_string()),
            code: Some(DiagnosticCode::String("unclosed-delimiter".to_string())),
        });
    }

    diags
}

fn brace_folding_ranges(text: &str) -> Vec<FoldingRange> {
    let mut stack: Vec<(char, u32)> = Vec::new();
    let mut folds = Vec::new();
    for (line_idx, line) in text.lines().enumerate() {
        for ch in line.chars() {
            if ch == '{' || ch == '[' {
                stack.push((ch, line_idx as u32));
            } else if ch == '}' || ch == ']' {
                let want = if ch == '}' { '{' } else { '[' };
                if let Some(pos) = stack.iter().rposition(|(c, _)| *c == want) {
                    let (_, start_line) = stack.remove(pos);
                    if (line_idx as u32) > start_line {
                        folds.push(FoldingRange {
                            start_line,
                            start_character: None,
                            end_line: line_idx as u32,
                            end_character: None,
                            kind: Some("region".to_string()),
                            collapsed_text: None,
                        });
                    }
                }
            }
        }
    }
    folds
}

fn word_at_column(line: &str, col: usize) -> Option<String> {
    let chars: Vec<char> = line.chars().collect();
    if chars.is_empty() {
        return None;
    }
    let idx = col.min(chars.len().saturating_sub(1));
    let is_word = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '$';
    if !is_word(chars[idx]) {
        return None;
    }
    let mut start = idx;
    while start > 0 && is_word(chars[start - 1]) {
        start -= 1;
    }
    let mut end = idx;
    while end + 1 < chars.len() && is_word(chars[end + 1]) {
        end += 1;
    }
    Some(chars[start..=end].iter().collect())
}

trait FloorCharBoundaryCompat {
    fn floor_char_boundary_compat(&self, idx: usize) -> usize;
}

impl FloorCharBoundaryCompat for str {
    fn floor_char_boundary_compat(&self, idx: usize) -> usize {
        let mut i = idx.min(self.len());
        while i > 0 && !self.is_char_boundary(i) {
            i -= 1;
        }
        i
    }
}

#[cfg(test)]
mod css_color_tests {
    use super::*;

    #[test]
    fn colors_are_found_in_values_with_utf16_columns() {
        let text = "/* café */ a { color: #ff6600; }\n#add { b: rgb(0, 128, 255) }\nx { content: \"é\"; c: #abc }\n";
        let colors = css_extract_colors(text);
        let ranges: Vec<(u32, u32, u32)> = colors
            .iter()
            .map(|c| (c.range.start.line, c.range.start.character, c.range.end.character))
            .collect();
        // `#add` is a selector, not a colour; the `é` before `#abc` counts as one column.
        assert_eq!(ranges, vec![(0, 22, 29), (1, 10, 26), (2, 21, 25)]);
        assert!((colors[0].color.red - 1.0).abs() < 1e-9);
        assert!((colors[0].color.green - 0.4).abs() < 1e-9);
        assert!((colors[1].color.blue - 1.0).abs() < 1e-9);
    }
}

#[cfg(test)]
mod json_format_tests {
    use super::*;

    fn fmt(text: &str, jsonc: bool) -> String {
        let options = FormattingOptions::new(2, true);
        let edits = format_json_document(text, jsonc, &options);
        match edits.into_iter().next() {
            Some(e) => e.new_text,
            None => text.to_string(),
        }
    }

    /// Hand-test bug C5: Format Document must never reorder keys.
    #[test]
    fn json_format_keeps_key_order_numbers_and_duplicates() {
        let out = fmt(r#"{"b":1,"a":[1,2,{"c":true}],"needle":"needle"}"#, false);
        assert_eq!(
            out,
            "{\n  \"b\": 1,\n  \"a\": [\n    1,\n    2,\n    {\n      \"c\": true\n    }\n  ],\n  \"needle\": \"needle\"\n}\n"
        );
        let out = fmt(r#"{"z":1.50,"z":1e3,"e":"a\"b","x":{},"y":[]}"#, false);
        assert_eq!(
            out,
            "{\n  \"z\": 1.50,\n  \"z\": 1e3,\n  \"e\": \"a\\\"b\",\n  \"x\": {},\n  \"y\": []\n}\n"
        );
    }

    #[test]
    fn jsonc_format_keeps_comments_in_place() {
        let src = "{\n// lead\n\"b\": 1, // trailing\n   /* block */ \"a\": [1,2,]}";
        assert_eq!(
            fmt(src, true),
            "{\n  // lead\n  \"b\": 1, // trailing\n  /* block */ \"a\": [\n    1,\n    2,\n  ]\n}\n"
        );
    }

    #[test]
    fn json_format_leaves_invalid_and_formatted_text_alone() {
        let options = FormattingOptions::new(2, true);
        assert!(format_json_document("{\"a\": ", false, &options).is_empty());
        assert!(format_json_document("{\n  \"a\": 1\n}\n", false, &options).is_empty());
    }
}

#[cfg(test)]
mod js_completion_tests {
    use super::*;

    fn labels(text: &str, line: u32, ch: u32) -> Vec<String> {
        js_ts_completions(text, LspPosition::new(line, ch), false)
            .into_iter()
            .map(|i| i.label)
            .collect()
    }

    /// Hand-test note L1: `obj.` offers the object's keys, not `Array, JSON, Map, Math...`.
    #[test]
    fn js_member_completion_after_dot() {
        let src = "const obj = { one: 1, two: { x: 2 }, \"three\": [3, 4] };\nobj.";
        assert_eq!(labels(src, 1, 4), vec!["one", "two", "three"]);
        assert_eq!(labels("const obj = { a: 1 };\nobj.a", 1, 5), vec!["a"]);
        assert!(labels("Math.", 0, 5).contains(&"floor".to_string()));
        assert!(labels("unknown.", 0, 8).is_empty());
        assert!(labels("a.b.", 0, 4).is_empty());
        // Outside member access, globals and local symbols are still offered.
        assert!(labels("function add() {}\nad", 1, 2).contains(&"add".to_string()));
    }

    /// Hand-test note N3: only the outer value decides the members, whatever it nests.
    #[test]
    fn js_member_completion_uses_the_outer_value_type() {
        let src = "const obj = {one:1,two:2,three:[1,2,3]};\nobj.";
        assert_eq!(labels(src, 1, 4), vec!["one", "two", "three"]);
        let nested = "const o = { a: [1, [2]], b: { c: [3] }, 'd': \"x]}\", e };\no.";
        assert_eq!(labels(nested, 1, 2), vec!["a", "b", "d", "e"]);

        let arr = labels("const list = [{ a: 1 }, { b: 2 }];\nlist.", 1, 5);
        assert!(arr.contains(&"filter".to_string()) && arr.contains(&"length".to_string()));
        assert!(!arr.contains(&"a".to_string()));
        assert!(labels("[1, [2, 3]].", 0, 12).contains(&"map".to_string()));

        let text = labels("let s = 'it\\'s';\ns.", 1, 2);
        assert!(text.contains(&"toUpperCase".to_string()));
        assert!(!text.contains(&"push".to_string()));
        assert!(labels("\"abc\".", 0, 6).contains(&"split".to_string()));

        // `const objective` doesn't declare `obj`; the nearest declaration before the cursor wins.
        let shadow = "const objective = [1];\nlet obj = { k: 1 };\nobj.";
        assert_eq!(labels(shadow, 2, 4), vec!["k"]);
        let typed = "const obj: Record<string, number> = { x: 1 };\nobj.";
        assert_eq!(labels(typed, 1, 4), vec!["x"]);
        // Indexing, calls and numbers aren't guessed.
        assert!(labels("const a = [[1]];\na[0].", 1, 5).is_empty());
        assert!(labels("f().", 0, 4).is_empty());
        assert!(labels("1.", 0, 2).is_empty());
    }
}

#[cfg(test)]
mod emmet_html_tests {
    use super::*;

    fn html(text: &str, ch: u32) -> Vec<LspCompletionItem> {
        html_completions(text, LspPosition::new(0, ch))
    }

    /// Hand-test note E5: the Emmet entry covers the whole abbreviation, and no tag name is
    /// matched against a fragment of it.
    #[test]
    fn emmet_suggestion_covers_the_whole_abbreviation() {
        let items = html("ul>li*3", 7);
        assert_eq!(items.len(), 1, "only the Emmet entry");
        let edit = items[0].text_edit.as_ref().unwrap();
        assert_eq!(items[0].label, "ul>li*3");
        assert_eq!((edit.range.start.character, edit.range.end.character), (0, 7));
        assert_eq!(edit.new_text.matches("<li></li>").count(), 3);

        // After a closed tag, the abbreviation starts after its `>`.
        let items = html("  <p>ul>li*2", 12);
        assert_eq!(items[0].label, "ul>li*2");
        let edit = items[0].text_edit.as_ref().unwrap();
        assert_eq!(edit.range.start.character, 5);

        // Right after `<`, tag names complete the tag; inside a tag, nothing is offered.
        let items = html("<di", 3);
        let div = items.iter().find(|i| i.label == "div").unwrap();
        assert_eq!(div.insert_text.as_deref(), Some("div>$0</div>"));
        assert!(items.iter().all(|i| i.detail.as_deref() != Some("Emmet Abbreviation")));
        assert!(html("<div cl", 7).is_empty());
    }

    #[test]
    fn emmet_expands_attributes_like_vs_code() {
        let e = |a: &str| expand_emmet_html(a).unwrap();
        assert_eq!(e("div.box"), "<div class=\"box\"></div>");
        assert_eq!(e("p#x"), "<p id=\"x\"></p>");
        assert_eq!(e("a[href]"), "<a href=\"\"></a>");
        assert_eq!(e("a"), "<a href=\"\"></a>");
        assert_eq!(
            e("a.btn[target=_blank]"),
            "<a href=\"\" class=\"btn\" target=\"_blank\"></a>"
        );
        assert_eq!(e("img"), "<img src=\"\" alt=\"\">");
        assert_eq!(e("input[disabled]"), "<input type=\"text\" disabled>");
        assert_eq!(
            e("ul>li.item$*2"),
            "<ul>\n  <li class=\"item1\"></li>\n  <li class=\"item2\"></li>\n</ul>"
        );
        assert_eq!(emmet_html_abbreviation_start("<li><a"), 5);
        assert_eq!(emmet_html_abbreviation_start("  <p>ul>li"), 5);
        assert_eq!(emmet_html_abbreviation_start("x ul>li*3"), 2);
    }
}

#[cfg(test)]
mod css_completion_tests {
    use super::*;

    fn css(text: &str) -> Vec<LspCompletionItem> {
        let line = text.lines().count().saturating_sub(1) as u32;
        let ch = text.lines().last().map_or(0, str::len) as u32;
        css_completions(text, LspPosition::new(line, ch))
    }

    fn labels(items: &[LspCompletionItem]) -> Vec<&str> {
        items.iter().map(|i| i.label.as_str()).collect()
    }

    /// Hand-test note L1: a property is written as `name: |;` and asks for its values at once.
    #[test]
    fn css_property_completion_writes_colon_and_reopens_the_list() {
        let items = css("a {\n  disp");
        let display = items.iter().find(|i| i.label == "display").unwrap();
        assert_eq!(display.insert_text.as_deref(), Some("display: $0;"));
        assert_eq!(display.insert_text_format, Some(InsertTextFormat::Snippet));
        assert_eq!(
            display.command.as_ref().map(|c| c.command.as_str()),
            Some("editor.action.triggerSuggest")
        );
        // Renaming a property that already has a `:` keeps the rest of the declaration.
        let items = css_completions("a { col: red; }", LspPosition::new(0, 7));
        let color = items.iter().find(|i| i.label == "color").unwrap();
        assert_eq!(color.insert_text.as_deref(), Some("color"));
        assert!(color.command.is_none());
    }

    #[test]
    fn css_values_follow_the_property_being_written() {
        let values = css("a {\n  display: ");
        let names = labels(&values);
        for v in ["block", "flex", "grid", "inline", "none", "inherit"] {
            assert!(names.contains(&v), "{v} in {names:?}");
        }
        assert!(!names.contains(&"display"), "no property names after `:`");
        assert!(values
            .iter()
            .all(|i| i.kind == Some(CompletionItemKind::Value)));
        assert!(labels(&css("a { color: red; position: ab")).contains(&"absolute"));
        assert!(labels(&css("/* { */ a {\n  cursor:")).contains(&"pointer"));
        // An unknown property still takes the CSS-wide keywords.
        assert_eq!(
            labels(&css("a { foo-bar: ")),
            vec!["inherit", "initial", "revert", "revert-layer", "unset"]
        );
        // `a:hover` in a selector is not a declaration.
        assert!(!labels(&css("a:ho")).contains(&"inherit"));
    }
}
