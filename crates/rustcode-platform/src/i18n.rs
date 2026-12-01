//! Internationalization (i18n / nls) service and locale resolution for RustCode.

use crate::configuration::strip_json_comments;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

/// Registered display language pack discovered from extension manifests or resources.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegisteredLanguagePack {
    pub language_id: String,
    pub language_name: String,
    pub localized_language_name: String,
    pub extension_id: String,
    pub vscode_translation_path: Option<PathBuf>,
}

#[derive(Debug, Default)]
struct LocalizerState {
    locale: String,
    fallback_chain: Vec<String>,
    /// Map from normalized locale tag (e.g. "de", "zh-tw") to key -> template string.
    catalogs: HashMap<String, HashMap<String, String>>,
    /// Registered language packs keyed by normalized `language_id`.
    language_packs: HashMap<String, RegisteredLanguagePack>,
}

/// Shared localization service resolving translated strings using VS Code nls conventions.
#[derive(Debug, Clone)]
pub struct Localizer {
    state: Arc<RwLock<LocalizerState>>,
}

impl Default for Localizer {
    fn default() -> Self {
        Self::new("en")
    }
}

impl Localizer {
    /// Create a new `Localizer` configured for `locale`.
    pub fn new(locale: impl AsRef<str>) -> Self {
        let normalized = normalize_locale_or_en(locale.as_ref());
        let fallback_chain = locale_fallback_chain(&normalized);
        Self {
            state: Arc::new(RwLock::new(LocalizerState {
                locale: normalized,
                fallback_chain,
                catalogs: HashMap::new(),
                language_packs: HashMap::new(),
            })),
        }
    }

    /// Return the active normalized locale tag (e.g. `"en"`, `"de"`, `"zh-tw"`).
    pub fn locale(&self) -> String {
        self.state
            .read()
            .map(|s| s.locale.clone())
            .unwrap_or_else(|_| "en".to_string())
    }

    /// Change the active locale and recompute its fallback chain.
    pub fn set_locale(&self, locale: impl AsRef<str>) {
        let normalized = normalize_locale_or_en(locale.as_ref());
        let chain = locale_fallback_chain(&normalized);
        if let Ok(mut guard) = self.state.write() {
            guard.locale = normalized;
            guard.fallback_chain = chain;
        }
    }

    /// Return the ordered fallback chain for the active locale (always ends with `"en"`).
    pub fn fallback_chain(&self) -> Vec<String> {
        self.state
            .read()
            .map(|s| s.fallback_chain.clone())
            .unwrap_or_else(|_| vec!["en".to_string()])
    }

    /// Insert a single translation template for `locale`.
    pub fn insert_translation(
        &self,
        locale: &str,
        key: impl Into<String>,
        message: impl Into<String>,
    ) {
        let norm_locale = normalize_locale_or_en(locale);
        if let Ok(mut guard) = self.state.write() {
            guard
                .catalogs
                .entry(norm_locale)
                .or_default()
                .insert(key.into(), message.into());
        }
    }

    /// Load a JSON nls translation bundle into `locale`'s catalog.
    ///
    /// Supports flat `{"key": "msg"}`, object `{"key": {"message": "msg", ...}}`,
    /// and VS Code language pack `{"contents": {"section": {"key": "msg"}}}` shapes.
    pub fn load_bundle_str(&self, locale: &str, json_str: &str) -> Result<usize, String> {
        let parsed = parse_nls_bundle_json(json_str)?;
        let count = parsed.len();
        let norm_locale = normalize_locale_or_en(locale);
        if let Ok(mut guard) = self.state.write() {
            let entry = guard.catalogs.entry(norm_locale).or_default();
            for (k, v) in parsed {
                entry.insert(k, v);
            }
        }
        Ok(count)
    }

