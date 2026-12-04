//! TextMate `.tmLanguage` (XML plist) and `.tmLanguage.json` grammar loader & tokenizer.
//!
//! Backed by the spec-compliant `vscode-textmate` engine in [`crate::syntax::tm_engine`]
//! (lifted from the `/rust-anything` gated port `textmate-engine-rs`: `1387/1387` exact diff,
//! 0 dropped, gate passed with zero loosened flags).

#![forbid(unsafe_code)]

use crate::syntax::scope::{Grammar, GrammarState, SyntaxScope, TokenSpan};
use crate::syntax::tm_engine::{CompiledTextMateGrammar, TextMateRepository};
use parking_lot::{Mutex, RwLock};
use serde::Deserialize;
use serde_json::Value;
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, OnceLock};

/// Global interner for runtime TextMate language IDs so `Grammar::language_id()`
/// satisfies `&'static str` without duplicate allocations across reloads.
fn intern_static_str(s: &str) -> &'static str {
    static INTERNER: OnceLock<Mutex<HashMap<String, &'static str>>> = OnceLock::new();
    let map = INTERNER.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = map.lock();
    if let Some(&existing) = guard.get(s) {
        return existing;
    }
    let leaked: &'static str = Box::leak(s.to_string().into_boxed_str());
    guard.insert(s.to_string(), leaked);
    leaked
}

/// Map a TextMate dotted scope name (or space-separated full scope stack) to `SyntaxScope`.
pub fn map_tm_scope_to_syntax_scope(tm_scope: &str) -> SyntaxScope {
    // Walk from innermost (most specific) scope to outermost
    for part in tm_scope.split_whitespace().rev() {
        if let Some(mapped) = map_single_tm_scope(part) {
            return mapped;
        }
    }
    SyntaxScope::Plain
}

fn map_single_tm_scope(scope: &str) -> Option<SyntaxScope> {
    let s = scope.trim();
    if s.is_empty() {
        return None;
    }
    if s.starts_with("comment.block.documentation") || s.starts_with("comment.line.documentation") {
        return Some(SyntaxScope::CommentDoc);
    }
    if s.starts_with("comment.line") {
        return Some(SyntaxScope::CommentLine);
    }
    if s.starts_with("comment.block") {
        return Some(SyntaxScope::CommentBlock);
    }
    if s.starts_with("comment") {
        return Some(SyntaxScope::Comment);
    }
    if s.starts_with("keyword.control") {
        return Some(SyntaxScope::KeywordControl);
    }
    if s.starts_with("keyword.operator") {
        return Some(SyntaxScope::KeywordOperator);
    }
    if s.starts_with("keyword.other") {
        return Some(SyntaxScope::KeywordOther);
    }
    if s.starts_with("keyword") {
        return Some(SyntaxScope::Keyword);
    }
    if s.starts_with("storage.type") {
        return Some(SyntaxScope::StorageType);
    }
    if s.starts_with("storage") {
        return Some(SyntaxScope::Keyword);
    }
    if s.starts_with("string.quoted") {
        return Some(SyntaxScope::StringQuoted);
    }
    if s.starts_with("string.template") || s.starts_with("string.regexp") {
        return Some(SyntaxScope::StringTemplate);
    }
    if s.starts_with("string") {
        return Some(SyntaxScope::String);
    }
    if s.starts_with("constant.numeric") {
        return Some(SyntaxScope::ConstantNumeric);
    }
    if s.starts_with("constant.language")
        || s.starts_with("constant.character.escape")
        || s.starts_with("constant")
    {
        return Some(SyntaxScope::ConstantLanguage);
    }
    if s.starts_with("entity.name.function") || s.starts_with("meta.function-call") {
        return Some(SyntaxScope::EntityNameFunction);
    }
    if s.starts_with("entity.name.type")
        || s.starts_with("entity.name.class")
        || s.starts_with("entity.name.struct")
        || s.starts_with("entity.name.enum")
        || s.starts_with("entity.name.trait")
        || s.starts_with("entity.name.interface")
        || s.starts_with("entity.name.namespace")
        || s.starts_with("entity.other.inherited-class")
    {
        return Some(SyntaxScope::EntityNameType);
    }
    if s.starts_with("entity.name.tag") || s.starts_with("entity.name.section") {
        return Some(SyntaxScope::Keyword);
    }
    if s.starts_with("entity.other.attribute-name")
        || s.starts_with("support.type.property-name")
        || s.starts_with("meta.object-literal.key")
    {
        return Some(SyntaxScope::Property);
    }
    if s.starts_with("support.function") {
        return Some(SyntaxScope::SupportFunction);
    }
    if s.starts_with("support.type") || s.starts_with("support.class") {
        return Some(SyntaxScope::Type);
    }
    if s.starts_with("support.constant") {
        return Some(SyntaxScope::ConstantLanguage);
    }
    if s.starts_with("variable.parameter") {
        return Some(SyntaxScope::VariableParameter);
    }
    if s.starts_with("variable.other.property") || s.starts_with("variable.other.member") {
        return Some(SyntaxScope::Property);
    }
    if s.starts_with("variable") {
        return Some(SyntaxScope::Variable);
    }
    if s.starts_with("punctuation.bracket")
        || s.starts_with("punctuation.section")
        || s.starts_with("punctuation.definition.block")
    {
        return Some(SyntaxScope::PunctuationBracket);
    }
    if s.starts_with("punctuation.delimiter")
        || s.starts_with("punctuation.separator")
        || s.starts_with("punctuation.terminator")
    {
        return Some(SyntaxScope::PunctuationDelimiter);
    }
    if s.starts_with("punctuation") {
        return Some(SyntaxScope::Punctuation);
    }
    if s.starts_with("markup.heading") || s.starts_with("markup.inserted") {
        return Some(SyntaxScope::MarkdownHeading);
    }
    if s.starts_with("markup.bold") || s.starts_with("markup.deleted") {
        return Some(SyntaxScope::MarkdownBold);
    }
    if s.starts_with("markup.italic") || s.starts_with("markup.changed") {
        return Some(SyntaxScope::MarkdownItalic);
    }
    if s.starts_with("markup.raw")
        || s.starts_with("markup.inline.raw")
        || s.starts_with("markup.fenced_code")
    {
        return Some(SyntaxScope::MarkdownCode);
    }
    if s.starts_with("markup.underline.link") {
        return Some(SyntaxScope::MarkdownLink);
    }
    if s.starts_with("markup.quote") {
        return Some(SyntaxScope::CommentBlock);
    }
    None
}

