//! Internationalization (i18n / nls / ICU MessageFormat) service, VS Code Marketplace
//! language pack support (`ms-ceintl.vscode-language-pack-*`), locale negotiation, and
//! built-in chrome localization catalog.
//!
//! Powered by the `/rust-anything`-verified `#![forbid(unsafe_code)]` [`icu`] engine
//! (`1,363/1,363` exact differential matches against TypeScript reference).

pub mod catalog;
pub mod icu;

pub use catalog::{chrome_domains, find_chrome_entry, ChromeStringEntry, BUILTIN_CHROME_STRINGS};
pub use icu::{
    format_icu_message, format_icu_with_value, format_l10n_template, format_l10n_with_value,
    lookup_nls_message, select_plural_category,
};

use crate::configuration::strip_json_comments;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, RwLock};

/// Registered display language pack discovered from extension manifests or resources.
/// (Field layout kept backwards-compatible with existing manifest/window callers.)
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegisteredLanguagePack {
    pub language_id: String,
    pub language_name: String,
    pub localized_language_name: String,
    pub extension_id: String,
    pub vscode_translation_path: Option<PathBuf>,
}

/// Single entry inside a VS Code language pack's `contributes.localizations[].translations[]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LanguagePackTranslation {
    /// Target identifier: `"vscode"` for core workbench strings (`main.i18n.json` /
    /// `nls.bundle.<locale>.json`), or an extension id (e.g. `"vscode.git"`).
    pub id: String,
    /// Validated path on disk beneath the language pack's `root_dir`.
    pub path: PathBuf,
}

/// Full VS Code Marketplace language pack descriptor (`ms-ceintl.vscode-language-pack-*`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarketplaceLanguagePack {
    pub language_id: String,
    pub language_name: String,
    pub localized_language_name: String,
    pub extension_id: String,
    pub root_dir: PathBuf,
    pub translations: Vec<LanguagePackTranslation>,
}

impl MarketplaceLanguagePack {
    /// Convert to the compact [`RegisteredLanguagePack`] summary struct.
    pub fn to_registered(&self) -> RegisteredLanguagePack {
        let vscode_translation_path = self
            .translations
            .iter()
            .find(|t| t.id.eq_ignore_ascii_case("vscode"))
            .map(|t| t.path.clone());
        RegisteredLanguagePack {
            language_id: self.language_id.clone(),
            language_name: self.language_name.clone(),
            localized_language_name: self.localized_language_name.clone(),
            extension_id: self.extension_id.clone(),
            vscode_translation_path,
        }
    }
}

/// Structured representation of a parsed VS Code `main.i18n.json` / `nls.bundle.<locale>.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParsedNlsBundle {
    /// Flat key -> message entries (for direct key lookup & backwards compatibility).
    pub flat: HashMap<String, String>,
    /// Section-scoped object maps (`contents["vs/editor/..."]["save"] = "Guardar {0}"`).
    pub sections: HashMap<String, HashMap<String, String>>,
    /// Section-scoped indexed arrays (`contents["vs/editor/..."][0] = "Guardar {0}"`).
    pub section_arrays: HashMap<String, Vec<String>>,
}

impl ParsedNlsBundle {
    pub fn entry_count(&self) -> usize {
        let sec_obj: usize = self.sections.values().map(HashMap::len).sum();
        let sec_arr: usize = self.section_arrays.values().map(Vec::len).sum();
        if sec_obj + sec_arr > 0 {
            sec_obj + sec_arr
        } else {
            self.flat.len()
        }
    }
}

#[derive(Debug, Default)]
struct LocaleCatalog {
    flat: HashMap<String, String>,
    sections: HashMap<String, HashMap<String, String>>,
    section_arrays: HashMap<String, Vec<String>>,
}