    /// Read and load a JSON nls translation bundle file from disk into `locale`'s catalog.
    pub fn load_bundle_file(&self, locale: &str, path: &Path) -> Result<usize, String> {
        let content = std::fs::read_to_string(path)
            .map_err(|e| format!("Failed to read nls bundle {}: {e}", path.display()))?;
        self.load_bundle_str(locale, &content)
    }

    /// Register a contributed language pack.
    pub fn register_language_pack(&self, mut pack: RegisteredLanguagePack) {
        let norm_id = normalize_locale_tag(&pack.language_id);
        if norm_id.is_empty() {
            return;
        }
        pack.language_id = norm_id.clone();
        if let Ok(mut guard) = self.state.write() {
            guard.language_packs.insert(norm_id, pack);
        }
    }

    /// Return all available display languages, always including built-in English (`en`).
    pub fn available_language_packs(&self) -> Vec<RegisteredLanguagePack> {
        let mut packs = vec![RegisteredLanguagePack {
            language_id: "en".to_string(),
            language_name: "English".to_string(),
            localized_language_name: "English".to_string(),
            extension_id: "builtin".to_string(),
            vscode_translation_path: None,
        }];
        if let Ok(guard) = self.state.read() {
            let mut extra: Vec<RegisteredLanguagePack> = guard
                .language_packs
                .values()
                .filter(|p| p.language_id != "en")
                .cloned()
                .collect();
            extra.sort_by(|a, b| a.language_id.cmp(&b.language_id));
            packs.extend(extra);
        }
        packs
    }

    /// Load the `vscode` translation bundle for the highest-priority matching language pack in
    /// the active locale's fallback chain, returning the number of keys loaded.
    pub fn activate_registered_pack_for_locale(&self) -> Result<usize, String> {
        let candidates: Vec<(String, PathBuf)> = {
            let Ok(guard) = self.state.read() else {
                return Ok(0);
            };
            guard
                .fallback_chain
                .iter()
                .filter_map(|loc| {
                    guard
                        .language_packs
                        .get(loc)
                        .and_then(|pack| pack.vscode_translation_path.as_ref().map(|p| (loc.clone(), p.clone())))
                })
                .collect()
        };

        let mut loaded_total = 0;
        // Load broadest language fallback first so more specific locale keys stay reachable first
        // via catalog lookup in fallback_chain order, and each locale populates its own map.
        for (loc, path) in candidates {
            if path.exists() {
                loaded_total += self.load_bundle_file(&loc, &path)?;
            }
        }
        Ok(loaded_total)
    }

    /// Look up `key` across the active fallback chain, falling back to `default_message`, and
    /// substitute `{0}`, `{1}`, ... positional arguments.
    pub fn localize(&self, key: &str, default_message: &str, args: &[&str]) -> String {
        let template_owned = self.lookup_template(key);
        let template = template_owned.as_deref().unwrap_or(default_message);
        format_nls_message(template, args)
    }

    /// Convenience helper when a message takes no positional placeholders.
    pub fn t(&self, key: &str, default_message: &str) -> String {
        self.localize(key, default_message, &[])
    }

    fn lookup_template(&self, key: &str) -> Option<String> {
        let guard = self.state.read().ok()?;
        for loc in &guard.fallback_chain {
            if let Some(catalog) = guard.catalogs.get(loc) {
                if let Some(msg) = catalog.get(key) {
                    return Some(msg.clone());
                }
            }
        }
        None
    }
}

