//! Settings UI filter query parser (`@modified`, `@ext:`, `@id:`, `@lang:`, `@tag:`, `@feature:`),
//! hex color parsing/validation, and comment-preserving JSONC scope & `[language]` persistence.

use rustcode_platform::configuration::jsonc_edit::{self, FormattingOptions, JsonPathSegment};
use rustcode_platform::configuration::{ConfigurationService, ConfigurationTarget};
use rustcode_platform::render::Rgba;
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};

/// Active configuration scope viewed and edited in the Settings UI.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum SettingsScope {
    #[default]
    User,
    Workspace,
    Folder(PathBuf),
}

impl SettingsScope {
    pub fn to_configuration_target(&self) -> ConfigurationTarget {
        match self {
            SettingsScope::User => ConfigurationTarget::User,
            SettingsScope::Workspace => ConfigurationTarget::Workspace,
            SettingsScope::Folder(path) => ConfigurationTarget::WorkspaceFolder(path.clone()),
        }
    }

    pub fn label(&self) -> String {
        match self {
            SettingsScope::User => "User".to_string(),
            SettingsScope::Workspace => "Workspace".to_string(),
            SettingsScope::Folder(p) => p
                .file_name()
                .map(|n| format!("Folder ({})", n.to_string_lossy()))
                .unwrap_or_else(|| "Folder".to_string()),
        }
    }
}

/// Structured VS Code Settings search filter tokens parsed from the search bar query.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParsedSettingsQuery {
    pub modified_only: bool,
    pub ext_filters: Vec<String>,
    pub id_filters: Vec<String>,
    pub lang_filter: Option<String>,
    pub tag_filters: Vec<String>,
    pub feature_filters: Vec<String>,
    pub free_terms: Vec<String>,
}

impl ParsedSettingsQuery {
    pub fn parse(raw: &str) -> Self {
        let mut parsed = Self::default();
        for token in raw.split_whitespace() {
            let lower = token.to_ascii_lowercase();
            if lower == "@modified" {
                parsed.modified_only = true;
            } else if let Some(val) = lower.strip_prefix("@ext:") {
                if !val.is_empty() {
                    parsed.ext_filters.push(val.to_string());
                }
            } else if let Some(val) = lower.strip_prefix("@id:") {
                if !val.is_empty() {
                    parsed.id_filters.push(val.to_string());
                }
            } else if let Some(val) = lower.strip_prefix("@lang:") {
                let lang = val.trim_matches(|c| c == '[' || c == ']');
                if !lang.is_empty() {
                    parsed.lang_filter = Some(lang.to_string());
                }
            } else if let Some(val) = lower.strip_prefix("@tag:") {
                if !val.is_empty() {
                    parsed.tag_filters.push(val.to_string());
                }
            } else if let Some(val) = lower.strip_prefix("@feature:") {
                if !val.is_empty() {
                    parsed.feature_filters.push(val.to_string());
                }
            } else if !lower.is_empty() {
                parsed.free_terms.push(lower);
            }
        }
        parsed
    }

    pub fn is_empty(&self) -> bool {
        !self.modified_only
            && self.ext_filters.is_empty()
            && self.id_filters.is_empty()
            && self.lang_filter.is_none()
            && self.tag_filters.is_empty()
            && self.feature_filters.is_empty()
            && self.free_terms.is_empty()
    }
}

/// Map a VS Code `@feature:<name>` token to matching setting key prefixes.
pub fn feature_prefixes(feature: &str) -> Vec<&'static str> {
    match feature.to_ascii_lowercase().as_str() {
        "explorer" => vec!["explorer.", "files."],
        "search" => vec!["search."],
        "debug" => vec!["debug."],
        "scm" | "git" => vec!["scm.", "git."],
        "extensions" => vec!["extensions."],
        "terminal" => vec!["terminal."],
        "task" | "tasks" => vec!["task."],
        "problems" => vec!["problems."],
        "notebooks" | "notebook" => vec!["notebook."],
        "editor" => vec!["editor."],
        "workbench" => vec!["workbench."],
        "files" => vec!["files."],
        "window" => vec!["window."],
        "breadcrumbs" => vec!["breadcrumbs."],
        "security" | "trust" => vec!["security."],
        _ => Vec::new(),
    }
}

/// Parse a CSS/VS Code hex color string (`#RGB`, `#RGBA`, `#RRGGBB`, `#RRGGBBAA`) into [`Rgba`].
pub fn parse_hex_color(raw: &str) -> Option<Rgba> {
    let hex = raw.trim().strip_prefix('#')?;
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let parse_byte = |s: &str| u8::from_str_radix(s, 16).ok();
    let (r, g, b, a) = match hex.len() {
        3 => {
            let r = parse_byte(&hex[0..1])? * 17;
            let g = parse_byte(&hex[1..2])? * 17;
            let b = parse_byte(&hex[2..3])? * 17;
            (r, g, b, 255)
        }
        4 => {
            let r = parse_byte(&hex[0..1])? * 17;
            let g = parse_byte(&hex[1..2])? * 17;
            let b = parse_byte(&hex[2..3])? * 17;
            let a = parse_byte(&hex[3..4])? * 17;
            (r, g, b, a)
        }
        6 => (
            parse_byte(&hex[0..2])?,
            parse_byte(&hex[2..4])?,
            parse_byte(&hex[4..6])?,
            255,
        ),
        8 => (
            parse_byte(&hex[0..2])?,
            parse_byte(&hex[2..4])?,
            parse_byte(&hex[4..6])?,
            parse_byte(&hex[6..8])?,
        ),
        _ => return None,
    };
    Some(Rgba::new(
        r as f32 / 255.0,
        g as f32 / 255.0,
        b as f32 / 255.0,
        a as f32 / 255.0,
    ))
}

