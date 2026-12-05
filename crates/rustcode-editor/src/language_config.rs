//! Spec-compliant VS Code `language-configuration.json` loader, indentation/on-enter rules
//! engine, auto-closing (`notIn`, `autoCloseBefore`), folding markers, `colorizedBracketPairs`,
//! `wordPattern`, and 58-language built-in registry.
//!
//! Pure-logic rules engine lifted from the `/rust-anything` gated port (`lang-config-engine-rs`):
//! - `rust-anything diff`: **2303/2303** exact matches (0 dropped, 97% coverage, 1.6x size)
//! - `rust-anything gate`: **PASSED** (0 loosened flags, `#![forbid(unsafe_code)]`)

#![forbid(unsafe_code)]

use crate::snippets::strip_jsonc_comments_and_trailing_commas;
use crate::view::comments::CommentConfig;
use fancy_regex::Regex;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::path::Path;
use std::sync::OnceLock;

/// Default VS Code `autoCloseBefore` character set when omitted from `language-configuration.json`.
pub const DEFAULT_AUTO_CLOSE_BEFORE: &str = ";:.,=}])> \n\t";

const BUILTIN_LANGUAGE_CONFIGS_JSON: &str =
    include_str!("../../../resources/default-grammars/language-configurations.json");

/// Deserialize either a plain regex string `"^foo$"` or a VS Code regex object
/// `{ "pattern": "^foo$", "flags": "i" }` into a `fancy-regex`-compatible pattern string.
fn deserialize_regex_pattern<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let val = Value::deserialize(deserializer)?;
    value_to_regex_string(&val)
        .ok_or_else(|| serde::de::Error::custom("Expected regex string or { pattern, flags } object"))
}

fn deserialize_opt_regex_pattern<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    let val = Option::<Value>::deserialize(deserializer)?;
    Ok(val.and_then(|v| value_to_regex_string(&v)))
}

fn value_to_regex_string(val: &Value) -> Option<String> {
    match val {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Object(map) => {
            let pat = map.get("pattern").and_then(Value::as_str)?;
            if pat.is_empty() {
                return None;
            }
            let flags = map.get("flags").and_then(Value::as_str).unwrap_or("");
            let mut inline = String::new();
            for ch in flags.chars() {
                if matches!(ch, 'i' | 'm' | 's') && !inline.contains(ch) {
                    inline.push(ch);
                }
            }
            if inline.is_empty() {
                Some(pat.to_string())
            } else {
                Some(format!("(?{inline}){pat}"))
            }
        }
        _ => None,
    }
}