/// Format `{0}`, `{1}`, ... placeholders in `template` using `args` in a single pass.
pub fn format_nls_message(template: &str, args: &[&str]) -> String {
    if args.is_empty() || !template.contains('{') {
        return template.to_string();
    }

    let bytes = template.as_bytes();
    let mut out = String::with_capacity(template.len() + args.len() * 8);
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'{' {
            if let Some(rel_end) = template[i + 1..].find('}') {
                let inner = &template[i + 1..i + 1 + rel_end];
                if !inner.is_empty() && inner.bytes().all(|b| b.is_ascii_digit()) {
                    if let Ok(idx) = inner.parse::<usize>() {
                        if let Some(arg) = args.get(idx) {
                            out.push_str(arg);
                            i += 2 + rel_end;
                            continue;
                        }
                    }
                }
            }
        }
        let ch = template[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Normalize a BCP-47 / POSIX locale tag to lowercase hyphenated form (e.g. `zh_TW.UTF-8` -> `zh-tw`).
pub fn normalize_locale_tag(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let without_encoding = trimmed.split('.').next().unwrap_or(trimmed);
    let without_modifier = without_encoding.split('@').next().unwrap_or(without_encoding);
    let normalized = without_modifier.trim().replace('_', "-").to_ascii_lowercase();
    if normalized == "c" || normalized == "posix" {
        return String::new();
    }
    normalized
}

fn normalize_locale_or_en(raw: &str) -> String {
    let norm = normalize_locale_tag(raw);
    if norm.is_empty() {
        "en".to_string()
    } else {
        norm
    }
}

/// Build the VS Code locale fallback chain (e.g. `zh-tw` -> `["zh-tw", "zh", "en"]`).
pub fn locale_fallback_chain(locale: &str) -> Vec<String> {
    let normalized = normalize_locale_or_en(locale);
    let mut chain = Vec::new();

    let parts: Vec<&str> = normalized.split('-').filter(|s| !s.is_empty()).collect();
    for len in (1..=parts.len()).rev() {
        let candidate = parts[..len].join("-");
        if !chain.contains(&candidate) {
            chain.push(candidate);
        }
    }

    if !chain.iter().any(|loc| loc == "en") {
        chain.push("en".to_string());
    }
    chain
}

/// Parse an nls JSON bundle into a flat `key -> message` lookup table.
pub fn parse_nls_bundle_json(json_str: &str) -> Result<HashMap<String, String>, String> {
    let clean = strip_json_comments(json_str);
    let value: Value = serde_json::from_str(&clean)
        .map_err(|e| format!("Invalid nls JSON bundle: {e}"))?;
    let Some(root) = value.as_object() else {
        return Err("nls bundle root must be a JSON object".to_string());
    };

    let mut out = HashMap::new();
    if let Some(Value::Object(sections)) = root.get("contents") {
        for (_section, section_val) in sections {
            if let Some(entries) = section_val.as_object() {
                insert_nls_object(entries, &mut out);
            }
        }
    }
    insert_nls_object(root, &mut out);
    out.remove("contents");
    Ok(out)
}

fn insert_nls_object(obj: &serde_json::Map<String, Value>, out: &mut HashMap<String, String>) {
    for (key, val) in obj {
        if let Some(msg) = extract_nls_message(val) {
            out.insert(key.clone(), msg);
        }
    }
}

/// Extract a translation message from either `"text"` or `{"message": "text", "comment": [...]}`.
pub fn extract_nls_message(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => Some(s.clone()),
        Value::Object(map) => map.get("message").and_then(Value::as_str).map(ToString::to_string),
        _ => None,
    }
}

/// Read the `locale` field from VS Code's `argv.json` (allowing JSONC comments).
pub fn read_argv_locale(argv_path: &Path) -> Option<String> {
    let content = std::fs::read_to_string(argv_path).ok()?;
    let clean = strip_json_comments(&content);
    let value: Value = serde_json::from_str(&clean).ok()?;
    let raw = value.get("locale")?.as_str()?;
    let norm = normalize_locale_tag(raw);
    if norm.is_empty() {
        None
    } else {
        Some(norm)
    }
}

/// Persist `"locale"` into `argv.json` while preserving other fields when valid JSON.
pub fn write_argv_locale(argv_path: &Path, locale: &str) -> Result<(), String> {
    let norm = normalize_locale_or_en(locale);
    if let Some(parent) = argv_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create directory {}: {e}", parent.display()))?;
    }

    let mut root_obj = if argv_path.exists() {
        let existing = std::fs::read_to_string(argv_path).unwrap_or_default();
        let clean = strip_json_comments(&existing);
        match serde_json::from_str::<Value>(&clean) {
            Ok(Value::Object(map)) => map,
            _ => serde_json::Map::new(),
        }
    } else {
        serde_json::Map::new()
    };

    root_obj.insert("locale".to_string(), Value::String(norm));
    let mut serialized = serde_json::to_string_pretty(&Value::Object(root_obj))
        .map_err(|e| format!("Failed to serialize argv.json: {e}"))?;
    serialized.push('\n');

    let tmp_path = argv_path.with_extension("json.tmp");
    std::fs::write(&tmp_path, serialized.as_bytes())
        .map_err(|e| format!("Failed to write {}: {e}", tmp_path.display()))?;
    if argv_path.exists() {
        let _ = std::fs::remove_file(argv_path);
    }
    std::fs::rename(&tmp_path, argv_path)
        .map_err(|e| format!("Failed to replace {}: {e}", argv_path.display()))
}