struct CompiledCache {
    repo_generation: u64,
    compiled: Arc<CompiledTextMateGrammar>,
}

/// Compiled TextMate grammar supporting `.tmLanguage` (XML plist) and `.tmLanguage.json`,
/// external `source.*` grammar includes, grammar injections (`injectTo`/`injectionSelector`),
/// capture sub-`patterns`, nested captures, `\G`, trailing `\n`, Oniguruma compatibility,
/// and scanner caching.
pub struct TextMateGrammar {
    lang_id: &'static str,
    lang_id_owned: String,
    numeric_id: u8,
    scope_name: String,
    display_name: String,
    extensions: Vec<String>,
    raw_json: Value,
    is_builtin: bool,
    injection_selector: Option<String>,
    inject_to: Vec<String>,
    repository: RwLock<Option<Arc<TextMateRepository>>>,
    compiled_cache: RwLock<CompiledCache>,
}

impl std::fmt::Debug for TextMateGrammar {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TextMateGrammar")
            .field("lang_id", &self.lang_id_owned)
            .field("scope_name", &self.scope_name)
            .field("is_builtin", &self.is_builtin)
            .field("rules_len", &self.compiled_cache.read().compiled.rules_len())
            .finish()
    }
}

impl TextMateGrammar {
    /// Parse a `.tmLanguage.json` string (user/extension grammar; takes precedence over `tree-sitter`).
    pub fn from_json_str(
        json_str: &str,
        language_id: &str,
        extensions: &[&str],
    ) -> Result<Self, String> {
        let raw: Value =
            serde_json::from_str(json_str).map_err(|e| format!("Invalid TextMate JSON: {e}"))?;
        if !raw.is_object() {
            return Err("Invalid TextMate JSON: root must be an object".to_string());
        }
        Self::compile_value(raw, language_id, extensions, 200, false, None)
    }

    /// Parse a built-in `.tmLanguage.json` string with an explicit numeric ID and optional shared
    /// [`TextMateRepository`]. Built-in grammars defer to `tree-sitter` where bundled.
    pub fn from_json_str_builtin(
        json_str: &str,
        language_id: &str,
        extensions: &[&str],
        numeric_id: u8,
        repo: Option<Arc<TextMateRepository>>,
    ) -> Result<Self, String> {
        let raw: Value =
            serde_json::from_str(json_str).map_err(|e| format!("Invalid TextMate JSON: {e}"))?;
        if !raw.is_object() {
            return Err("Invalid TextMate JSON: root must be an object".to_string());
        }
        Self::compile_value(raw, language_id, extensions, numeric_id, true, repo)
    }