impl LocaleCatalog {
    fn merge_bundle(&mut self, bundle: ParsedNlsBundle) {
        for (k, v) in bundle.flat {
            self.flat.insert(k, v);
        }
        for (section, entries) in bundle.sections {
            let slot = self.sections.entry(section).or_default();
            for (k, v) in entries {
                slot.insert(k, v);
            }
        }
        for (section, arr) in bundle.section_arrays {
            self.section_arrays.insert(section, arr);
        }
    }

    fn lookup_section(&self, section: &str, key: &str) -> Option<&str> {
        if let Some(entries) = self.sections.get(section) {
            if let Some(msg) = entries.get(key) {
                return Some(msg.as_str());
            }
        }
        if let Some(arr) = self.section_arrays.get(section) {
            if let Ok(idx) = key.parse::<usize>() {
                if let Some(msg) = arr.get(idx) {
                    return Some(msg.as_str());
                }
            }
        }
        None
    }
}

#[derive(Debug, Default)]
struct LocalizerState {
    locale: String,
    fallback_chain: Vec<String>,
    /// Map from normalized locale tag (e.g. `"de"`, `"zh-tw"`, `"pt-br"`) to catalog.
    catalogs: HashMap<String, LocaleCatalog>,
    /// Registered compact language packs keyed by normalized `language_id`.
    language_packs: HashMap<String, RegisteredLanguagePack>,
    /// Full VS Code Marketplace language packs (`translations[]`) keyed by normalized `language_id`.
    marketplace_packs: HashMap<String, MarketplaceLanguagePack>,
}