/// Query the OS display locale via `sys-locale` with POSIX environment variable fallback.
pub fn resolve_os_locale() -> Option<String> {
    if let Some(loc) = sys_locale::get_locale() {
        let norm = normalize_locale_tag(&loc);
        if !norm.is_empty() {
            return Some(norm);
        }
    }
    for var in ["LC_ALL", "LC_MESSAGES", "LANG"] {
        if let Ok(val) = std::env::var(var) {
            let norm = normalize_locale_tag(&val);
            if !norm.is_empty() {
                return Some(norm);
            }
        }
    }
    None
}

/// Resolve effective locale using deterministic precedence:
/// `CLI --locale` -> `argv.json` `locale` -> `os_locale` -> `"en"`.
pub fn resolve_locale_with_sources(
    cli_locale: Option<&str>,
    argv_path: Option<&Path>,
    os_locale: Option<&str>,
) -> String {
    if let Some(cli) = cli_locale {
        let norm = normalize_locale_tag(cli);
        if !norm.is_empty() {
            return norm;
        }
    }
    if let Some(path) = argv_path {
        if let Some(argv_loc) = read_argv_locale(path) {
            return argv_loc;
        }
    }
    if let Some(os_loc) = os_locale {
        let norm = normalize_locale_tag(os_loc);
        if !norm.is_empty() {
            return norm;
        }
    }
    "en".to_string()
}