/// Apply a batch of setting updates (`Some(val)` = set, `None` = remove/reset) to a JSONC
/// `settings.json` string while preserving all comments and formatting.
/// When `language_override` is `Some(lang)`, writes into the `"[lang]"` override block.
pub fn apply_settings_jsonc_batch(
    existing_text: &str,
    language_override: Option<&str>,
    updates: &[(String, Option<Value>)],
) -> Result<String, String> {
    let mut current = if existing_text.trim().is_empty() {
        "{}\n".to_string()
    } else {
        existing_text.to_string()
    };
    let options = FormattingOptions::detect(&current);

    let lang_block_key = language_override
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(|l| format!("[{l}]"));

    for (key, value) in updates {
        if let Some(ref block_key) = lang_block_key {
            let path = [
                JsonPathSegment::Key(block_key.clone()),
                JsonPathSegment::Key(key.clone()),
            ];
            current = jsonc_edit::modify_jsonc(&current, &path, value.as_ref(), &options)?;
        } else {
            current = jsonc_edit::set_jsonc_property(&current, key, value.as_ref())?;
        }
    }

    if !current.is_empty() && !current.ends_with('\n') && !current.ends_with('\r') {
        current.push_str(&options.eol);
    }
    Ok(current)
}

/// Persist a batch of settings (optionally inside a `"[lang]"` block) to `path` on disk
/// while preserving all existing JSONC comments and formatting.
pub fn save_scoped_settings_to_disk(
    path: &Path,
    language_override: Option<&str>,
    updates: &[(String, Option<Value>)],
) -> Result<usize, String> {
    if updates.is_empty() {
        return Ok(0);
    }
    let existing = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(err) => return Err(format!("Failed to read '{}': {err}", path.display())),
    };
    let updated = apply_settings_jsonc_batch(&existing, language_override, updates)?;
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("Failed to create directory '{}': {e}", parent.display()))?;
        }
    }
    std::fs::write(path, updated.as_bytes())
        .map_err(|e| format!("Failed to write '{}': {e}", path.display()))?;
    Ok(updates.len())
}

/// Update or remove a `[language]` override key inside `ConfigurationService` for `target`.
pub fn update_language_override_in_config(
    config: &ConfigurationService,
    target: ConfigurationTarget,
    language_id: &str,
    key: &str,
    value: Option<Value>,
) -> Result<(), String> {
    let lang = language_id.trim();
    if lang.is_empty() {
        return Err("Language ID must not be empty".to_string());
    }
    let block_key = format!("[{lang}]");
    let mut existing_block = match &target {
        ConfigurationTarget::User => config
            .user_layer()
            .as_object()
            .and_then(|m| m.get(&block_key))
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_else(Map::new),
        ConfigurationTarget::Workspace => {
            // Read current workspace language value if present
            let mut map = Map::new();
            let insp = config.inspect_for_language(key, None, Some(lang));
            if let Some(v) = insp.workspace_language_value {
                map.insert(key.to_string(), v);
            }
            map
        }
        ConfigurationTarget::WorkspaceFolder(folder) => config
            .folder_settings_snapshot()
            .into_iter()
            .find(|(p, _)| rustcode_platform::paths_equivalent(p, folder))
            .and_then(|(_, v)| v.as_object().and_then(|m| m.get(&block_key)).and_then(Value::as_object).cloned())
            .unwrap_or_else(Map::new),
    };

    match value {
        Some(v) => {
            existing_block.insert(key.to_string(), v);
            config.update(&block_key, Value::Object(existing_block), target)
        }
        None => {
            existing_block.remove(key);
            if existing_block.is_empty() {
                config.reset(&block_key, target);
                Ok(())
            } else {
                config.update(&block_key, Value::Object(existing_block), target)
            }
        }
    }
}

/// Parse an object table entry value input string into a typed JSON value (bool, number, json, or string).
pub fn parse_object_table_value(raw: &str) -> Value {
    let trimmed = raw.trim();
    if trimmed == "true" {
        return Value::Bool(true);
    }
    if trimmed == "false" {
        return Value::Bool(false);
    }
    if let Ok(i) = trimmed.parse::<i64>() {
        return json!(i);
    }
    if let Ok(f) = trimmed.parse::<f64>() {
        if f.is_finite() {
            return json!(f);
        }
    }
    if (trimmed.starts_with('{') && trimmed.ends_with('}'))
        || (trimmed.starts_with('[') && trimmed.ends_with(']'))
    {
        if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
            return v;
        }
    }
    Value::String(raw.to_string())
}