fn js_ascii_classes(pat: &str) -> String {
    let mut out = String::with_capacity(pat.len());
    let bytes = pat.as_bytes();
    let len = bytes.len();
    let mut in_class = false;
    let mut i = 0;
    while i < len {
        let b = bytes[i];
        if b == b'\\' && i + 1 < len {
            let nxt = pat[i + 1..].chars().next().unwrap_or('\0');
            match nxt {
                'w' => out.push_str(if in_class { "A-Za-z0-9_" } else { "[A-Za-z0-9_]" }),
                'W' if !in_class => out.push_str("[^A-Za-z0-9_]"),
                'd' => out.push_str(if in_class { "0-9" } else { "[0-9]" }),
                'D' if !in_class => out.push_str("[^0-9]"),
                _ => {
                    out.push('\\');
                    out.push(nxt);
                }
            }
            i += 1 + nxt.len_utf8();
            continue;
        }
        if b == b'[' && !in_class {
            in_class = true;
        } else if b == b']' && in_class {
            in_class = false;
        }
        let ch = pat[i..].chars().next().unwrap_or('\0');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn compile_lc_regex(pat: &str) -> Option<Regex> {
    if pat.is_empty() {
        return None;
    }
    Regex::new(&js_ascii_classes(pat)).ok()
}

fn matches_lc_regex(pat: Option<&str>, text: &str) -> bool {
    pat.and_then(compile_lc_regex)
        .is_some_and(|re| re.is_match(text).unwrap_or(false))
}

fn leading_whitespace(line: &str) -> &str {
    let end = line
        .bytes()
        .take_while(|&b| b == b' ' || b == b'\t')
        .count();
    &line[..end]
}

fn outdent_once(indent: &str, indent_unit: &str) -> String {
    if indent.is_empty() {
        return String::new();
    }
    if !indent_unit.is_empty() {
        if let Some(stripped) = indent.strip_suffix(indent_unit) {
            return stripped.to_string();
        }
    }
    if let Some(stripped) = indent.strip_suffix('\t') {
        return stripped.to_string();
    }
    let unit_width = if indent_unit.is_empty() {
        4
    } else {
        indent_unit.chars().count()
    };
    let mut remove = 0usize;
    let bytes = indent.as_bytes();
    while remove < unit_width && remove < bytes.len() && bytes[bytes.len() - 1 - remove] == b' ' {
        remove += 1;
    }
    indent[..bytes.len() - remove].to_string()
}

fn apply_remove_text(indent: &str, remove_count: usize) -> String {
    if remove_count == 0 {
        return indent.to_string();
    }
    let char_count = indent.chars().count();
    if remove_count >= char_count {
        return String::new();
    }
    indent.chars().take(char_count - remove_count).collect()
}

fn scope_matches_not_in(token_context: &str, not_in_entry: &str) -> bool {
    if token_context.is_empty() || not_in_entry.is_empty() {
        return false;
    }
    let target = not_in_entry.to_ascii_lowercase();
    let ctx_lower = token_context.to_ascii_lowercase();
    for part in ctx_lower.split_whitespace() {
        if part == target
            || (part.len() > target.len()
                && part.starts_with(&target)
                && part.as_bytes()[target.len()] == b'.')
        {
            return true;
        }
        if target == "regex" && (part == "string.regexp" || part.starts_with("string.regexp.")) {
            return true;
        }
    }
    false
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommentRule {
    #[serde(rename = "lineComment", default)]
    pub line_comment: Option<String>,
    #[serde(rename = "blockComment", default)]
    pub block_comment: Option<[String; 2]>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AutoClosingPair {
    pub open: String,
    pub close: String,
    #[serde(rename = "notIn", default)]
    pub not_in: Vec<String>,
}

impl<'de> Deserialize<'de> for AutoClosingPair {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let val = Value::deserialize(deserializer)?;
        match val {
            Value::Array(arr) if arr.len() >= 2 => Ok(Self {
                open: arr[0].as_str().unwrap_or("").to_string(),
                close: arr[1].as_str().unwrap_or("").to_string(),
                not_in: Vec::new(),
            }),
            Value::Object(map) => {
                let open = map
                    .get("open")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let close = map
                    .get("close")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let not_in = map
                    .get("notIn")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|x| x.as_str().map(ToString::to_string))
                            .collect()
                    })
                    .unwrap_or_default();
                Ok(Self {
                    open,
                    close,
                    not_in,
                })
            }
            _ => Err(serde::de::Error::custom(
                "Expected [open, close] pair or { open, close } object",
            )),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndentationRule {
    #[serde(
        rename = "increaseIndentPattern",
        default,
        deserialize_with = "deserialize_opt_regex_pattern"
    )]
    pub increase_indent_pattern: Option<String>,
    #[serde(
        rename = "decreaseIndentPattern",
        default,
        deserialize_with = "deserialize_opt_regex_pattern"
    )]
    pub decrease_indent_pattern: Option<String>,
    #[serde(
        rename = "indentNextLinePattern",
        default,
        deserialize_with = "deserialize_opt_regex_pattern"
    )]
    pub indent_next_line_pattern: Option<String>,
    #[serde(
        rename = "unIndentedLinePattern",
        default,
        deserialize_with = "deserialize_opt_regex_pattern"
    )]
    pub un_indented_line_pattern: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum EnterIndentKind {
    #[default]
    None,
    Indent,
    IndentOutdent,
    Outdent,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnterActionSpec {
    #[serde(default)]
    pub indent: EnterIndentKind,
    #[serde(rename = "appendText", default)]
    pub append_text: Option<String>,
    #[serde(rename = "removeText", default)]
    pub remove_text: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OnEnterRule {
    #[serde(rename = "beforeText", deserialize_with = "deserialize_regex_pattern")]
    pub before_text: String,
    #[serde(
        rename = "afterText",
        default,
        deserialize_with = "deserialize_opt_regex_pattern"
    )]
    pub after_text: Option<String>,
    #[serde(
        rename = "previousLineText",
        default,
        deserialize_with = "deserialize_opt_regex_pattern"
    )]
    pub previous_line_text: Option<String>,
    pub action: EnterActionSpec,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FoldingMarkers {
    #[serde(default, deserialize_with = "deserialize_opt_regex_pattern")]
    pub start: Option<String>,
    #[serde(default, deserialize_with = "deserialize_opt_regex_pattern")]
    pub end: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FoldingRules {
    #[serde(rename = "offSide", default)]
    pub off_side: bool,
    #[serde(default)]
    pub markers: Option<FoldingMarkers>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FoldingMarkerKind {
    Start,
    End,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LanguageConfiguration {
    #[serde(default)]
    pub comments: CommentRule,
    #[serde(default)]
    pub brackets: Vec<[String; 2]>,
    #[serde(rename = "colorizedBracketPairs", default)]
    pub colorized_bracket_pairs: Vec<[String; 2]>,
    #[serde(rename = "autoClosingPairs", default)]
    pub auto_closing_pairs: Vec<AutoClosingPair>,
    #[serde(rename = "surroundingPairs", default)]
    pub surrounding_pairs: Vec<AutoClosingPair>,
    #[serde(rename = "autoCloseBefore", default)]
    pub auto_close_before: Option<String>,
    #[serde(rename = "indentationRules", default)]
    pub indentation_rules: Option<IndentationRule>,
    #[serde(rename = "onEnterRules", default)]
    pub on_enter_rules: Vec<OnEnterRule>,
    #[serde(default)]
    pub folding: Option<FoldingRules>,
    #[serde(
        rename = "wordPattern",
        default,
        deserialize_with = "deserialize_opt_regex_pattern"
    )]
    pub word_pattern: Option<String>,
}

impl LanguageConfiguration {
    pub fn from_json_str(raw: &str) -> Result<Self, String> {
        let cleaned = strip_jsonc_comments_and_trailing_commas(raw);
        serde_json::from_str::<Self>(&cleaned)
            .map_err(|e| format!("Failed parsing language-configuration.json: {e}"))
    }

    pub fn from_file(path: &Path) -> Result<Self, String> {
        let raw = std::fs::read_to_string(path).map_err(|e| {
            format!(
                "Failed reading language configuration {}: {e}",
                path.display()
            )
        })?;
        Self::from_json_str(&raw)
    }

    pub fn to_comment_config(&self) -> Option<CommentConfig> {
        let block = self
            .comments
            .block_comment
            .as_ref()
            .map(|b| (b[0].clone(), b[1].clone()));
        if self.comments.line_comment.is_none() && block.is_none() {
            None
        } else {
            Some(CommentConfig {
                line_comment: self.comments.line_comment.clone(),
                block_comment: block,
            })
        }
    }

    pub fn effective_auto_close_before(&self) -> &str {
        self.auto_close_before
            .as_deref()
            .unwrap_or(DEFAULT_AUTO_CLOSE_BEFORE)
    }

    /// Return `colorizedBracketPairs` if explicitly configured, otherwise fall back to `brackets`.
    pub fn effective_colorized_bracket_pairs(&self) -> &[[String; 2]] {
        if !self.colorized_bracket_pairs.is_empty() {
            &self.colorized_bracket_pairs
        } else {
            &self.brackets
        }
    }

    pub fn matching_auto_closing_pair(&self, ch: char) -> Option<&str> {
        let mut buf = [0u8; 4];
        let s: &str = ch.encode_utf8(&mut buf);
        self.auto_closing_pairs
            .iter()
            .find(|p| p.open == s && !p.close.is_empty())
            .map(|p| p.close.as_str())
    }

    /// Full VS Code auto-closing check honoring `autoClosingPairs.notIn` (`string`/`comment`/`regex`)
    /// and `autoCloseBefore`.
    pub fn should_auto_close_pair(
        &self,
        open: &str,
        char_after_cursor: Option<char>,
        token_scope_context: &str,
    ) -> Option<&str> {
        if open.is_empty() {
            return None;
        }
        let pair = self
            .auto_closing_pairs
            .iter()
            .find(|p| p.open == open && !p.close.is_empty())?;
        for ctx in &pair.not_in {
            if scope_matches_not_in(token_scope_context, ctx) {
                return None;
            }
        }
        if let Some(after_ch) = char_after_cursor {
            if !self.effective_auto_close_before().contains(after_ch) {
                return None;
            }
        }
        Some(pair.close.as_str())
    }

    pub fn matching_surrounding_pair(&self, ch: char) -> Option<&str> {
        let mut buf = [0u8; 4];
        let s: &str = ch.encode_utf8(&mut buf);
        self.surrounding_pairs
            .iter()
            .find(|p| p.open == s && !p.close.is_empty())
            .map(|p| p.close.as_str())
            .or_else(|| self.matching_auto_closing_pair(ch))
    }

    /// Compute newline insertion text and how many bytes back from end the cursor should sit.
    /// Evaluates `onEnterRules` (with `fancy-regex` lookaround, `removeText`, and `Outdent`),
    /// bracket-pair split, and `indentationRules` (`increaseIndentPattern`, `indentNextLinePattern`,
    /// `unIndentedLinePattern`).
    pub fn compute_enter_action(
        &self,
        line_before_cursor: &str,
        line_after_cursor: &str,
        indent_unit: &str,
    ) -> (String, usize) {
        self.compute_enter_action_with_prev(line_before_cursor, line_after_cursor, "", indent_unit)
    }

    /// Compute newline insertion text including optional `previousLineText` rule matching.
    pub fn compute_enter_action_with_prev(
        &self,
        line_before_cursor: &str,
        line_after_cursor: &str,
        previous_line_text: &str,
        indent_unit: &str,
    ) -> (String, usize) {
        let base_indent = leading_whitespace(line_before_cursor);
        let unit = if indent_unit.is_empty() {
            "    "
        } else {
            indent_unit
        };

        // 1. Check `onEnterRules` in priority order (using `fancy-regex` for full lookaround support)
        for rule in &self.on_enter_rules {
            if !matches_lc_regex(Some(&rule.before_text), line_before_cursor) {
                continue;
            }
            if let Some(after_pat) = rule.after_text.as_deref().filter(|s| !s.is_empty()) {
                if !matches_lc_regex(Some(after_pat), line_after_cursor) {
                    continue;
                }
            }
            if let Some(prev_pat) = rule.previous_line_text.as_deref().filter(|s| !s.is_empty()) {
                if !matches_lc_regex(Some(prev_pat), previous_line_text) {
                    continue;
                }
            }
            let append = rule.action.append_text.as_deref().unwrap_or("");
            let remove_count = rule.action.remove_text.unwrap_or(0);
            let mut new_indent = match rule.action.indent {
                EnterIndentKind::Indent => format!("{base_indent}{unit}"),
                EnterIndentKind::IndentOutdent => {
                    if append.is_empty() {
                        format!("{base_indent}{unit}")
                    } else {
                        base_indent.to_string()
                    }
                }
                EnterIndentKind::Outdent => outdent_once(base_indent, unit),
                EnterIndentKind::None => base_indent.to_string(),
            };
            new_indent = apply_remove_text(&new_indent, remove_count);

            if rule.action.indent == EnterIndentKind::IndentOutdent {
                let inner = format!("\n{new_indent}{append}");
                let tail = format!("\n{base_indent}");
                let back = tail.len();
                return (format!("{inner}{tail}"), back);
            }
            return (format!("\n{new_indent}{append}"), 0);
        }

        // 2. Fallback: bracket-pair split if `before` ends with opener and `after` starts with closer
        let trimmed_before = line_before_cursor.trim_end();
        let trimmed_after = line_after_cursor.trim_start();
        if !trimmed_before.is_empty() && !trimmed_after.is_empty() {
            let is_pair = self.brackets.iter().any(|b| {
                !b[0].is_empty()
                    && !b[1].is_empty()
                    && trimmed_before.ends_with(&b[0])
                    && trimmed_after.starts_with(&b[1])
            });
            if is_pair {
                let inner = format!("\n{base_indent}{unit}");
                let tail = format!("\n{base_indent}");
                let back = tail.len();
                return (format!("{inner}{tail}"), back);
            }
        }

        // 3. Check `indentationRules` (`unIndentedLinePattern`, `increaseIndentPattern`, `indentNextLinePattern`)
        if let Some(rules) = &self.indentation_rules {
            let unindented = matches_lc_regex(
                rules.un_indented_line_pattern.as_deref(),
                line_before_cursor,
            );
            if !unindented
                && (matches_lc_regex(
                    rules.increase_indent_pattern.as_deref(),
                    line_before_cursor,
                ) || matches_lc_regex(
                    rules.indent_next_line_pattern.as_deref(),
                    line_before_cursor,
                ))
            {
                return (format!("\n{base_indent}{unit}"), 0);
            }
        }

        (format!("\n{base_indent}"), 0)
    }

    /// Return `true` if `line_text` matches `indentationRules.decreaseIndentPattern`
    /// (and does not match `unIndentedLinePattern`) for electric outdent on typing `}`/`end`/`elif`.
    pub fn should_decrease_indent(&self, line_text: &str) -> bool {
        let Some(ir) = &self.indentation_rules else {
            return false;
        };
        if ir.decrease_indent_pattern.is_none() {
            return false;
        }
        if matches_lc_regex(ir.un_indented_line_pattern.as_deref(), line_text) {
            return false;
        }
        matches_lc_regex(ir.decrease_indent_pattern.as_deref(), line_text)
    }

    /// Compute expected indentation for `current_line` given `prev_line` and `prev_prev_line`
    /// (used for auto-indent on paste and line re-indentation).
    pub fn compute_line_indent(
        &self,
        prev_line: &str,
        current_line: &str,
        prev_prev_line: &str,
        indent_unit: &str,
    ) -> String {
        let unit = if indent_unit.is_empty() {
            "    "
        } else {
            indent_unit
        };
        let base_indent = leading_whitespace(prev_line);
        let Some(ir) = &self.indentation_rules else {
            return base_indent.to_string();
        };

        let mut indent = base_indent.to_string();
        let prev_unindented = matches_lc_regex(ir.un_indented_line_pattern.as_deref(), prev_line);
        let prev_increased = !prev_unindented
            && matches_lc_regex(ir.increase_indent_pattern.as_deref(), prev_line);
        let prev_indent_next = !prev_unindented
            && matches_lc_regex(ir.indent_next_line_pattern.as_deref(), prev_line);

        if prev_increased || prev_indent_next {
            indent = format!("{base_indent}{unit}");
        } else if !prev_prev_line.is_empty()
            && matches_lc_regex(ir.indent_next_line_pattern.as_deref(), prev_prev_line)
            && !matches_lc_regex(ir.un_indented_line_pattern.as_deref(), prev_prev_line)
        {
            indent = outdent_once(base_indent, unit);
        }

        let cur_unindented =
            matches_lc_regex(ir.un_indented_line_pattern.as_deref(), current_line);
        if !cur_unindented && matches_lc_regex(ir.decrease_indent_pattern.as_deref(), current_line)
        {
            indent = outdent_once(&indent, unit);
        }
        indent
    }

    /// Match `folding.markers.start` / `folding.markers.end` on `line_text`.
    pub fn match_folding_marker(&self, line_text: &str) -> Option<FoldingMarkerKind> {
        let markers = self.folding.as_ref()?.markers.as_ref()?;
        if matches_lc_regex(markers.start.as_deref(), line_text) {
            return Some(FoldingMarkerKind::Start);
        }
        if matches_lc_regex(markers.end.as_deref(), line_text) {
            return Some(FoldingMarkerKind::End);
        }
        None
    }

    /// Compile this configuration's `wordPattern` (if configured).
    pub fn compile_word_pattern(&self) -> Option<Regex> {
        self.word_pattern.as_deref().and_then(compile_lc_regex)
    }

    /// Locate the byte range `(start, end)` of the word at `byte_offset` on `line` using `wordPattern`.
    pub fn find_word_span_at(&self, line: &str, byte_offset: usize) -> Option<(usize, usize)> {
        let re = self.compile_word_pattern()?;
        let clamped = byte_offset.min(line.len());
        let mut pos = 0usize;
        while pos <= line.len() {
            let Ok(Some(m)) = re.find_from_pos(line, pos) else {
                break;
            };
            let s = m.start();
            let e = m.end();
            if s <= clamped && clamped <= e && s < e {
                return Some((s, e));
            }
            if s > clamped {
                break;
            }
            pos = if e > pos {
                e
            } else if pos < line.len() {
                pos + line[pos..].chars().next().map_or(1, char::len_utf8)
            } else {
                break;
            };
        }
        None
    }
}

fn builtin_language_configs() -> &'static HashMap<String, LanguageConfiguration> {
    static BUILTINS: OnceLock<HashMap<String, LanguageConfiguration>> = OnceLock::new();
    BUILTINS.get_or_init(|| {
        let cleaned = strip_jsonc_comments_and_trailing_commas(BUILTIN_LANGUAGE_CONFIGS_JSON);
        serde_json::from_str::<HashMap<String, LanguageConfiguration>>(&cleaned).unwrap_or_default()
    })
}