/// Shared localization service resolving translated strings using VS Code `nls` / `l10n`
/// section-scoped keys, Marketplace language packs, and deterministic ICU MessageFormat.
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
                marketplace_packs: HashMap::new(),
            })),
        }
    }

    /// Return the active normalized locale tag (e.g. `"en"`, `"de"`, `"zh-tw"`, `"pt-br"`).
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

    /// Insert a single flat translation template for `locale`.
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
                .flat
                .insert(key.into(), message.into());
        }
    }

    /// Insert a section-scoped translation template (`contents[section][key] = message`).
    pub fn insert_section_translation(
        &self,
        locale: &str,
        section: impl Into<String>,
        key: impl Into<String>,
        message: impl Into<String>,
    ) {
        let norm_locale = normalize_locale_or_en(locale);
        if let Ok(mut guard) = self.state.write() {
            guard
                .catalogs
                .entry(norm_locale)
                .or_default()
                .sections
                .entry(section.into())
                .or_default()
                .insert(key.into(), message.into());
        }
    }

    /// Load a JSON nls translation bundle into `locale`'s catalog, preserving BOTH
    /// section-scoped keys (`contents["vs/..."]`) and flat keys.
    ///
    /// Supports:
    /// - Flat `{"key": "msg"}`
    /// - Object entries `{"key": {"message": "msg", "comment": [...]}}`
    /// - VS Code Marketplace `main.i18n.json` `{"contents": {"vs/...": {"key": "msg"}}}`
    /// - VS Code indexed `nls.bundle.<locale>.json` `{"contents": {"vs/...": ["msg0", "msg1"]}}`
    pub fn load_bundle_str(&self, locale: &str, json_str: &str) -> Result<usize, String> {
        let parsed = parse_nls_bundle_sections(json_str)?;
        let count = parsed.entry_count();
        let norm_locale = normalize_locale_or_en(locale);
        if let Ok(mut guard) = self.state.write() {
            guard
                .catalogs
                .entry(norm_locale)
                .or_default()
                .merge_bundle(parsed);
        }
        Ok(count)
    }

    /// Read and load a JSON nls translation bundle file from disk into `locale`'s catalog.
    pub fn load_bundle_file(&self, locale: &str, path: &Path) -> Result<usize, String> {
        let content = std::fs::read_to_string(path)
            .map_err(|e| format!("Failed to read nls bundle {}: {e}", path.display()))?;
        self.load_bundle_str(locale, &content)
    }

    /// Register a contributed compact language pack.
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

    /// Register a full VS Code Marketplace language pack (`ms-ceintl.vscode-language-pack-*`)
    /// with all its `translations[]` entries (`vscode` + individual extension bundles).
    pub fn register_marketplace_language_pack(&self, mut pack: MarketplaceLanguagePack) {
        let norm_id = normalize_locale_tag(&pack.language_id);
        if norm_id.is_empty() {
            return;
        }
        pack.language_id = norm_id.clone();
        let compact = pack.to_registered();
        if let Ok(mut guard) = self.state.write() {
            guard.language_packs.insert(norm_id.clone(), compact);
            guard.marketplace_packs.insert(norm_id, pack);
        }
    }

    /// Parse and register all `contributes.localizations` entries from an extension directory's
    /// `package.json`. Returns the number of language packs registered.
    pub fn register_language_pack_dir(&self, extension_root: &Path) -> Result<usize, String> {
        let manifest_path = extension_root.join("package.json");
        let raw = std::fs::read_to_string(&manifest_path)
            .map_err(|e| format!("Failed to read {}: {e}", manifest_path.display()))?;
        let packs = parse_language_pack_manifest(extension_root, &raw)?;
        let count = packs.len();
        for pack in packs {
            self.register_marketplace_language_pack(pack);
        }
        Ok(count)
    }

    /// Scan an extensions directory for installed VS Code language packs
    /// (e.g. `ms-ceintl.vscode-language-pack-pt-br-*`) and register all found localizations.
    pub fn discover_language_packs_in_dir(&self, extensions_dir: &Path) -> usize {
        let Ok(entries) = std::fs::read_dir(extensions_dir) else {
            return 0;
        };
        let mut dirs: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir() && p.join("package.json").is_file())
            .collect();
        dirs.sort();
        let mut total = 0;
        for dir in dirs {
            if let Ok(count) = self.register_language_pack_dir(&dir) {
                total += count;
            }
        }
        total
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

    /// Look up the translation file path contributed for a specific extension `extension_id`
    /// (e.g. `"vscode.git"`) using the active locale's fallback chain.
    pub fn resolve_extension_translation_path(&self, extension_id: &str) -> Option<PathBuf> {
        let guard = self.state.read().ok()?;
        for loc in &guard.fallback_chain {
            if let Some(pack) = guard.marketplace_packs.get(loc) {
                if let Some(tr) = pack
                    .translations
                    .iter()
                    .find(|t| t.id.eq_ignore_ascii_case(extension_id) && t.path.is_file())
                {
                    return Some(tr.path.clone());
                }
            }
        }
        None
    }

    /// Load `vscode` translation bundles (`main.i18n.json`, `nls.bundle.<locale>.json`, or
    /// `vscode.<locale>.json`) for every matching language pack in the active locale's fallback
    /// chain (`pt-br` -> `pt` -> `en`), returning the total number of entries loaded.
    pub fn activate_registered_pack_for_locale(&self) -> Result<usize, String> {
        let candidates: Vec<(String, PathBuf)> = {
            let Ok(guard) = self.state.read() else {
                return Ok(0);
            };
            let mut list = Vec::new();
            for loc in &guard.fallback_chain {
                if let Some(mpack) = guard.marketplace_packs.get(loc) {
                    for tr in &mpack.translations {
                        if tr.id.eq_ignore_ascii_case("vscode") {
                            list.push((loc.clone(), tr.path.clone()));
                        }
                    }
                    // Also pick up sibling `nls.bundle.<loc>.json` if present beside `main.i18n.json`.
                    let nls_bundle = mpack.root_dir.join(format!("nls.bundle.{loc}.json"));
                    if nls_bundle.is_file() && !list.iter().any(|(_, p)| p == &nls_bundle) {
                        list.push((loc.clone(), nls_bundle));
                    }
                } else if let Some(pack) = guard.language_packs.get(loc) {
                    if let Some(ref p) = pack.vscode_translation_path {
                        list.push((loc.clone(), p.clone()));
                    }
                }
            }
            list
        };

        let mut loaded_total = 0;
        for (loc, path) in candidates {
            if path.is_file() {
                loaded_total += self.load_bundle_file(&loc, &path)?;
            }
        }
        Ok(loaded_total)
    }

    /// Look up `key` across the active fallback chain, falling back to `default_message`, and
    /// substitute `{0}`, `{1}`, ... positional arguments.
    pub fn localize(&self, key: &str, default_message: &str, args: &[&str]) -> String {
        let template_owned = self.lookup_flat_template(key);
        let template = template_owned.as_deref().unwrap_or(default_message);
        format_nls_message(template, args)
    }

    /// Convenience helper when a message takes no positional placeholders.
    pub fn t(&self, key: &str, default_message: &str) -> String {
        self.localize(key, default_message, &[])
    }

    /// Look up a section-scoped VS Code key (`contents[section][key]`) across the active
    /// fallback chain, falling back to flat key `key`, then `default_message`, and substituting
    /// `{0}`, `{1}`, ... positional arguments.
    pub fn localize_in_section(
        &self,
        section: &str,
        key: &str,
        default_message: &str,
        args: &[&str],
    ) -> String {
        let template_owned = self
            .lookup_section_template(section, key)
            .or_else(|| self.lookup_flat_template(key));
        let template = template_owned.as_deref().unwrap_or(default_message);
        format_nls_message(template, args)
    }

    /// Look up a translation (optional `section` + `key`) and substitute positional (`[..]`)
    /// or named (`{"name": ...}`) placeholders via the verified [`icu::format_l10n_with_value`].
    pub fn localize_named(
        &self,
        section: Option<&str>,
        key: &str,
        default_message: &str,
        args: &Value,
    ) -> String {
        let template_owned = section
            .and_then(|s| self.lookup_section_template(s, key))
            .or_else(|| self.lookup_flat_template(key));
        let template = template_owned.as_deref().unwrap_or(default_message);
        icu::format_l10n_with_value(template, args)
    }

    /// Look up a translation (optional `section` + `key`) and evaluate it with the verified
    /// deterministic ICU MessageFormat engine (`plural`, `select`, `=N`, `offset`, `#`,
    /// apostrophe escaping, positional & named args). Falls back cleanly to `default_message`
    /// if a third-party language pack contains malformed ICU syntax.
    pub fn localize_icu(
        &self,
        section: Option<&str>,
        key: &str,
        default_message: &str,
        args: &Value,
    ) -> String {
        let locale = self.locale();
        if let Some(tpl) = section
            .and_then(|s| self.lookup_section_template(s, key))
            .or_else(|| self.lookup_flat_template(key))
        {
            if let Ok(rendered) = icu::format_icu_with_value(&tpl, &locale, args) {
                return rendered;
            }
        }
        icu::format_icu_with_value(default_message, &locale, args)
            .unwrap_or_else(|_| icu::format_l10n_with_value(default_message, args))
    }

    /// Resolve a built-in workbench chrome string from [`BUILTIN_CHROME_STRINGS`], checking:
    /// 1. RustCode flat key (`"menuBar.file"`) across `fallback_chain`
    /// 2. Official VS Code section-scoped key (`contents["vs/..."]["mFile"]`) across `fallback_chain`
    /// 3. Built-in English `default_en` (or `key` itself if unknown).
    pub fn chrome(&self, key: &str) -> String {
        self.chrome_fmt(key, &[])
    }

    /// Resolve and format a built-in chrome string with positional `{0}`, `{1}`, ... arguments.
    pub fn chrome_fmt(&self, key: &str, args: &[&str]) -> String {
        let Some(entry) = find_chrome_entry(key) else {
            return self.localize(key, key, args);
        };
        let template = self
            .lookup_chrome_template(entry)
            .unwrap_or_else(|| entry.default_en.to_string());
        format_nls_message(&template, args)
    }

    /// Resolve and evaluate a built-in chrome string using ICU MessageFormat (`plural`/`select`).
    pub fn chrome_icu(&self, key: &str, args: &Value) -> String {
        let Some(entry) = find_chrome_entry(key) else {
            return self.localize_icu(None, key, key, args);
        };
        let locale = self.locale();
        if let Some(tpl) = self.lookup_chrome_template(entry) {
            if let Ok(rendered) = icu::format_icu_with_value(&tpl, &locale, args) {
                return rendered;
            }
        }
        icu::format_icu_with_value(entry.default_en, &locale, args)
            .unwrap_or_else(|_| icu::format_l10n_with_value(entry.default_en, args))
    }

    fn lookup_chrome_template(&self, entry: &ChromeStringEntry) -> Option<String> {
        let guard = self.state.read().ok()?;
        for loc in &guard.fallback_chain {
            if let Some(catalog) = guard.catalogs.get(loc) {
                if let Some(msg) = catalog.flat.get(entry.key) {
                    return Some(msg.clone());
                }
                if let Some(msg) = catalog.lookup_section(entry.vscode_section, entry.vscode_key) {
                    return Some(msg.to_string());
                }
            }
        }
        None
    }

    fn lookup_flat_template(&self, key: &str) -> Option<String> {
        let guard = self.state.read().ok()?;
        for loc in &guard.fallback_chain {
            if let Some(catalog) = guard.catalogs.get(loc) {
                if let Some(msg) = catalog.flat.get(key) {
                    return Some(msg.clone());
                }
            }
        }
        None
    }

    fn lookup_section_template(&self, section: &str, key: &str) -> Option<String> {
        let guard = self.state.read().ok()?;
        for loc in &guard.fallback_chain {
            if let Some(catalog) = guard.catalogs.get(loc) {
                if let Some(msg) = catalog.lookup_section(section, key) {
                    return Some(msg.to_string());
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
    let without_modifier = without_encoding
        .split('@')
        .next()
        .unwrap_or(without_encoding);
    let normalized = without_modifier
        .trim()
        .replace('_', "-")
        .to_ascii_lowercase();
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

/// Build the VS Code locale fallback chain (e.g. `pt-br` -> `["pt-br", "pt", "en"]`,
/// `zh-tw` -> `["zh-tw", "zh", "en"]`).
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

/// Negotiate the best supported locale from `available` for `requested` using
/// [`locale_fallback_chain`] (e.g. `pt-br` -> `pt` -> `en`).
pub fn negotiate_locale(requested: &str, available: &[&str]) -> String {
    let norm_avail: Vec<String> = available
        .iter()
        .map(|s| normalize_locale_tag(s))
        .filter(|s| !s.is_empty())
        .collect();
    for candidate in locale_fallback_chain(requested) {
        if norm_avail.iter().any(|a| a == &candidate) {
            return candidate;
        }
    }
    "en".to_string()
}

/// Parse a VS Code language pack extension's `package.json` (`ms-ceintl.vscode-language-pack-*`)
/// reading `contributes.localizations[]` and safely resolving `translations[].path` beneath
/// `extension_root` (blocking `..` path traversal and absolute paths).
pub fn parse_language_pack_manifest(
    extension_root: &Path,
    package_json_str: &str,
) -> Result<Vec<MarketplaceLanguagePack>, String> {
    let clean = strip_json_comments(package_json_str);
    let value: Value = serde_json::from_str(&clean)
        .map_err(|e| format!("Invalid language pack package.json: {e}"))?;
    let publisher = value
        .get("publisher")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    let name = value
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("language-pack");
    let extension_id = format!("{publisher}.{name}").to_ascii_lowercase();

    let Some(localizations) = value
        .get("contributes")
        .and_then(|c| c.get("localizations"))
        .and_then(Value::as_array)
    else {
        return Ok(Vec::new());
    };

    let mut packs = Vec::new();
    for loc in localizations {
        let Some(raw_id) = loc.get("languageId").and_then(Value::as_str) else {
            continue;
        };
        let language_id = normalize_locale_tag(raw_id);
        if language_id.is_empty() {
            continue;
        }
        let language_name = loc
            .get("languageName")
            .and_then(Value::as_str)
            .unwrap_or(&language_id)
            .to_string();
        let localized_language_name = loc
            .get("localizedLanguageName")
            .and_then(Value::as_str)
            .unwrap_or(&language_name)
            .to_string();

        let mut translations = Vec::new();
        if let Some(arr) = loc.get("translations").and_then(Value::as_array) {
            for item in arr {
                let Some(id) = item.get("id").and_then(Value::as_str) else {
                    continue;
                };
                let Some(rel_path) = item.get("path").and_then(Value::as_str) else {
                    continue;
                };
                if let Some(safe_path) = resolve_safe_pack_path(extension_root, rel_path) {
                    translations.push(LanguagePackTranslation {
                        id: id.trim().to_string(),
                        path: safe_path,
                    });
                }
            }
        }

        packs.push(MarketplaceLanguagePack {
            language_id,
            language_name,
            localized_language_name,
            extension_id: extension_id.clone(),
            root_dir: extension_root.to_path_buf(),
            translations,
        });
    }
    Ok(packs)
}

fn resolve_safe_pack_path(root: &Path, rel: &str) -> Option<PathBuf> {
    let trimmed = rel.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return None;
    }
    let normalized = trimmed.replace('\\', "/");
    let stripped = normalized.trim_start_matches("./");
    let candidate = Path::new(stripped);
    if candidate.is_absolute() {
        return None;
    }
    let mut joined = root.to_path_buf();
    for comp in candidate.components() {
        match comp {
            Component::Normal(seg) => joined.push(seg),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    Some(joined)
}

/// Parse an nls JSON bundle into BOTH section-scoped tables (`contents["vs/..."]`) and a flat
/// fallback map.
pub fn parse_nls_bundle_sections(json_str: &str) -> Result<ParsedNlsBundle, String> {
    let clean = strip_json_comments(json_str);
    let value: Value = serde_json::from_str(&clean)
        .map_err(|e| format!("Invalid nls JSON bundle: {e}"))?;
    let Some(root) = value.as_object() else {
        return Err("nls bundle root must be a JSON object".to_string());
    };

    let mut out = ParsedNlsBundle::default();
    if let Some(Value::Object(sections)) = root.get("contents") {
        for (section, section_val) in sections {
            if let Some(entries) = section_val.as_object() {
                let sec_map = out.sections.entry(section.clone()).or_default();
                for (k, v) in entries {
                    if let Some(msg) = extract_nls_message(v) {
                        sec_map.insert(k.clone(), msg.clone());
                        // Also populate flat map for RustCode-namespaced sections or non-colliding keys.
                        if section.starts_with("rustcode/") || !out.flat.contains_key(k) {
                            out.flat.insert(k.clone(), msg);
                        }
                    }
                }
            } else if let Some(arr) = section_val.as_array() {
                let msgs: Vec<String> = arr
                    .iter()
                    .map(|v| extract_nls_message(v).unwrap_or_default())
                    .collect();
                out.section_arrays.insert(section.clone(), msgs);
            }
        }
    }
    for (key, val) in root {
        if key == "contents" || key == "version" {
            continue;
        }
        if let Some(msg) = extract_nls_message(val) {
            out.flat.insert(key.clone(), msg);
        }
    }
    Ok(out)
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
        Value::Object(map) => map
            .get("message")
            .and_then(Value::as_str)
            .map(ToString::to_string),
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
    use serde_json::json;
    use tempfile::tempdir;

    #[test]
    fn test_placeholder_formatting_single_pass() {
        assert_eq!(
            format_nls_message("{0} Errors, {1} Warnings", &["3", "5"]),
            "3 Errors, 5 Warnings"
        );
        assert_eq!(
            format_nls_message("A={0}, B={1}", &["{1}", "two"]),
            "A={1}, B=two"
        );
        assert_eq!(
            format_nls_message("Val={0} / {9}", &["ok"]),
            "Val=ok / {9}"
        );
    }

    #[test]
    fn test_locale_fallback_chain_and_negotiation() {
        assert_eq!(
            locale_fallback_chain("pt-BR"),
            vec!["pt-br", "pt", "en"]
        );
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

        assert_eq!(negotiate_locale("pt-BR", &["en", "pt", "de"]), "pt");
        assert_eq!(negotiate_locale("pt-BR", &["en", "pt", "pt-br"]), "pt-br");
        assert_eq!(negotiate_locale("ko-KR", &["en", "de"]), "en");
    }

    #[test]
    fn test_localizer_section_scoping_prevents_key_collisions() {
        let bundle = r#"{
            "contents": {
                "vs/editor/save": { "title": "Editor Save {0}" },
                "vs/scm/commit": { "title": "Commit Title {0}" },
                "vs/indexed": ["Zero", "One {0}"]
            }
        }"#;
        let loc = Localizer::new("es");
        let count = loc.load_bundle_str("es", bundle).unwrap();
        assert_eq!(count, 4);
        assert_eq!(
            loc.localize_in_section("vs/editor/save", "title", "Save", &["a.rs"]),
            "Editor Save a.rs"
        );
        assert_eq!(
            loc.localize_in_section("vs/scm/commit", "title", "Commit", &["main"]),
            "Commit Title main"
        );
        assert_eq!(
            loc.localize_in_section("vs/indexed", "1", "fallback", &["x"]),
            "One x"
        );
    }

    #[test]
    fn test_marketplace_language_pack_discovery_chrome_mapping_and_icu() {
        let tmp = tempdir().unwrap();
        let pack_root = tmp
            .path()
            .join("ms-ceintl.vscode-language-pack-pt-br-1.95.0");
        std::fs::create_dir_all(pack_root.join("translations/extensions")).unwrap();
        std::fs::write(
            pack_root.join("package.json"),
            r#"{
                "publisher": "ms-ceintl",
                "name": "vscode-language-pack-pt-br",
                "version": "1.95.0",
                "contributes": {
                    "localizations": [{
                        "languageId": "pt-br",
                        "languageName": "Portuguese (Brazil)",
                        "localizedLanguageName": "Português (Brasil)",
                        "translations": [
                            { "id": "vscode", "path": "./translations/main.i18n.json" },
                            { "id": "vscode.git", "path": "./translations/extensions/git.i18n.json" },
                            { "id": "evil.escape", "path": "../../etc/passwd" }
                        ]
                    }]
                }
            }"#,
        )
        .unwrap();
        std::fs::write(
            pack_root.join("translations/main.i18n.json"),
            r#"{
                "version": "1.0.0",
                "contents": {
                    "vs/platform/menubar/common/menubar": {
                        "mFile": "Arquivo",
                        "mEdit": "Editar"
                    },
                    "vs/workbench/contrib/workspace/browser/workspaceTrust": {
                        "restrictedMode": "Modo Restrito"
                    },
                    "vs/workbench/contrib/markers/browser/markers.contribution": {
                        "problemsCount": "{count, plural, =0 {Nenhum problema} one {# problema} other {# problemas}}"
                    }
                }
            }"#,
        )
        .unwrap();
        std::fs::write(
            pack_root.join("translations/extensions/git.i18n.json"),
            r#"{"contents":{"git":{"clone":"Clonar"}}}"#,
        )
        .unwrap();

        let loc = Localizer::new("pt-BR");
        assert_eq!(loc.discover_language_packs_in_dir(tmp.path()), 1);
        assert!(loc.resolve_extension_translation_path("vscode.git").is_some());
        assert!(loc.resolve_extension_translation_path("evil.escape").is_none());

        let loaded = loc.activate_registered_pack_for_locale().unwrap();
        assert_eq!(loaded, 4);

        // Marketplace section-scoped keys automatically localize RustCode chrome strings!
        assert_eq!(loc.chrome("menuBar.file"), "Arquivo");
        assert_eq!(loc.chrome("statusBar.restrictedMode"), "Modo Restrito");
        // Missing key falls back cleanly to built-in English catalog.
        assert_eq!(loc.chrome("menuBar.help"), "Help");

        // ICU MessageFormat via lifted `#![forbid(unsafe_code)]` engine.
        assert_eq!(
            loc.chrome_icu("statusBar.problemsCountIcu", &json!({"count": 0})),
            "Nenhum problema"
        );
        assert_eq!(
            loc.chrome_icu("statusBar.problemsCountIcu", &json!({"count": 1})),
            "1 problema"
        );
        assert_eq!(
            loc.chrome_icu("statusBar.problemsCountIcu", &json!({"count": 4})),
            "4 problemas"
        );

        // Russian CLDR plural categories + select + apostrophe escaping.
        let ru = Localizer::new("ru");
        let pat = "{gender, select, female {Она открыла} other {Открыто}} {n, plural, one {# файл} few {# файла} many {# файлов} other {# файла}} ''ok''";
        assert_eq!(
            ru.localize_icu(None, "k", pat, &json!({"gender": "female", "n": 3})),
            "Она открыла 3 файла 'ok'"
        );
        assert_eq!(
            ru.localize_icu(None, "k", pat, &json!({"gender": "other", "n": 11})),
            "Открыто 11 файлов 'ok'"
        );

        // Malformed translator ICU template gracefully falls back to default message.
        loc.insert_translation("pt-br", "broken.icu", "{count, plural, broken");
        assert_eq!(
            loc.localize_icu(
                None,
                "broken.icu",
                "{count, plural, one {# item} other {# items}}",
                &json!({"count": 2})
            ),
            "2 items"
        );
    }

    #[test]
    fn test_builtin_chrome_catalog_covers_all_required_domains_and_unique_keys() {
        let mut keys = std::collections::HashSet::new();
        for entry in BUILTIN_CHROME_STRINGS {
            assert!(keys.insert(entry.key), "duplicate chrome key {}", entry.key);
            assert!(!entry.default_en.is_empty());
        }
        let domains = chrome_domains();
        for required in [
            "menus",
            "activityBar",
            "statusBar",
            "explorer",
            "search",
            "scm",
            "debug",
            "terminal",
            "tasks",
            "testing",
            "notebooks",
            "extensions",
            "settings",
            "notifications",
            "welcome",
            "trust",
            "dialogs",
        ] {
            assert!(domains.contains(&required), "missing domain {required}");
        }
    }

    #[test]
    fn test_localizer_catalog_lookup_uses_fallback_chain() {
        let localizer = Localizer::new("zh-tw");
        localizer.insert_translation("zh", "menuBar.file", "文件");
        localizer.insert_translation("zh-tw", "menuBar.edit", "編輯");
        localizer.insert_translation("en", "menuBar.view", "View");

        assert_eq!(localizer.t("menuBar.edit", "Edit"), "編輯");
        assert_eq!(localizer.t("menuBar.file", "File"), "文件");
        assert_eq!(localizer.t("menuBar.view", "Fallback"), "View");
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
            localizer.localize(
                "statusBar.problemsSummary",
                "{0} Errors, {1} Warnings",
                &["1", "2"]
            ),
            "1 Fehler, 2 Warnungen"
        );
    }

    #[test]
    fn test_locale_resolution_precedence_cli_argv_os_en() {
        let tmp = tempdir().unwrap();
        let argv_path = tmp.path().join("argv.json");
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
    }

    #[test]
    fn test_language_pack_registration_and_activation() {
        let tmp = tempdir().unwrap();
        let bundle_path = tmp.path().join("vscode.de.json");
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
    }
}