    /// Parse an XML plist `.tmLanguage` string or bytes.
    pub fn from_plist_bytes(
        bytes: &[u8],
        language_id: &str,
        extensions: &[&str],
    ) -> Result<Self, String> {
        let value =
            plist::from_bytes::<plist::Value>(bytes).map_err(|e| format!("Invalid plist: {e}"))?;
        let json_val = plist_value_to_json(&value);
        if !json_val.is_object() {
            return Err("Invalid TextMate plist schema: root must be a dictionary".to_string());
        }
        Self::compile_value(json_val, language_id, extensions, 200, false, None)
    }

    /// Auto-detect XML plist vs JSON from content string and load grammar.
    pub fn from_str_auto(
        content: &str,
        language_id: &str,
        extensions: &[&str],
    ) -> Result<Self, String> {
        let trimmed = content.trim_start();
        if trimmed.starts_with('{') {
            Self::from_json_str(content, language_id, extensions)
        } else {
            Self::from_plist_bytes(content.as_bytes(), language_id, extensions)
        }
    }

    /// Load a `.tmLanguage` or `.tmLanguage.json` file from disk.
    pub fn from_file(
        path: &Path,
        language_id: &str,
        extensions: &[&str],
    ) -> Result<Self, String> {
        let bytes = std::fs::read(path)
            .map_err(|e| format!("Failed to read grammar {}: {e}", path.display()))?;
        let ext_lower = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();
        if ext_lower == "json" {
            let text = std::str::from_utf8(&bytes)
                .map_err(|e| format!("Non-UTF-8 JSON grammar {}: {e}", path.display()))?;
            Self::from_json_str(text, language_id, extensions)
        } else {
            let trimmed = bytes.iter().position(|b| !b.is_ascii_whitespace());
            if trimmed.is_some_and(|i| bytes[i] == b'{') {
                let text = std::str::from_utf8(&bytes)
                    .map_err(|e| format!("Non-UTF-8 JSON grammar {}: {e}", path.display()))?;
                Self::from_json_str(text, language_id, extensions)
            } else {
                Self::from_plist_bytes(&bytes, language_id, extensions)
            }
        }
    }

    /// Attach a shared [`TextMateRepository`] so external `source.*` includes and injections
    /// resolve dynamically across all grammars in a registry.
    pub fn attach_repository(&self, repo: Arc<TextMateRepository>) {
        let (gen_id, compiled) =
            CompiledTextMateGrammar::compile(&self.scope_name, &self.raw_json, Some(&repo));
        *self.repository.write() = Some(repo);
        *self.compiled_cache.write() = CompiledCache {
            repo_generation: gen_id,
            compiled: Arc::new(compiled),
        };
    }

    /// Return a builder-style copy attached to `repo`.
    pub fn with_repository(self, repo: Arc<TextMateRepository>) -> Self {
        self.attach_repository(repo);
        self
    }

    /// Create an isolated copy of this grammar attached to `repo` without mutating
    /// any shared instance (used when a registry injects into a built-in grammar).
    pub fn fork_with_repository(&self, repo: Arc<TextMateRepository>) -> Self {
        let (gen_id, compiled) =
            CompiledTextMateGrammar::compile(&self.scope_name, &self.raw_json, Some(&repo));
        Self {
            lang_id: self.lang_id,
            lang_id_owned: self.lang_id_owned.clone(),
            numeric_id: self.numeric_id,
            scope_name: self.scope_name.clone(),
            display_name: self.display_name.clone(),
            extensions: self.extensions.clone(),
            raw_json: self.raw_json.clone(),
            is_builtin: self.is_builtin,
            injection_selector: self.injection_selector.clone(),
            inject_to: self.inject_to.clone(),
            repository: RwLock::new(Some(repo)),
            compiled_cache: RwLock::new(CompiledCache {
                repo_generation: gen_id,
                compiled: Arc::new(compiled),
            }),
        }
    }

    pub fn scope_name(&self) -> &str {
        &self.scope_name
    }

    pub fn display_name(&self) -> &str {
        &self.display_name
    }

    pub fn language_id_str(&self) -> &str {
        &self.lang_id_owned
    }

    pub fn extensions(&self) -> &[String] {
        &self.extensions
    }

    pub fn raw_json(&self) -> &Value {
        &self.raw_json
    }

    pub fn is_builtin(&self) -> bool {
        self.is_builtin
    }

    pub fn injection_selector(&self) -> Option<&str> {
        self.injection_selector.as_deref()
    }

    pub fn inject_to(&self) -> &[String] {
        &self.inject_to
    }