#[derive(Debug, Clone)]
pub struct LanguageConfigurationRegistry {
    configs: HashMap<String, LanguageConfiguration>,
}

impl Default for LanguageConfigurationRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl LanguageConfigurationRegistry {
    pub fn new() -> Self {
        Self {
            configs: builtin_language_configs().clone(),
        }
    }

    /// Zero-clone lookup of a built-in language configuration by canonical VS Code language ID.
    pub fn get_builtin(language_id: &str) -> Option<&'static LanguageConfiguration> {
        builtin_language_configs().get(language_id)
    }

    /// Zero-clone lookup of a built-in language configuration from a file path or filename.
    pub fn get_builtin_for_path(path: &Path) -> Option<&'static LanguageConfiguration> {
        let lang_id = rustcode_base::map_path_to_lang_id(&path.to_string_lossy());
        builtin_language_configs().get(lang_id)
    }

    pub fn register(&mut self, language_id: impl Into<String>, cfg: LanguageConfiguration) {
        self.configs.insert(language_id.into(), cfg);
    }

    pub fn unregister(&mut self, language_id: &str) -> Option<LanguageConfiguration> {
        self.configs.remove(language_id)
    }

    pub fn load_from_json_str(
        &mut self,
        language_id: impl Into<String>,
        json: &str,
    ) -> Result<(), String> {
        let cfg = LanguageConfiguration::from_json_str(json)?;
        self.configs.insert(language_id.into(), cfg);
        Ok(())
    }

    pub fn load_from_file(
        &mut self,
        language_id: impl Into<String>,
        path: &Path,
    ) -> Result<(), String> {
        let cfg = LanguageConfiguration::from_file(path)?;
        self.configs.insert(language_id.into(), cfg);
        Ok(())
    }

    /// Overlay extension/user language configurations from `other` into this registry.
    pub fn merge_from(&mut self, other: &LanguageConfigurationRegistry) {
        for (lang_id, cfg) in &other.configs {
            self.configs.insert(lang_id.clone(), cfg.clone());
        }
    }

    pub fn get(&self, language_id: &str) -> Option<&LanguageConfiguration> {
        self.configs.get(language_id)
    }

    /// Resolve a language configuration directly from a file path using canonical filename &
    /// distinct extension detection (`Dockerfile`, `Makefile`, `CMakeLists.txt`, `.tsx`, `.scss`, etc.).
    pub fn get_for_path(&self, path: &Path) -> Option<&LanguageConfiguration> {
        let path_str = path.to_str()?;
        let lang_id = rustcode_base::map_path_to_lang_id(path_str);
        self.get(lang_id)
    }

    pub fn registered_languages(&self) -> Vec<&str> {
        let mut keys: Vec<&str> = self.configs.keys().map(String::as_str).collect();
        keys.sort_unstable();
        keys
    }

    pub fn len(&self) -> usize {
        self.configs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.configs.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_language_configuration_json_loader_and_enter_rules() {
        let raw = r#"{
            // Language comments
            "comments": { "lineComment": "//", "blockComment": ["/*", "*/"] },
            "brackets": [["{", "}"], ["(", ")"]],
            "colorizedBracketPairs": [["{", "}"], ["(", ")"]],
            "autoClosingPairs": [
                { "open": "{", "close": "}", "notIn": ["string", "comment"] },
                ["\"", "\""]
            ],
            "surroundingPairs": [["(", ")"], ["\"", "\""]],
            "autoCloseBefore": ";:.,=}])> \n\t",
            "indentationRules": {
                "increaseIndentPattern": "^.*\\{[^}]*$",
                "decreaseIndentPattern": "^\\s*\\}.*$",
                "indentNextLinePattern": "^\\s*if\\s*\\(.*\\)\\s*$",
                "unIndentedLinePattern": "^\\s*//.*$"
            },
            "onEnterRules": [
                {
                    "beforeText": "^\\s*///.*$",
                    "action": { "indent": "none", "appendText": "/// " }
                },
                {
                    "beforeText": "^\\s*break;$",
                    "action": { "indent": "outdent" }
                }
            ],
            "folding": {
                "markers": {
                    "start": { "pattern": "^\\s*//\\s*#region\\b", "flags": "i" },
                    "end": { "pattern": "^\\s*//\\s*#endregion\\b", "flags": "i" }
                }
            },
            "wordPattern": "[A-Za-z_][A-Za-z0-9_]*"
        }"#;

        let cfg = LanguageConfiguration::from_json_str(raw).unwrap();
        assert_eq!(cfg.comments.line_comment.as_deref(), Some("//"));
        assert_eq!(cfg.matching_surrounding_pair('('), Some(")"));
        assert_eq!(cfg.effective_colorized_bracket_pairs().len(), 2);

        // Enter after `fn main() {` with `}` after cursor -> IndentOutdent
        let (ins, back) = cfg.compute_enter_action("fn main() {", "}", "    ");
        assert_eq!(ins, "\n    \n");
        assert_eq!(back, 1);

        // Enter on `    /// doc line` -> continues `/// `
        let (doc_ins, doc_back) = cfg.compute_enter_action("    /// doc line", "", "    ");
        assert_eq!(doc_ins, "\n    /// ");
        assert_eq!(doc_back, 0);

        // Outdent action on `        break;`
        let (out_ins, out_back) = cfg.compute_enter_action("        break;", "", "    ");
        assert_eq!(out_ins, "\n    ");
        assert_eq!(out_back, 0);

        // notIn & autoCloseBefore
        assert_eq!(cfg.should_auto_close_pair("{", Some(' '), "source.rust"), Some("}"));
        assert_eq!(
            cfg.should_auto_close_pair("{", Some(' '), "source.rust string.quoted.double"),
            None
        );
        assert_eq!(cfg.should_auto_close_pair("{", Some('x'), "source.rust"), None);

        // decreaseIndentPattern & unIndentedLinePattern
        assert!(cfg.should_decrease_indent("    }"));
        assert!(!cfg.should_decrease_indent("    // }"));

        // compute_line_indent with indentNextLinePattern
        assert_eq!(
            cfg.compute_line_indent("    if (ok)", "run();", "", "    "),
            "        "
        );
        assert_eq!(
            cfg.compute_line_indent("        run();", "after();", "    if (ok)", "    "),
            "    "
        );

        // folding.markers with case-insensitive flags
        assert_eq!(
            cfg.match_folding_marker("  // #REGION Helpers"),
            Some(FoldingMarkerKind::Start)
        );
        assert_eq!(
            cfg.match_folding_marker("  // #ENDREGION"),
            Some(FoldingMarkerKind::End)
        );

        // wordPattern span lookup
        assert_eq!(cfg.find_word_span_at("let hello_world = 42;", 6), Some((4, 15)));
    }

    #[test]
    fn test_fixed_jsdoc_rustdoc_continuation_and_55_plus_builtin_configs() {
        let reg = LanguageConfigurationRegistry::new();
        assert!(
            reg.len() >= 55,
            "expected at least 55 built-in language configs, got {}",
            reg.len()
        );

        // Fixed JSDoc/Rustdoc continuation rule (uses lookahead `(?!/)` + `removeText: 1`)
        // Per VS Code enterAction.ts, IndentOutdent with non-empty appendText aligns `*` at col 5
        // (`base_indent + appendText`) instead of adding an extra full indent_unit.
        let rust_cfg = reg.get("rust").unwrap();
        let (ins, back) = rust_cfg.compute_enter_action("    /**", "*/", "    ");
        assert_eq!(ins, "\n     * \n    ");
        assert_eq!(back, 5);

        let (open_ins, open_back) = rust_cfg.compute_enter_action("    /**", "", "    ");
        assert_eq!(open_ins, "\n     * ");
        assert_eq!(open_back, 0);

        let (mid_ins, _) = rust_cfg.compute_enter_action("     * line 1", "", "    ");
        assert_eq!(mid_ins, "\n     * ");

        let (end_ins, _) = rust_cfg.compute_enter_action("     */", "", "    ");
        assert_eq!(end_ins, "\n    ");

        // Bracket-pair `{|}` and onEnterRules IndentOutdent with empty appendText still indent by unit
        let (br_ins, br_back) = rust_cfg.compute_enter_action("    fn main() {", "}", "    ");
        assert_eq!(br_ins, "\n        \n    ");
        assert_eq!(br_back, 5);

        let tag_cfg = LanguageConfiguration::from_json_str(
            r#"{
                "onEnterRules": [
                    {
                        "beforeText": "<div[^>]*>$",
                        "afterText": "^</div>",
                        "action": { "indent": "indentOutdent" }, // trailing comma before line comment
                    }, /* trailing comma before block comment */
                ],
            }"#,
        )
        .unwrap();
        let (tag_ins, tag_back) = tag_cfg.compute_enter_action("    <div>", "</div>", "    ");
        assert_eq!(tag_ins, "\n        \n    ");
        assert_eq!(tag_back, 5);

        // Distinct language configs + filename lookup
        assert!(reg.get("javascriptreact").is_some());
        assert!(reg.get("typescriptreact").is_some());
        assert!(reg.get("jsonc").is_some());
        assert!(reg.get("scss").is_some());
        assert!(reg.get("less").is_some());
        assert_eq!(
            reg.get_for_path(Path::new("Dockerfile"))
                .unwrap()
                .comments
                .line_comment
                .as_deref(),
            Some("#")
        );
        assert_eq!(
            reg.get_for_path(Path::new("CMakeLists.txt"))
                .unwrap()
                .comments
                .line_comment
                .as_deref(),
            Some("#")
        );
    }
}