/// Resolve effective locale using live CLI option, `argv.json`, OS locale, and `"en"` fallback.
pub fn resolve_locale(cli_locale: Option<&str>, argv_path: Option<&Path>) -> String {
    resolve_locale_with_sources(cli_locale, argv_path, resolve_os_locale().as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_temp_dir(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        std::env::temp_dir().join(format!(
            "rustcode_i18n_{name}_{}_{}",
            std::process::id(),
            nanos
        ))
    }

    #[test]
    fn test_placeholder_formatting_single_pass() {
        assert_eq!(
            format_nls_message("{0} Errors, {1} Warnings", &["3", "5"]),
            "3 Errors, 5 Warnings"
        );
        // Arg containing `{1}` must not be recursively substituted.
        assert_eq!(
            format_nls_message("A={0}, B={1}", &["{1}", "two"]),
            "A={1}, B=two"
        );
        // Out-of-range placeholder stays literal.
        assert_eq!(
            format_nls_message("Val={0} / {9}", &["ok"]),
            "Val=ok / {9}"
        );
    }

    #[test]
    fn test_locale_fallback_chain() {
        assert_eq!(
            locale_fallback_chain("zh_TW.UTF-8"),
            vec!["zh-tw", "zh", "en"]
        );
        assert_eq!(
            locale_fallback_chain("zh-Hant-HK"),
            vec!["zh-hant-hk", "zh-hant", "zh", "en"]
        );
        assert_eq!(locale_fallback_chain("de"), vec!["de", "en"]);
        assert_eq!(locale_fallback_chain("en"), vec!["en"]);
    }

    #[test]
    fn test_localizer_catalog_lookup_uses_fallback_chain() {
        let localizer = Localizer::new("zh-tw");
        localizer.insert_translation("zh", "menuBar.file", "文件");
        localizer.insert_translation("zh-tw", "menuBar.edit", "編輯");
        localizer.insert_translation("en", "menuBar.view", "View");

        // Exact locale match
        assert_eq!(localizer.t("menuBar.edit", "Edit"), "編輯");
        // Falls back zh-tw -> zh
        assert_eq!(localizer.t("menuBar.file", "File"), "文件");
        // Falls back zh-tw -> zh -> en
        assert_eq!(localizer.t("menuBar.view", "Fallback"), "View");
        // Missing everywhere uses default_message with args
        assert_eq!(
            localizer.localize("status.items", "{0} items", &["42"]),
            "42 items"
        );
    }

    #[test]
    fn test_load_bundle_supports_contents_and_message_objects() {
        let bundle = r#"{
            "contents": {
                "rustcode/workbench": {
                    "activityBar.search": "Suchen",
                    "statusBar.problemsSummary": { "message": "{0} Fehler, {1} Warnungen", "comment": ["summary"] }
                }
            }
        }"#;
        let localizer = Localizer::new("de");
        let count = localizer.load_bundle_str("de", bundle).unwrap();
        assert_eq!(count, 2);
        assert_eq!(localizer.t("activityBar.search", "Search"), "Suchen");
        assert_eq!(
            localizer.localize("statusBar.problemsSummary", "{0} Errors, {1} Warnings", &["1", "2"]),
            "1 Fehler, 2 Warnungen"
        );
    }

    #[test]
    fn test_locale_resolution_precedence_cli_argv_os_en() {
        let tmp = unique_temp_dir("precedence");
        std::fs::create_dir_all(&tmp).unwrap();
        let argv_path = tmp.join("argv.json");
        std::fs::write(
            &argv_path,
            "// VS Code argv configuration\n{\n  \"locale\": \"fr\"\n}\n",
        )
        .unwrap();

        assert_eq!(
            resolve_locale_with_sources(Some("de"), Some(&argv_path), Some("ja-JP")),
            "de"
        );
        assert_eq!(
            resolve_locale_with_sources(None, Some(&argv_path), Some("ja-JP")),
            "fr"
        );
        assert_eq!(
            resolve_locale_with_sources(None, None, Some("zh_CN.UTF-8")),
            "zh-cn"
        );
        assert_eq!(resolve_locale_with_sources(None, None, None), "en");

        write_argv_locale(&argv_path, "de").unwrap();
        assert_eq!(read_argv_locale(&argv_path).as_deref(), Some("de"));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_language_pack_registration_and_activation() {
        let tmp = unique_temp_dir("langpack");
        std::fs::create_dir_all(&tmp).unwrap();
        let bundle_path = tmp.join("vscode.de.json");
        std::fs::write(
            &bundle_path,
            r#"{"contents":{"rustcode/workbench":{"activityBar.extensions":"Erweiterungen"}}}"#,
        )
        .unwrap();

        let localizer = Localizer::new("de");
        localizer.register_language_pack(RegisteredLanguagePack {
            language_id: "de".to_string(),
            language_name: "German".to_string(),
            localized_language_name: "Deutsch".to_string(),
            extension_id: "rustcode.rustcode-language-pack-de".to_string(),
            vscode_translation_path: Some(bundle_path),
        });

        let packs = localizer.available_language_packs();
        assert_eq!(packs.len(), 2);
        assert_eq!(packs[0].language_id, "en");
        assert_eq!(packs[1].language_id, "de");

        let loaded = localizer.activate_registered_pack_for_locale().unwrap();
        assert_eq!(loaded, 1);
        assert_eq!(
            localizer.t("activityBar.extensions", "Extensions"),
            "Erweiterungen"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