    fn compile_value(
        raw: Value,
        language_id: &str,
        extensions: &[&str],
        numeric_id: u8,
        is_builtin: bool,
        repo: Option<Arc<TextMateRepository>>,
    ) -> Result<Self, String> {
        let obj = raw
            .as_object()
            .ok_or_else(|| "Invalid TextMate grammar: expected JSON object".to_string())?;
        let scope_name = obj
            .get("scopeName")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| format!("source.{language_id}"));
        let display_name = obj
            .get("name")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| language_id.to_string());
        let mut exts: Vec<String> = extensions
            .iter()
            .map(|s| s.trim_start_matches('.').to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect();
        if exts.is_empty() {
            if let Some(ft) = obj.get("fileTypes").and_then(Value::as_array) {
                exts = ft
                    .iter()
                    .filter_map(Value::as_str)
                    .map(|s| s.trim_start_matches('.').to_ascii_lowercase())
                    .filter(|s| !s.is_empty())
                    .collect();
            }
        }
        let injection_selector = obj
            .get("injectionSelector")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(ToString::to_string);
        let inject_to = obj
            .get("injectTo")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(ToString::to_string))
                    .collect()
            })
            .unwrap_or_default();

        let (gen_id, compiled) =
            CompiledTextMateGrammar::compile(&scope_name, &raw, repo.as_deref());

        Ok(Self {
            lang_id: intern_static_str(language_id),
            lang_id_owned: language_id.to_string(),
            numeric_id,
            scope_name,
            display_name,
            extensions: exts,
            raw_json: raw,
            is_builtin,
            injection_selector,
            inject_to,
            repository: RwLock::new(repo),
            compiled_cache: RwLock::new(CompiledCache {
                repo_generation: gen_id,
                compiled: Arc::new(compiled),
            }),
        })
    }

    fn current_compiled(&self) -> Arc<CompiledTextMateGrammar> {
        let repo_opt = self.repository.read().clone();
        if let Some(repo) = repo_opt {
            let latest_gen = repo.generation();
            {
                let cache = self.compiled_cache.read();
                if cache.repo_generation == latest_gen {
                    return Arc::clone(&cache.compiled);
                }
            }
            let (gen_id, compiled) =
                CompiledTextMateGrammar::compile(&self.scope_name, &self.raw_json, Some(&repo));
            let arc = Arc::new(compiled);
            *self.compiled_cache.write() = CompiledCache {
                repo_generation: gen_id,
                compiled: Arc::clone(&arc),
            };
            return arc;
        }
        Arc::clone(&self.compiled_cache.read().compiled)
    }
}

impl Grammar for TextMateGrammar {
    fn language_id(&self) -> &'static str {
        self.lang_id
    }

    fn numeric_id(&self) -> u8 {
        self.numeric_id
    }

    fn file_extensions(&self) -> &'static [&'static str] {
        &[]
    }

    fn dynamic_file_extensions(&self) -> Vec<String> {
        self.extensions.clone()
    }

    fn scope_name(&self) -> Option<&str> {
        Some(&self.scope_name)
    }

    fn is_textmate(&self) -> bool {
        true
    }

    fn prefer_over_tree_sitter(&self) -> bool {
        !self.is_builtin
    }

    fn tokenize_line(
        &self,
        line: &str,
        state: Option<&GrammarState>,
    ) -> (Vec<TokenSpan>, Option<GrammarState>) {
        let prev_frames = match state {
            Some(GrammarState::TextMate(frames)) => Some(frames.as_slice()),
            _ => None,
        };
        let compiled = self.current_compiled();
        let (tokens, next_frames) = compiled.tokenize_line_with_first_line(
            line,
            prev_frames,
            self.numeric_id,
            prev_frames.is_none(),
        );
        let next_state = next_frames.map(GrammarState::TextMate);
        (tokens, next_state)
    }

    fn tokenize_line_at(
        &self,
        line_idx: usize,
        line: &str,
        state: Option<&GrammarState>,
    ) -> (Vec<TokenSpan>, Option<GrammarState>) {
        let prev_frames = match state {
            Some(GrammarState::TextMate(frames)) => Some(frames.as_slice()),
            _ => None,
        };
        let compiled = self.current_compiled();
        let (tokens, next_frames) = compiled.tokenize_line_with_first_line(
            line,
            prev_frames,
            self.numeric_id,
            line_idx == 0,
        );
        let next_state = next_frames.map(GrammarState::TextMate);
        (tokens, next_state)
    }
}

fn plist_value_to_json(val: &plist::Value) -> Value {
    match val {
        plist::Value::Array(arr) => Value::Array(arr.iter().map(plist_value_to_json).collect()),
        plist::Value::Dictionary(dict) => {
            let mut map = serde_json::Map::new();
            for (k, v) in dict {
                map.insert(k.clone(), plist_value_to_json(v));
            }
            Value::Object(map)
        }
        plist::Value::Boolean(b) => Value::Bool(*b),
        plist::Value::Integer(i) => {
            if let Some(n) = i.as_signed() {
                Value::Number(n.into())
            } else if let Some(u) = i.as_unsigned() {
                Value::Number(u.into())
            } else {
                Value::Null
            }
        }
        plist::Value::Real(r) => serde_json::Number::from_f64(*r)
            .map(Value::Number)
            .unwrap_or(Value::Null),
        plist::Value::String(s) => Value::String(s.clone()),
        plist::Value::Data(d) => Value::String(String::from_utf8_lossy(d).into_owned()),
        plist::Value::Date(d) => Value::String(d.to_xml_format()),
        plist::Value::Uid(u) => Value::Number(u.get().into()),
        _ => Value::Null,
    }
}

/// Extension grammar contribution entry matching `package.json` `contributes.grammars`.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GrammarContribution {
    pub language: Option<String>,
    pub scope_name: String,
    pub path: String,
}

/// Load a TextMate grammar from an extension bundle's `contributes.grammars` entry.
pub fn load_textmate_contribution(
    extension_root: &Path,
    contrib: &GrammarContribution,
    extensions: &[&str],
) -> Result<Arc<TextMateGrammar>, String> {
    let raw_rel = contrib.path.trim();
    if raw_rel.is_empty() || raw_rel.contains('\0') {
        return Err("Invalid empty or malformed TextMate grammar path".to_string());
    }
    if raw_rel.starts_with('/') || raw_rel.starts_with('\\') {
        return Err(format!(
            "TextMate grammar path '{}' must be relative to extension root",
            contrib.path
        ));
    }
    let rel_path = Path::new(raw_rel);
    if rel_path.is_absolute() {
        return Err(format!(
            "TextMate grammar path '{}' must not be absolute",
            contrib.path
        ));
    }
    for comp in rel_path.components() {
        match comp {
            std::path::Component::ParentDir
            | std::path::Component::RootDir
            | std::path::Component::Prefix(_) => {
                return Err(format!(
                    "TextMate grammar path '{}' escapes extension root",
                    contrib.path
                ));
            }
            std::path::Component::CurDir | std::path::Component::Normal(_) => {}
        }
    }
    if raw_rel.split(['/', '\\']).any(|seg| seg == "..")
        || raw_rel
            .as_bytes()
            .get(1)
            .is_some_and(|&b| b == b':' && raw_rel.as_bytes()[0].is_ascii_alphabetic())
    {
        return Err(format!(
            "TextMate grammar path '{}' escapes extension root",
            contrib.path
        ));
    }

    let canon_root = std::fs::canonicalize(extension_root).map_err(|e| {
        format!(
            "Failed to canonicalize extension root {}: {e}",
            extension_root.display()
        )
    })?;
    let joined = extension_root.join(rel_path);
    let canon_target = std::fs::canonicalize(&joined).map_err(|e| {
        format!(
            "Failed to resolve grammar path {}: {e}",
            joined.display()
        )
    })?;
    if !canon_target.starts_with(&canon_root) {
        return Err(format!(
            "TextMate grammar path '{}' escapes extension root '{}'",
            contrib.path,
            extension_root.display()
        ));
    }

    let lang_id = contrib.language.as_deref().unwrap_or_else(|| {
        contrib
            .scope_name
            .rsplit('.')
            .next()
            .unwrap_or("plaintext")
    });
    let tm = TextMateGrammar::from_file(&canon_target, lang_id, extensions)?;
    Ok(Arc::new(tm))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::syntax::tm_engine::{
        match_injection_selector, substitute_backreferences, transform_onig_pattern,
    };

    #[test]
    fn test_textmate_json_and_xml_plist_loading_and_tokenization() {
        let json_grammar = r##"{
            "name": "DemoLang",
            "scopeName": "source.demolang",
            "fileTypes": ["demo"],
            "patterns": [
                { "include": "#comments" },
                { "include": "#strings" },
                {
                    "match": "\\b(fn|let|return|if|else)\\b",
                    "name": "keyword.control.demolang"
                },
                {
                    "match": "\\b([a-zA-Z_][a-zA-Z0-9_]*)\\s*(?=\\()",
                    "captures": {
                        "1": { "name": "entity.name.function.demolang" }
                    }
                }
            ],
            "repository": {
                "comments": {
                    "patterns": [
                        {
                            "match": "//.*$",
                            "name": "comment.line.double-slash.demolang"
                        },
                        {
                            "begin": "/\\*",
                            "end": "\\*/",
                            "name": "comment.block.demolang"
                        }
                    ]
                },
                "strings": {
                    "begin": "\"",
                    "end": "\"",
                    "name": "string.quoted.double.demolang",
                    "patterns": [
                        { "match": "\\\\.", "name": "constant.character.escape.demolang" }
                    ]
                }
            }
        }"##;

        let tm = TextMateGrammar::from_json_str(json_grammar, "demolang", &["demo"]).unwrap();
        assert_eq!(tm.language_id(), "demolang");
        assert_eq!(tm.dynamic_file_extensions(), vec!["demo"]);
        assert!(tm.prefer_over_tree_sitter());

        let line0 = "fn compute() { let s = \"hi\\n\"; /* open";
        let (t0, st0) = tm.tokenize_line(line0, None);
        assert!(t0.iter().any(|t| t.scope == SyntaxScope::KeywordControl && &line0[t.start..t.end] == "fn"));
        assert!(t0.iter().any(|t| t.scope == SyntaxScope::EntityNameFunction && &line0[t.start..t.end] == "compute"));
        assert!(t0.iter().any(|t| t.scope == SyntaxScope::StringQuoted));
        assert!(t0.iter().any(|t| t.scope == SyntaxScope::CommentBlock));
        // Full scope stack includes root scopeName + rule scope
        let fn_tok = t0.iter().find(|t| &line0[t.start..t.end] == "fn").unwrap();
        assert_eq!(
            fn_tok.tm_scope.as_deref(),
            Some("source.demolang keyword.control.demolang")
        );
        assert!(st0.is_some());

        let line1 = "still in comment";
        let (t1, st1) = tm.tokenize_line(line1, st0.as_ref());
        assert_eq!(t1.len(), 1);
        assert_eq!(t1[0].scope, SyntaxScope::CommentBlock);
        assert!(st1.is_some());

        let line2 = "end */ return 1;";
        let (t2, st2) = tm.tokenize_line(line2, st1.as_ref());
        assert!(st2.is_none());
        assert_eq!(t2[0].scope, SyntaxScope::CommentBlock);
        assert!(t2.iter().any(|t| t.scope == SyntaxScope::KeywordControl && &line2[t.start..t.end] == "return"));

        // XML plist .tmLanguage format
        let plist_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>name</key>
    <string>PlistLang</string>
    <key>scopeName</key>
    <string>source.plistlang</string>
    <key>patterns</key>
    <array>
        <dict>
            <key>match</key>
            <string>#.*$</string>
            <key>name</key>
            <string>comment.line.number-sign.plistlang</string>
        </dict>
        <dict>
            <key>match</key>
            <string>\b(def|class)\b</string>
            <key>name</key>
            <string>keyword.control.plistlang</string>
        </dict>
    </array>
</dict>
</plist>"#;
        let plist_tm =
            TextMateGrammar::from_plist_bytes(plist_xml.as_bytes(), "plistlang", &["plg"]).unwrap();
        let (pt, _) = plist_tm.tokenize_line("def greet # comment", None);
        assert!(pt.iter().any(|t| t.scope == SyntaxScope::KeywordControl));
        assert!(pt.iter().any(|t| t.scope == SyntaxScope::CommentLine));
    }

    #[test]
    fn test_textmate_capture_subpatterns_nested_external_includes_and_injections() {
        let repo = Arc::new(TextMateRepository::new());

        let css_raw: Value = serde_json::from_str(
            r##"{
                "scopeName": "source.css.mini",
                "patterns": [
                    { "match": "\\b(color|margin)\\b", "name": "support.type.property-name.css" },
                    { "match": "#[[:xdigit:]]{3,6}", "name": "constant.other.color.css" }
                ]
            }"##,
        )
        .unwrap();
        repo.register_grammar("source.css.mini", css_raw);

        let todo_inj: Value = serde_json::from_str(
            r#"{
                "scopeName": "text.todo.inj",
                "injectTo": ["text.html.mini"],
                "injectionSelector": "L:comment - string",
                "patterns": [
                    { "match": "\\b(TODO|FIXME)\\b", "name": "keyword.other.todo" }
                ]
            }"#,
        )
        .unwrap();
        repo.register_grammar("text.todo.inj", todo_inj);

        let html_json = r#"{
            "scopeName": "text.html.mini",
            "patterns": [
                { "begin": "<!--", "end": "-->", "name": "comment.block.html" },
                {
                    "begin": "<style>",
                    "end": "</style>",
                    "name": "meta.embedded.block.css",
                    "beginCaptures": { "0": { "name": "entity.name.tag.style.html" } },
                    "endCaptures": { "0": { "name": "entity.name.tag.style.html" } },
                    "contentName": "source.css.mini",
                    "patterns": [{ "include": "source.css.mini" }]
                },
                {
                    "match": "(fn)\\s+(([a-z_]+)\\(([^)]*)\\))",
                    "name": "meta.function.mini",
                    "captures": {
                        "1": { "name": "keyword.other.fn" },
                        "2": { "name": "meta.sig" },
                        "3": { "name": "entity.name.function" },
                        "4": {
                            "name": "meta.params",
                            "patterns": [
                                { "match": "\\b(int|str)\\b", "name": "storage.type" },
                                { "match": "[a-z_]+", "name": "variable.parameter" }
                            ]
                        }
                    }
                }
            ]
        }"#;

        let tm = TextMateGrammar::from_json_str(html_json, "htmlmini", &[])
            .unwrap()
            .with_repository(Arc::clone(&repo));

        // 1. Capture sub-patterns + nested captures
        let fn_line = "fn add(int x, str y)";
        let (fn_toks, _) = tm.tokenize_line(fn_line, None);
        assert!(fn_toks.iter().any(|t| {
            &fn_line[t.start..t.end] == "add"
                && t.tm_scope
                    .as_deref()
                    .is_some_and(|s| s.contains("meta.sig") && s.contains("entity.name.function"))
        }));
        assert!(fn_toks.iter().any(|t| {
            &fn_line[t.start..t.end] == "int"
                && t.tm_scope
                    .as_deref()
                    .is_some_and(|s| s.contains("meta.params") && s.contains("storage.type"))
        }));
        assert!(fn_toks.iter().any(|t| {
            &fn_line[t.start..t.end] == "x"
                && t.tm_scope
                    .as_deref()
                    .is_some_and(|s| s.contains("variable.parameter"))
        }));

        // 2. External grammar include (`source.css.mini`) with POSIX `[:xdigit:]`
        let (_, st0) = tm.tokenize_line("<style>", None);
        assert!(st0.is_some());
        let css_line = "  color: #ff00aa;";
        let (css_toks, st1) = tm.tokenize_line(css_line, st0.as_ref());
        assert!(st1.is_some());
        assert!(css_toks.iter().any(|t| {
            &css_line[t.start..t.end] == "color" && t.scope == SyntaxScope::Property
        }));
        assert!(css_toks.iter().any(|t| {
            &css_line[t.start..t.end] == "#ff00aa" && t.scope == SyntaxScope::ConstantLanguage
        }));
        let (_, st2) = tm.tokenize_line("</style>", st1.as_ref());
        assert!(st2.is_none());

        // 3. External grammar injection (`L:comment - string`)
        let inj_line = "<!-- TODO: verify -->";
        let (inj_toks, _) = tm.tokenize_line(inj_line, None);
        assert!(inj_toks.iter().any(|t| {
            &inj_line[t.start..t.end] == "TODO"
                && t.tm_scope
                    .as_deref()
                    .is_some_and(|s| s.contains("keyword.other.todo"))
        }));
    }

    #[test]
    fn test_textmate_malformed_regex_and_self_include_safe() {
        let bad_json = r#"{
            "scopeName": "source.bad",
            "patterns": [
                { "match": "(unclosed[", "name": "keyword.control" },
                { "include": "$self" },
                { "match": "(?<=\\w)\\w+", "name": "variable.other" }
            ]
        }"#;
        let tm = TextMateGrammar::from_json_str(bad_json, "bad", &[]).unwrap();
        let (tokens, state) = tm.tokenize_line("hello world", None);
        assert!(state.is_none());
        for t in &tokens {
            assert!(t.start < t.end && t.end <= "hello world".len());
        }
    }

    #[test]
    fn test_textmate_while_continuation_anchor_g_and_backreferences() {
        let json = r#"{
            "scopeName": "source.heredoc",
            "patterns": [
                {
                    "begin": "<<(\\w+)",
                    "end": "^\\1$",
                    "name": "string.unquoted.heredoc",
                    "patterns": [
                        { "match": "\\G\\s*first", "name": "keyword.control.first" }
                    ]
                },
                {
                    "begin": "^>",
                    "while": "^>",
                    "name": "comment.block.quote"
                }
            ]
        }"#;
        let tm = TextMateGrammar::from_json_str(json, "heredoc", &[]).unwrap();
        let (t0, s0) = tm.tokenize_line("<<EOF first", None);
        assert!(s0.is_some());
        assert!(t0.iter().any(|t| t.scope == SyntaxScope::KeywordControl));
        let (t1, s1) = tm.tokenize_line("first body line", s0.as_ref());
        // `\G` must NOT match on the next line!
        assert!(!t1.iter().any(|t| t.scope == SyntaxScope::KeywordControl));
        assert_eq!(t1[0].scope, SyntaxScope::String);
        assert!(s1.is_some());
        let (_, s2) = tm.tokenize_line("EOF", s1.as_ref());
        assert!(s2.is_none());

        // While continuation
        let (_, w0) = tm.tokenize_line("> quoted 1", None);
        assert!(w0.is_some());
        let (wt1, w1) = tm.tokenize_line("> quoted 2", w0.as_ref());
        assert_eq!(wt1[0].scope, SyntaxScope::CommentBlock);
        assert!(w1.is_some());
        let (_, w2) = tm.tokenize_line("normal text", w1.as_ref());
        assert!(w2.is_none());

        // Multi-digit & escaped backreference unit assertions
        let caps: Vec<String> = (0..12).map(|i| format!("cap{i}+")).collect();
        assert_eq!(
            substitute_backreferences(r"\\1 \1 \\\2 \11", &caps),
            r"\\1 cap1\+ \\cap2\+ cap11\+"
        );
        assert_eq!(
            transform_onig_pattern(r"\A\G[[:alpha:]]+\z", false, false),
            r"(?!)(?!)[A-Za-z]+$(?!\n)(?<!\n)"
        );
        assert_eq!(
            transform_onig_pattern("(?x)[[:alpha:] #] # comment\nfoo", true, true),
            "[A-Za-z #]foo"
        );
        assert_eq!(
            transform_onig_pattern("(?x)[]a #] [^]b #] # trailing", true, true),
            "[]a #][^]b #]"
        );
        assert_eq!(
            match_injection_selector("L:source.js - string", &["source.js".into(), "comment.line".into()]),
            Some(-1)
        );
    }

    #[test]
    fn test_textmate_start_of_doc_anchor_only_matches_line_zero() {
        let tm = TextMateGrammar::from_json_str(
            r##"{
                "scopeName": "source.shebangtest",
                "patterns": [
                    { "match": "\\A#!.*$", "name": "comment.line.number-sign.shebang" },
                    { "match": "#.*$", "name": "comment.line.number-sign" }
                ]
            }"##,
            "shebangtest",
            &["shb"],
        )
        .unwrap();

        let (t0, s0) = tm.tokenize_line_at(0, "#!/usr/bin/env sh", None);
        assert!(s0.is_none(), "stack returns to root after line 0");
        assert!(
            t0.iter().any(|t| t
                .tm_scope
                .as_deref()
                .is_some_and(|s| s.contains("comment.line.number-sign.shebang"))),
            "expected \\A shebang rule to match line 0, got {t0:?}"
        );

        let (t1, _) = tm.tokenize_line_at(1, "#!/usr/bin/env sh", s0.as_ref());
        assert!(
            t1.iter().all(|t| !t
                .tm_scope
                .as_deref()
                .is_some_and(|s| s.contains("comment.line.number-sign.shebang"))),
            "expected \\A shebang rule NOT to match line 1 even with root state, got {t1:?}"
        );
        assert!(
            t1.iter().any(|t| t
                .tm_scope
                .as_deref()
                .is_some_and(|s| s.ends_with("comment.line.number-sign"))),
            "expected regular comment rule on line 1, got {t1:?}"
        );
    }

    #[test]
    fn test_load_textmate_contribution_enforces_extension_root_containment() {
        let base_dir = std::env::temp_dir().join(format!(
            "rustcode_tm_contain_{}",
            uuid::Uuid::new_v4().simple()
        ));
        let ext_root = base_dir.join("ext");
        let syntaxes_dir = ext_root.join("syntaxes");
        std::fs::create_dir_all(&syntaxes_dir).unwrap();

        let grammar_json = r#"{
            "scopeName": "source.demo",
            "patterns": [{ "match": "\\bfn\\b", "name": "keyword.control.demo" }]
        }"#;
        let inside_file = syntaxes_dir.join("demo.tmLanguage.json");
        let outside_file = base_dir.join("outside.tmLanguage.json");
        std::fs::write(&inside_file, grammar_json).unwrap();
        std::fs::write(&outside_file, grammar_json).unwrap();

        let ok_contrib = GrammarContribution {
            language: Some("demo".to_string()),
            scope_name: "source.demo".to_string(),
            path: "./syntaxes/demo.tmLanguage.json".to_string(),
        };
        assert!(load_textmate_contribution(&ext_root, &ok_contrib, &["demo"]).is_ok());

        for bad_path in [
            "../outside.tmLanguage.json",
            "./../outside.tmLanguage.json",
            "syntaxes/../../outside.tmLanguage.json",
            "..\\outside.tmLanguage.json",
            outside_file.to_string_lossy().as_ref(),
            "/etc/passwd",
        ] {
            let bad_contrib = GrammarContribution {
                language: Some("demo".to_string()),
                scope_name: "source.demo".to_string(),
                path: bad_path.to_string(),
            };
            let res = load_textmate_contribution(&ext_root, &bad_contrib, &["demo"]);
            assert!(
                res.is_err(),
                "expected traversal/absolute path '{bad_path}' to be rejected"
            );
        }

        let _ = std::fs::remove_dir_all(&base_dir);
    }
}
