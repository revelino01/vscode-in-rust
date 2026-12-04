//! Spec-compliant VS Code / `vscode-textmate` TextMate scope specificity matcher
//! and VS Code `semanticTokenColors` selector matcher & scorer.
//!
//! Ported and verified 1:1 against upstream Microsoft `vscode-textmate` (`ThemeTrieElement`,
//! `ScopeStack`, `ParsedThemeRule`, `_cmpBySpecificity`) and VS Code
//! (`tokenClassificationRegistry.ts`, `colorThemeData.ts`, `textMateScopeMatcher.ts`).

#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::fmt;

const FONT_STYLE_NOT_SET: i32 = -1;
const FONT_STYLE_NONE: i32 = 0;
const FONT_STYLE_ITALIC: i32 = 1;
const FONT_STYLE_BOLD: i32 = 2;
const FONT_STYLE_UNDERLINE: i32 = 4;
const FONT_STYLE_STRIKETHROUGH: i32 = 8;

/// TextMate / VS Code font style flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct FontStyle {
    pub italic: bool,
    pub bold: bool,
    pub underline: bool,
    pub strikethrough: bool,
}

impl FontStyle {
    /// Empty / plain font style (used when a rule explicitly resets `fontStyle: ""`).
    pub const NONE: Self = Self {
        italic: false,
        bold: false,
        underline: false,
        strikethrough: false,
    };

    /// Parse a space-separated TextMate `fontStyle` string (`""`, `"italic"`, `"bold"`,
    /// `"underline"`, `"strikethrough"`, or combinations like `"bold italic underline"`).
    pub fn from_str_lossy(s: &str) -> Self {
        Self::from_bits(parse_font_style_bits(s) as u8)
    }

    /// Construct from `vscode-textmate` bitmask (`Italic=1, Bold=2, Underline=4, Strikethrough=8`).
    pub fn from_bits(bits: u8) -> Self {
        Self {
            italic: (bits & (FONT_STYLE_ITALIC as u8)) != 0,
            bold: (bits & (FONT_STYLE_BOLD as u8)) != 0,
            underline: (bits & (FONT_STYLE_UNDERLINE as u8)) != 0,
            strikethrough: (bits & (FONT_STYLE_STRIKETHROUGH as u8)) != 0,
        }
    }

    /// Encode as `vscode-textmate` bitmask (`Italic=1, Bold=2, Underline=4, Strikethrough=8`).
    pub fn bits(self) -> u8 {
        let mut mask = 0u8;
        if self.italic {
            mask |= FONT_STYLE_ITALIC as u8;
        }
        if self.bold {
            mask |= FONT_STYLE_BOLD as u8;
        }
        if self.underline {
            mask |= FONT_STYLE_UNDERLINE as u8;
        }
        if self.strikethrough {
            mask |= FONT_STYLE_STRIKETHROUGH as u8;
        }
        mask
    }

    /// Returns `true` if no font style flags are enabled.
    pub fn is_empty(self) -> bool {
        !(self.italic || self.bold || self.underline || self.strikethrough)
    }

    /// Format as canonical VS Code space-separated style string (or `""` when empty).
    pub fn to_style_string(self) -> String {
        font_style_bits_to_string(Some(i32::from(self.bits())))
    }
}

impl fmt::Display for FontStyle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_style_string())
    }
}

/// Resolved TextMate token style for a scope stack.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ResolvedTokenStyle {
    pub foreground: Option<String>,
    pub background: Option<String>,
    /// `None` when no matching rule set `fontStyle`; `Some(FontStyle::NONE)` when explicitly
    /// reset via `fontStyle: ""`.
    pub font_style: Option<FontStyle>,
}

/// Input rule for TextMate token color matching.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TextMateRule {
    /// Scope selector(s): each string may contain comma-separated selectors, descendant chains
    /// (`"source.js meta.block variable.other"`), child combinators (`"a > b"`), or exclusions
    /// (`"string - string.interpolated"`, `"source.js - (comment | string)"`).
    /// An empty `scopes` vector represents a theme default rule (applies as fallback).
    pub scopes: Vec<String>,
    pub foreground: Option<String>,
    pub background: Option<String>,
    /// `None` = omitted (inherit); `Some("")` = explicit reset to `FontStyle::NONE`.
    pub font_style: Option<String>,
}

#[derive(Debug, Clone)]
enum ExclusionExpr {
    Path(Vec<String>),
    Or(Vec<ExclusionExpr>),
    And(Vec<ExclusionExpr>),
    Not(Box<ExclusionExpr>),
}

#[derive(Debug, Clone)]
struct ParsedThemeRule {
    scope: String,
    parent_scopes: Option<Vec<String>>,
    exclusion: Option<ExclusionExpr>,
    exclusion_key: Option<String>,
    index: i64,
    font_style: i32,
    foreground: Option<String>,
    background: Option<String>,
}

#[derive(Debug, Clone)]
struct TrieRule {
    scope_depth: usize,
    parent_scopes: Vec<String>,
    exclusion: Option<ExclusionExpr>,
    exclusion_key: Option<String>,
    font_style: i32,
    foreground: usize,
    background: usize,
    font_style_index: i64,
    foreground_index: i64,
    background_index: i64,
    rule_index: i64,
}

#[derive(Debug, Clone)]
struct TrieNode {
    main_rule: TrieRule,
    rules_with_parent_scopes: Vec<TrieRule>,
    exclusion_rules: Vec<TrieRule>,
    children: HashMap<String, TrieNode>,
}

struct InsertSpec<'a> {
    parent_scopes: Option<&'a [String]>,
    exclusion: Option<&'a ExclusionExpr>,
    excl_key: Option<&'a str>,
    font_style: i32,
    foreground: usize,
    background: usize,
    rule_index: i64,
}

/// Compiled VS Code / `vscode-textmate`-compliant TextMate theme matcher (`ThemeTrieElement` trie).
#[derive(Debug, Clone)]
pub struct TextMateThemeMatcher {
    id_to_color: Vec<String>,
    default_font_style: i32,
    default_foreground: usize,
    default_background: usize,
    defaults: ResolvedTokenStyle,
    root: TrieNode,
}

impl TextMateThemeMatcher {
    /// Compile TextMate rules into a `ThemeTrieElement` trie without external editor defaults.
    pub fn new(rules: &[TextMateRule]) -> Self {
        Self::with_defaults(rules, None, None)
    }

    /// Compile TextMate rules into a `ThemeTrieElement` trie with fallback editor
    /// foreground/background hex colors (overridden by any scope-less rule in `rules`).
    pub fn with_defaults(
        rules: &[TextMateRule],
        default_foreground: Option<&str>,
        default_background: Option<&str>,
    ) -> Self {
        let mut parsed = parse_textmate_rules(rules);
        parsed.sort_by(|a, b| {
            js_strcmp(&a.scope, &b.scope)
                .then_with(|| a.exclusion_key.is_some().cmp(&b.exclusion_key.is_some()))
                .then_with(|| str_arr_cmp(a.parent_scopes.as_deref(), b.parent_scopes.as_deref()))
                .then_with(|| match (&a.exclusion_key, &b.exclusion_key) {
                    (Some(ak), Some(bk)) => js_strcmp(ak, bk),
                    _ => Ordering::Equal,
                })
                .then_with(|| a.index.cmp(&b.index))
        });

        let mut color_to_id: HashMap<String, usize> = HashMap::new();
        let mut id_to_color: Vec<String> = vec![String::new()];
        let mut get_color_id = |color: Option<&str>| -> usize {
            let Some(c) = color else {
                return 0;
            };
            let upper = c.to_ascii_uppercase();
            if let Some(&id) = color_to_id.get(&upper) {
                return id;
            }
            let id = id_to_color.len();
            id_to_color.push(upper.clone());
            color_to_id.insert(upper, id);
            id
        };

        let mut def_font_style = FONT_STYLE_NOT_SET;
        let mut def_fg = default_foreground
            .filter(|h| is_valid_hex_color(h))
            .map(str::to_ascii_uppercase);
        let mut def_bg = default_background
            .filter(|h| is_valid_hex_color(h))
            .map(str::to_ascii_uppercase);

        let mut start_idx = 0;
        while start_idx < parsed.len() && parsed[start_idx].scope.is_empty() {
            let incoming = &parsed[start_idx];
            if incoming.font_style != FONT_STYLE_NOT_SET {
                def_font_style = incoming.font_style;
            }
            if let Some(fg) = &incoming.foreground {
                def_fg = Some(fg.clone());
            }
            if let Some(bg) = &incoming.background {
                def_bg = Some(bg.clone());
            }
            start_idx += 1;
        }

        let default_foreground_id = get_color_id(def_fg.as_deref());
        let default_background_id = get_color_id(def_bg.as_deref());

        let mut root = TrieNode {
            main_rule: TrieRule {
                scope_depth: 0,
                parent_scopes: Vec::new(),
                exclusion: None,
                exclusion_key: None,
                font_style: FONT_STYLE_NOT_SET,
                foreground: 0,
                background: 0,
                font_style_index: -1,
                foreground_index: -1,
                background_index: -1,
                rule_index: -1,
            },
            rules_with_parent_scopes: Vec::new(),
            exclusion_rules: Vec::new(),
            children: HashMap::new(),
        };

        for rule in &parsed[start_idx..] {
            let fg_id = get_color_id(rule.foreground.as_deref());
            let bg_id = get_color_id(rule.background.as_deref());
            let spec = InsertSpec {
                parent_scopes: rule.parent_scopes.as_deref(),
                exclusion: rule.exclusion.as_ref(),
                excl_key: rule.exclusion_key.as_deref(),
                font_style: rule.font_style,
                foreground: fg_id,
                background: bg_id,
                rule_index: rule.index,
            };
            insert_into_trie(&mut root, 0, &rule.scope, &spec);
        }

        let defaults = ResolvedTokenStyle {
            foreground: (default_foreground_id != 0)
                .then(|| id_to_color[default_foreground_id].clone()),
            background: (default_background_id != 0)
                .then(|| id_to_color[default_background_id].clone()),
            font_style: (def_font_style != FONT_STYLE_NOT_SET)
                .then(|| FontStyle::from_bits(def_font_style as u8)),
        };

        Self {
            id_to_color,
            default_font_style: def_font_style,
            default_foreground: default_foreground_id,
            default_background: default_background_id,
            defaults,
            root,
        }
    }

    /// Return the resolved theme defaults (from configured defaults and/or scope-less rules).
    pub fn defaults(&self) -> &ResolvedTokenStyle {
        &self.defaults
    }

    /// Match a scope stack ordered outermost-to-innermost, e.g.
    /// `&["source.rust", "meta.function.rust", "entity.name.function.rust"]`.
    pub fn match_scope_stack<S: AsRef<str>>(&self, scope_stack: &[S]) -> ResolvedTokenStyle {
        self.resolve_scope_stack(scope_stack, true)
    }

    /// Match a scope stack without seeding from theme/editor defaults or scope-less default rules.
    ///
    /// Used by VS Code's semantic-to-TextMate fallback probing (`scopesToProbe`) so unmatched
    /// probes return `None` instead of short-circuiting on editor defaults.
    pub fn match_scope_stack_without_defaults<S: AsRef<str>>(
        &self,
        scope_stack: &[S],
    ) -> ResolvedTokenStyle {
        self.resolve_scope_stack(scope_stack, false)
    }

    fn resolve_scope_stack<S: AsRef<str>>(
        &self,
        scope_stack: &[S],
        use_defaults: bool,
    ) -> ResolvedTokenStyle {
        let mut font_style = if use_defaults {
            self.default_font_style
        } else {
            FONT_STYLE_NOT_SET
        };
        let mut foreground = if use_defaults {
            self.default_foreground
        } else {
            0
        };
        let mut background = if use_defaults {
            self.default_background
        } else {
            0
        };

        for i in 0..scope_stack.len() {
            if let Some((fs, fg, bg)) = self.match_single_level(scope_stack, i) {
                if fs != FONT_STYLE_NOT_SET {
                    font_style = fs;
                }
                if fg != 0 {
                    foreground = fg;
                }
                if bg != 0 {
                    background = bg;
                }
            }
        }

        ResolvedTokenStyle {
            foreground: (foreground != 0).then(|| self.id_to_color[foreground].clone()),
            background: (background != 0).then(|| self.id_to_color[background].clone()),
            font_style: (font_style != FONT_STYLE_NOT_SET)
                .then(|| FontStyle::from_bits(font_style as u8)),
        }
    }

    /// Convenience helper matching a whitespace-separated scope stack string, e.g.
    /// `"source.rust meta.function.rust entity.name.function.rust"`.
    pub fn match_scope_str(&self, scopes: &str) -> ResolvedTokenStyle {
        let parts: Vec<&str> = scopes.split_whitespace().collect();
        self.match_scope_stack(&parts)
    }

    fn match_single_level<S: AsRef<str>>(
        &self,
        full_stack: &[S],
        level: usize,
    ) -> Option<(i32, usize, usize)> {
        let node = lookup_trie_node(&self.root, full_stack[level].as_ref());
        if node.exclusion_rules.is_empty() {
            let mut rules: Vec<&TrieRule> =
                Vec::with_capacity(node.rules_with_parent_scopes.len() + 1);
            rules.extend(node.rules_with_parent_scopes.iter());
            rules.push(&node.main_rule);
            rules.sort_by(|a, b| cmp_by_specificity(a, b));
            for rule in rules {
                if parent_scopes_match(full_stack, level, &rule.parent_scopes) {
                    return Some((rule.font_style, rule.foreground, rule.background));
                }
            }
            return None;
        }

        let mut candidates: Vec<&TrieRule> = Vec::with_capacity(
            node.rules_with_parent_scopes.len() + node.exclusion_rules.len() + 1,
        );
        candidates.extend(node.rules_with_parent_scopes.iter());
        candidates.extend(node.exclusion_rules.iter());
        candidates.push(&node.main_rule);
        candidates.sort_by(|a, b| {
            let spec = cmp_by_specificity(a, b);
            if spec != Ordering::Equal {
                return spec;
            }
            if a.exclusion.is_some() || b.exclusion.is_some() {
                return b.rule_index.cmp(&a.rule_index);
            }
            Ordering::Equal
        });

        let mut matched: Vec<&TrieRule> = Vec::new();
        for c in candidates {
            if !parent_scopes_match(full_stack, level, &c.parent_scopes) {
                continue;
            }
            if c.exclusion
                .as_ref()
                .is_some_and(|ex| eval_exclusion_expr(ex, full_stack))
            {
                continue;
            }
            matched.push(c);
        }
        let best = *matched.first()?;
        let mut fs = best.font_style;
        let mut fs_idx = best.font_style_index;
        let mut fg = best.foreground;
        let mut fg_idx = best.foreground_index;
        let mut bg = best.background;
        let mut bg_idx = best.background_index;

        for m in &matched[1..] {
            if cmp_by_specificity(best, m) == Ordering::Equal {
                if m.font_style != FONT_STYLE_NOT_SET && m.font_style_index > fs_idx {
                    fs = m.font_style;
                    fs_idx = m.font_style_index;
                }
                if m.foreground != 0 && m.foreground_index > fg_idx {
                    fg = m.foreground;
                    fg_idx = m.foreground_index;
                }
                if m.background != 0 && m.background_index > bg_idx {
                    bg = m.background;
                    bg_idx = m.background_index;
                }
            }
        }

        Some((fs, fg, bg))
    }
}

/// Validate a CSS hex color (`#rgb`, `#rgba`, `#rrggbb`, `#rrggbbaa`), matching `vscode-textmate`.
pub fn is_valid_hex_color(hex: &str) -> bool {
    let bytes = hex.as_bytes();
    let len = bytes.len();
    if !matches!(len, 4 | 5 | 7 | 9) || bytes[0] != b'#' {
        return false;
    }
    bytes[1..].iter().all(u8::is_ascii_hexdigit)
}

/// Check if a single scope name matches a scope prefix at segment boundary (`.`):
/// `"keyword"` matches `"keyword"` and `"keyword.control.flow"`, never `"keywords"`.
pub fn scope_matches_prefix(scope: &str, pattern: &str) -> bool {
    if scope.is_empty() || pattern.is_empty() {
        return false;
    }
    if scope == pattern {
        return true;
    }
    scope.len() > pattern.len()
        && scope.starts_with(pattern)
        && scope.as_bytes()[pattern.len()] == b'.'
}

// --- Semantic Token Selector & Matcher (VS Code `tokenClassificationRegistry.ts` & `colorThemeData.ts`) ---

/// Parsed VS Code semantic token selector: `(*|type)(.modifier)*(:language)?`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SemanticTokenSelector {
    pub token_type: String,
    pub modifiers: Vec<String>,
    pub language: Option<String>,
}

impl SemanticTokenSelector {
    /// Parse a selector string (`type`, `type.mod1.mod2`, `type:lang`, `type.mod1:lang`,
    /// `*.mod`, `*.mod:lang`, `*`). Returns `None` if the token type is empty.
    pub fn parse(selector: &str) -> Option<Self> {
        Self::parse_with_default_language(selector, None)
    }

    /// Parse a selector string with an optional default language when no `:lang` suffix is present.
    pub fn parse_with_default_language(
        selector: &str,
        default_language: Option<&str>,
    ) -> Option<Self> {
        let bytes = selector.as_bytes();
        let mut k = bytes.len();
        let mut language: Option<String> = default_language.map(str::to_string);
        let mut modifiers: Vec<String> = Vec::new();

        for i in (0..bytes.len()).rev() {
            let b = bytes[i];
            if b == b':' || b == b'.' {
                let seg = selector[i + 1..k].to_string();
                k = i;
                if b == b':' {
                    language = Some(seg);
                } else {
                    modifiers.push(seg);
                }
            }
        }

        let token_type = selector[..k].to_string();
        if token_type.is_empty() {
            return None;
        }
        Some(Self {
            token_type,
            modifiers,
            language,
        })
    }

    /// Canonical VS Code selector id (`type.sorted_mod1.sorted_mod2[:lang]`).
    pub fn id(&self) -> String {
        let mut sorted_mods = self.modifiers.clone();
        sorted_mods.sort_by(|a, b| js_strcmp(a, b));
        let mut parts = Vec::with_capacity(1 + sorted_mods.len());
        parts.push(self.token_type.as_str());
        for m in &sorted_mods {
            parts.push(m.as_str());
        }
        let joined = parts.join(".");
        match &self.language {
            Some(lang) => format!("{joined}:{lang}"),
            None => joined,
        }
    }

    /// Exact VS Code specificity score (`-1` if no match; `>= 0` if matched) using VS Code's
    /// default built-in superType hierarchy (`member` -> `method`).
    pub fn score(&self, token_type: &str, modifiers: &[&str], language: &str) -> i32 {
        let mut defaults = HashMap::new();
        defaults.insert("member".to_string(), "method".to_string());
        self.score_with_hierarchy(token_type, modifiers, language, &defaults)
    }

    /// Exact VS Code specificity score (`-1` if no match; `>= 0` if matched) with a caller-supplied
    /// `subType -> superType` hierarchy map.
    pub fn score_with_hierarchy(
        &self,
        token_type: &str,
        modifiers: &[&str],
        language: &str,
        super_types: &HashMap<String, String>,
    ) -> i32 {
        score_selector_slice(self, token_type, modifiers, language, super_types)
    }
}

/// Input style setting for a `semanticTokenColors` rule.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SemanticTokenStyle {
    pub foreground: Option<String>,
    /// When `Some(...)` (including `Some("")`), overrides all four boolean flags just like
    /// VS Code's `TokenStyle.fromSettings`.
    pub font_style: Option<String>,
    pub bold: Option<bool>,
    pub italic: Option<bool>,
    pub underline: Option<bool>,
    pub strikethrough: Option<bool>,
}

impl SemanticTokenStyle {
    /// Shorthand for a foreground-only semantic token rule (like `"variable": "#9CDCFE"`).
    pub fn from_foreground(color: impl Into<String>) -> Self {
        Self {
            foreground: Some(color.into()),
            ..Default::default()
        }
    }

    /// Normalize `font_style` and boolean flags into resolved tri-state (`Option<bool>`) fields.
    pub fn normalize(&self) -> ResolvedSemanticStyle {
        let foreground = self
            .foreground
            .as_deref()
            .filter(|h| is_valid_hex_color(h))
            .map(str::to_ascii_uppercase);

        let (bold, italic, underline, strikethrough) = if let Some(fs) = &self.font_style {
            (
                Some(fs.contains("bold")),
                Some(fs.contains("italic")),
                Some(fs.contains("underline")),
                Some(fs.contains("strikethrough")),
            )
        } else {
            (self.bold, self.italic, self.underline, self.strikethrough)
        };

        ResolvedSemanticStyle {
            foreground,
            bold,
            italic,
            underline,
            strikethrough,
        }
    }

    fn has_any_setting(&self) -> bool {
        self.foreground.is_some()
            || self.font_style.is_some()
            || self.bold.is_some()
            || self.italic.is_some()
            || self.underline.is_some()
            || self.strikethrough.is_some()
    }
}

/// Input rule pairing a semantic selector string with its style settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SemanticTokenRule {
    pub selector: String,
    pub style: SemanticTokenStyle,
}

/// Resolved semantic token style with per-property tri-state booleans (`None` = unset/inherit,
/// `Some(false)` = explicitly cleared, `Some(true)` = explicitly enabled).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ResolvedSemanticStyle {
    pub foreground: Option<String>,
    pub bold: Option<bool>,
    pub italic: Option<bool>,
    pub underline: Option<bool>,
    pub strikethrough: Option<bool>,
}

impl ResolvedSemanticStyle {
    /// Convert resolved booleans into a `FontStyle` (treating `None` as `false`), or `None` if
    /// no font style flag was set by any matching rule.
    pub fn to_font_style(&self) -> Option<FontStyle> {
        if self.bold.is_none()
            && self.italic.is_none()
            && self.underline.is_none()
            && self.strikethrough.is_none()
        {
            return None;
        }
        Some(FontStyle {
            italic: self.italic.unwrap_or(false),
            bold: self.bold.unwrap_or(false),
            underline: self.underline.unwrap_or(false),
            strikethrough: self.strikethrough.unwrap_or(false),
        })
    }

    /// Overlay this semantic style on top of a base TextMate `ResolvedTokenStyle`, preserving
    /// base values for properties left `None` by semantic highlighting.
    pub fn apply_over(&self, base: &ResolvedTokenStyle) -> ResolvedTokenStyle {
        let foreground = self.foreground.clone().or_else(|| base.foreground.clone());
        let font_style = if self.bold.is_none()
            && self.italic.is_none()
            && self.underline.is_none()
            && self.strikethrough.is_none()
        {
            base.font_style
        } else {
            let base_fs = base.font_style.unwrap_or(FontStyle::NONE);
            Some(FontStyle {
                italic: self.italic.unwrap_or(base_fs.italic),
                bold: self.bold.unwrap_or(base_fs.bold),
                underline: self.underline.unwrap_or(base_fs.underline),
                strikethrough: self.strikethrough.unwrap_or(base_fs.strikethrough),
            })
        };
        ResolvedTokenStyle {
            foreground,
            background: base.background.clone(),
            font_style,
        }
    }
}

#[derive(Debug, Clone)]
struct CompiledSemanticRule {
    selector: SemanticTokenSelector,
    style: ResolvedSemanticStyle,
}

struct SemanticScores {
    foreground: i32,
    bold: i32,
    italic: i32,
    underline: i32,
    strikethrough: i32,
}

/// Compiled VS Code `semanticTokenColors` matcher.
#[derive(Debug, Clone)]
pub struct SemanticTokenMatcher {
    rules: Vec<CompiledSemanticRule>,
    super_types: HashMap<String, String>,
}

impl SemanticTokenMatcher {
    /// Build a matcher from ordered theme rules. Includes VS Code's built-in `member -> method`
    /// superType relationship by default.
    pub fn new(rules: &[SemanticTokenRule]) -> Self {
        let mut super_types = HashMap::new();
        super_types.insert("member".to_string(), "method".to_string());
        let mut matcher = Self {
            rules: Vec::with_capacity(rules.len()),
            super_types,
        };
        matcher.extend_rules(rules);
        matcher
    }

    /// Register a custom semantic token superType (`sub_type` inherits from `super_type`).
    pub fn register_super_type(
        &mut self,
        sub_type: impl Into<String>,
        super_type: impl Into<String>,
    ) {
        self.super_types.insert(sub_type.into(), super_type.into());
    }

    /// Append additional rules (e.g. user `editor.semanticTokenColorCustomizations` rules, which
    /// win on equal specificity via last-wins ordering).
    pub fn extend_rules(&mut self, rules: &[SemanticTokenRule]) {
        for rule in rules {
            if !rule.style.has_any_setting() {
                continue;
            }
            let Some(selector) = SemanticTokenSelector::parse(&rule.selector) else {
                continue;
            };
            self.rules.push(CompiledSemanticRule {
                selector,
                style: rule.style.normalize(),
            });
        }
    }

    /// Resolve the style for a semantic token `(token_type, modifiers, language)`.
    pub fn match_token<S: AsRef<str>>(
        &self,
        token_type: &str,
        modifiers: &[S],
        language: &str,
    ) -> ResolvedSemanticStyle {
        let (result, _) = self.resolve_rules(token_type, modifiers, language);
        result
    }

    /// Resolve the style for a semantic token, falling back to VS Code's standard `scopesToProbe`
    /// TextMate mapping via `tm_matcher` for any properties left unset by explicit semantic rules.
    pub fn match_token_with_textmate_fallback<S: AsRef<str>>(
        &self,
        token_type: &str,
        modifiers: &[S],
        language: &str,
        tm_matcher: &TextMateThemeMatcher,
    ) -> ResolvedSemanticStyle {
        let (mut result, mut scores) = self.resolve_rules(token_type, modifiers, language);

        let mut has_unset = false;
        for score in [
            &mut scores.foreground,
            &mut scores.bold,
            &mut scores.italic,
            &mut scores.underline,
            &mut scores.strikethrough,
        ] {
            if *score == -1 {
                has_unset = true;
            } else {
                *score = i32::MAX;
            }
        }

        if has_unset {
            for &(sel_str, probes) in DEFAULT_SEMANTIC_PROBES {
                let Some(sel) = SemanticTokenSelector::parse(sel_str) else {
                    continue;
                };
                let match_score =
                    score_selector_slice(&sel, token_type, modifiers, language, &self.super_types);
                if match_score < 0 {
                    continue;
                }
                for &probe_scopes in probes {
                    let res = tm_matcher.match_scope_stack_without_defaults(probe_scopes);
                    if res.foreground.is_some() || res.font_style.is_some() {
                        let probed = ResolvedSemanticStyle {
                            foreground: res.foreground,
                            bold: res.font_style.map(|fs| fs.bold),
                            italic: res.font_style.map(|fs| fs.italic),
                            underline: res.font_style.map(|fs| fs.underline),
                            strikethrough: res.font_style.map(|fs| fs.strikethrough),
                        };
                        apply_semantic_style(&mut result, &mut scores, match_score, &probed);
                        break;
                    }
                }
            }
        }

        result
    }

    fn resolve_rules<S: AsRef<str>>(
        &self,
        token_type: &str,
        modifiers: &[S],
        language: &str,
    ) -> (ResolvedSemanticStyle, SemanticScores) {
        let mut result = ResolvedSemanticStyle::default();
        let mut scores = SemanticScores {
            foreground: -1,
            bold: -1,
            italic: -1,
            underline: -1,
            strikethrough: -1,
        };

        for rule in &self.rules {
            let match_score = score_selector_slice(
                &rule.selector,
                token_type,
                modifiers,
                language,
                &self.super_types,
            );
            if match_score >= 0 {
                apply_semantic_style(&mut result, &mut scores, match_score, &rule.style);
            }
        }

        (result, scores)
    }
}

// --- Internal helpers ---

fn js_trim(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_whitespace() || c == '\u{FEFF}')
}

fn js_strcmp(a: &str, b: &str) -> Ordering {
    a.encode_utf16().cmp(b.encode_utf16())
}

fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

fn str_arr_cmp(a: Option<&[String]>, b: Option<&[String]>) -> Ordering {
    match (a, b) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Less,
        (Some(_), None) => Ordering::Greater,
        (Some(sa), Some(sb)) => sa.len().cmp(&sb.len()).then_with(|| {
            for (x, y) in sa.iter().zip(sb.iter()) {
                let ord = js_strcmp(x, y);
                if ord != Ordering::Equal {
                    return ord;
                }
            }
            Ordering::Equal
        }),
    }
}

fn parse_font_style_bits(font_style: &str) -> i32 {
    let mut mask = FONT_STYLE_NONE;
    for seg in font_style.split(' ') {
        match seg {
            "italic" => mask |= FONT_STYLE_ITALIC,
            "bold" => mask |= FONT_STYLE_BOLD,
            "underline" => mask |= FONT_STYLE_UNDERLINE,
            "strikethrough" => mask |= FONT_STYLE_STRIKETHROUGH,
            _ => {}
        }
    }
    mask
}

fn font_style_bits_to_string(bits: Option<i32>) -> String {
    let Some(b) = bits.filter(|&v| v > 0) else {
        return String::new();
    };
    let mut parts: Vec<&'static str> = Vec::with_capacity(4);
    if (b & FONT_STYLE_ITALIC) != 0 {
        parts.push("italic");
    }
    if (b & FONT_STYLE_BOLD) != 0 {
        parts.push("bold");
    }
    if (b & FONT_STYLE_UNDERLINE) != 0 {
        parts.push("underline");
    }
    if (b & FONT_STYLE_STRIKETHROUGH) != 0 {
        parts.push("strikethrough");
    }
    parts.join(" ")
}

fn split_top_level_commas(input: &str) -> Vec<&str> {
    let trimmed = input.trim_matches(',');
    let bytes = trimmed.as_bytes();
    let mut out = Vec::new();
    let mut depth: usize = 0;
    let mut seg_start = 0;
    for (i, &b) in bytes.iter().enumerate() {
        match b {
            b'(' => depth += 1,
            b')' => depth = depth.saturating_sub(1),
            b',' if depth == 0 => {
                out.push(&trimmed[seg_start..i]);
                seg_start = i + 1;
            }
            _ => {}
        }
    }
    out.push(&trimmed[seg_start..]);
    out
}

fn is_ws_byte(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r')
}

fn is_delim_byte(b: u8) -> bool {
    is_ws_byte(b) || matches!(b, b'(' | b')' | b'|' | b',' | b'>')
}

fn tokenize_selector(input: &str) -> Vec<&str> {
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut tokens = Vec::new();
    let mut i = 0;
    while i < len {
        let b = bytes[i];
        if is_ws_byte(b) {
            i += 1;
            continue;
        }
        if matches!(b, b'(' | b')' | b'|' | b',' | b'>' | b'-') {
            tokens.push(&input[i..i + 1]);
            i += 1;
            continue;
        }
        if matches!(b, b'L' | b'R') && i + 1 < len && bytes[i + 1] == b':' {
            tokens.push(&input[i..i + 2]);
            i += 2;
            continue;
        }
        let start = i;
        while i < len {
            let c = bytes[i];
            if is_delim_byte(c) {
                break;
            }
            if c == b'-' {
                if i + 1 >= len {
                    break;
                }
                let next = bytes[i + 1];
                if is_delim_byte(next) || next == b'-' {
                    break;
                }
            }
            i += 1;
        }
        tokens.push(&input[start..i]);
    }
    tokens
}

fn has_complex_selector_tokens(tokens: &[&str]) -> bool {
    tokens
        .iter()
        .any(|t| matches!(*t, "-" | "(" | ")" | "|" | "L:" | "R:"))
}

fn exclusion_key(expr: &ExclusionExpr) -> String {
    match expr {
        ExclusionExpr::Path(segs) => format!("P({})", segs.join(" ")),
        ExclusionExpr::Not(inner) => format!("!({})", exclusion_key(inner)),
        ExclusionExpr::And(items) => {
            let parts: Vec<String> = items.iter().map(exclusion_key).collect();
            format!("A({})", parts.join("&"))
        }
        ExclusionExpr::Or(items) => {
            let parts: Vec<String> = items.iter().map(exclusion_key).collect();
            format!("O({})", parts.join("|"))
        }
    }
}

fn is_ident_or_combinator(tok: &str) -> bool {
    !matches!(tok, "-" | "(" | ")" | "|" | "," | "L:" | "R:")
}

struct ComplexParser<'a> {
    tokens: Vec<&'a str>,
    pos: usize,
}

impl<'a> ComplexParser<'a> {
    fn peek(&self) -> Option<&'a str> {
        self.tokens.get(self.pos).copied()
    }

    fn parse_path(&mut self) -> Option<Vec<String>> {
        let mut segs = Vec::new();
        while let Some(tok) = self.peek() {
            if !is_ident_or_combinator(tok) {
                break;
            }
            segs.push(tok.to_string());
            self.pos += 1;
        }
        (!segs.is_empty()).then_some(segs)
    }

    fn parse_excl_operand(&mut self) -> Option<ExclusionExpr> {
        match self.peek()? {
            "-" => {
                self.pos += 1;
                self.parse_excl_operand()
                    .map(|inner| ExclusionExpr::Not(Box::new(inner)))
            }
            "(" => {
                self.pos += 1;
                let inner = self.parse_excl_or();
                if self.peek() == Some(")") {
                    self.pos += 1;
                }
                inner
            }
            _ => self.parse_path().map(ExclusionExpr::Path),
        }
    }

    fn parse_excl_and(&mut self) -> Option<ExclusionExpr> {
        let mut items = Vec::new();
        while let Some(tok) = self.peek() {
            if matches!(tok, ")" | "|" | ",") {
                break;
            }
            let Some(op) = self.parse_excl_operand() else {
                break;
            };
            items.push(op);
        }
        match items.len() {
            0 => None,
            1 => items.into_iter().next(),
            _ => Some(ExclusionExpr::And(items)),
        }
    }

    fn parse_excl_or(&mut self) -> Option<ExclusionExpr> {
        let first = self.parse_excl_and()?;
        let mut items = vec![first];
        while matches!(self.peek(), Some("|" | ",")) {
            while matches!(self.peek(), Some("|" | ",")) {
                self.pos += 1;
            }
            let Some(next) = self.parse_excl_and() else {
                break;
            };
            items.push(next);
        }
        if items.len() == 1 {
            items.into_iter().next()
        } else {
            Some(ExclusionExpr::Or(items))
        }
    }

    fn parse_positive_paths(&mut self) -> Vec<Vec<String>> {
        let mut results = Vec::new();
        if self.peek() == Some("(") {
            self.pos += 1;
            while let Some(tok) = self.peek() {
                if tok == ")" {
                    break;
                }
                let sub = self.parse_path();
                let had_sub = sub.is_some();
                if let Some(s) = sub {
                    results.push(s);
                }
                while matches!(self.peek(), Some("|" | ",")) {
                    self.pos += 1;
                }
                if !had_sub {
                    break;
                }
            }
            if self.peek() == Some(")") {
                self.pos += 1;
            }
        } else if let Some(p) = self.parse_path() {
            results.push(p);
        }
        results
    }
}

fn parse_complex_selector(raw: &str) -> Vec<(Vec<String>, Option<ExclusionExpr>)> {
    let mut parser = ComplexParser {
        tokens: tokenize_selector(raw),
        pos: 0,
    };
    if matches!(parser.peek(), Some("L:" | "R:")) {
        parser.pos += 1;
    }

    let mut positive_prefixes: Vec<Vec<String>> = vec![Vec::new()];
    let mut exclusions: Vec<ExclusionExpr> = Vec::new();

    while let Some(tok) = parser.peek() {
        match tok {
            "-" => {
                parser.pos += 1;
                if let Some(ex) = parser.parse_excl_operand() {
                    exclusions.push(ex);
                }
            }
            "|" | "," | ")" => {
                parser.pos += 1;
            }
            _ => {
                let part_paths = parser.parse_positive_paths();
                if part_paths.is_empty() {
                    parser.pos += 1;
                    continue;
                }
                let mut next = Vec::with_capacity(positive_prefixes.len() * part_paths.len());
                for pref in &positive_prefixes {
                    for part in &part_paths {
                        let mut combined = pref.clone();
                        combined.extend(part.iter().cloned());
                        next.push(combined);
                    }
                }
                positive_prefixes = next;
            }
        }
    }

    let combined_excl = match exclusions.len() {
        0 => None,
        1 => exclusions.into_iter().next(),
        _ => Some(ExclusionExpr::Or(exclusions)),
    };

    positive_prefixes
        .into_iter()
        .filter(|p| !p.is_empty())
        .map(|p| (p, combined_excl.clone()))
        .collect()
}

fn parent_scopes_match<S: AsRef<str>>(
    stack: &[S],
    stack_end: usize,
    parent_scopes: &[String],
) -> bool {
    if parent_scopes.is_empty() {
        return true;
    }
    let mut idx: isize = stack_end as isize - 1;
    let mut p = 0;
    while p < parent_scopes.len() {
        let mut pattern = parent_scopes[p].as_str();
        let mut must_match = false;
        if pattern == ">" {
            if p + 1 >= parent_scopes.len() {
                return false;
            }
            p += 1;
            pattern = parent_scopes[p].as_str();
            must_match = true;
        }
        while idx >= 0 {
            if scope_matches_prefix(stack[idx as usize].as_ref(), pattern) {
                break;
            }
            if must_match {
                return false;
            }
            idx -= 1;
        }
        if idx < 0 {
            return false;
        }
        idx -= 1;
        p += 1;
    }
    true
}

fn eval_exclusion_expr<S: AsRef<str>>(expr: &ExclusionExpr, full_stack: &[S]) -> bool {
    match expr {
        ExclusionExpr::Path(segs) => {
            let Some((target, rest)) = segs.split_last() else {
                return false;
            };
            let parents: Vec<String> = rest.iter().rev().cloned().collect();
            for i in (0..full_stack.len()).rev() {
                if scope_matches_prefix(full_stack[i].as_ref(), target)
                    && parent_scopes_match(full_stack, i, &parents)
                {
                    return true;
                }
            }
            false
        }
        ExclusionExpr::Not(inner) => !eval_exclusion_expr(inner, full_stack),
        ExclusionExpr::And(items) => items.iter().all(|e| eval_exclusion_expr(e, full_stack)),
        ExclusionExpr::Or(items) => items.iter().any(|e| eval_exclusion_expr(e, full_stack)),
    }
}

fn parse_textmate_rules(raw_rules: &[TextMateRule]) -> Vec<ParsedThemeRule> {
    let mut result = Vec::new();
    for (i, entry) in raw_rules.iter().enumerate() {
        let scopes: Vec<&str> = if entry.scopes.is_empty() {
            vec![""]
        } else {
            let mut out = Vec::new();
            for item in &entry.scopes {
                out.extend(split_top_level_commas(item));
            }
            out
        };

        let font_style = entry
            .font_style
            .as_deref()
            .map_or(FONT_STYLE_NOT_SET, parse_font_style_bits);

        let foreground = entry
            .foreground
            .as_deref()
            .filter(|hex| is_valid_hex_color(hex))
            .map(str::to_ascii_uppercase);

        let background = entry
            .background
            .as_deref()
            .filter(|hex| is_valid_hex_color(hex))
            .map(str::to_ascii_uppercase);

        let rule_idx = i as i64;
        for raw_scope in scopes {
            let trimmed = js_trim(raw_scope);
            if trimmed.is_empty() {
                result.push(ParsedThemeRule {
                    scope: String::new(),
                    parent_scopes: None,
                    exclusion: None,
                    exclusion_key: None,
                    index: rule_idx,
                    font_style,
                    foreground: foreground.clone(),
                    background: background.clone(),
                });
                continue;
            }

            let toks = tokenize_selector(trimmed);
            if has_complex_selector_tokens(&toks) {
                for (path, excl) in parse_complex_selector(trimmed) {
                    if let Some((last, rest)) = path.split_last() {
                        let parent_scopes =
                            (!rest.is_empty()).then(|| rest.iter().rev().cloned().collect());
                        let excl_key = excl.as_ref().map(exclusion_key);
                        result.push(ParsedThemeRule {
                            scope: last.clone(),
                            parent_scopes,
                            exclusion: excl,
                            exclusion_key: excl_key,
                            index: rule_idx,
                            font_style,
                            foreground: foreground.clone(),
                            background: background.clone(),
                        });
                    }
                }
            } else {
                let segments: Vec<&str> = trimmed.split(' ').collect();
                if let Some((last, rest)) = segments.split_last() {
                    let parent_scopes = (!rest.is_empty())
                        .then(|| rest.iter().rev().map(|s| (*s).to_string()).collect());
                    result.push(ParsedThemeRule {
                        scope: (*last).to_string(),
                        parent_scopes,
                        exclusion: None,
                        exclusion_key: None,
                        index: rule_idx,
                        font_style,
                        foreground: foreground.clone(),
                        background: background.clone(),
                    });
                }
            }
        }
    }
    result
}

fn accept_overwrite(
    rule: &mut TrieRule,
    scope_depth: usize,
    font_style: i32,
    foreground: usize,
    background: usize,
    index: i64,
) {
    if rule.scope_depth <= scope_depth {
        rule.scope_depth = scope_depth;
    }
    if font_style != FONT_STYLE_NOT_SET {
        rule.font_style = font_style;
        rule.font_style_index = index;
    }
    if foreground != 0 {
        rule.foreground = foreground;
        rule.foreground_index = index;
    }
    if background != 0 {
        rule.background = background;
        rule.background_index = index;
    }
    if index > rule.rule_index {
        rule.rule_index = index;
    }
}

fn cmp_by_specificity(a: &TrieRule, b: &TrieRule) -> Ordering {
    if a.scope_depth != b.scope_depth {
        return b.scope_depth.cmp(&a.scope_depth);
    }
    let mut a_idx = 0;
    let mut b_idx = 0;
    loop {
        if a.parent_scopes.get(a_idx).map(String::as_str) == Some(">") {
            a_idx += 1;
        }
        if b.parent_scopes.get(b_idx).map(String::as_str) == Some(">") {
            b_idx += 1;
        }
        if a_idx >= a.parent_scopes.len() || b_idx >= b.parent_scopes.len() {
            break;
        }
        let ord = utf16_len(&b.parent_scopes[b_idx]).cmp(&utf16_len(&a.parent_scopes[a_idx]));
        if ord != Ordering::Equal {
            return ord;
        }
        a_idx += 1;
        b_idx += 1;
    }
    b.parent_scopes.len().cmp(&a.parent_scopes.len())
}

fn insert_into_trie(node: &mut TrieNode, scope_depth: usize, scope: &str, spec: &InsertSpec<'_>) {
    if scope.is_empty() {
        if let Some(ex) = spec.exclusion {
            let ps: Vec<String> = spec
                .parent_scopes
                .map(<[String]>::to_vec)
                .unwrap_or_default();
            for existing in &mut node.exclusion_rules {
                if existing.exclusion_key.as_deref() == spec.excl_key
                    && str_arr_cmp(Some(&existing.parent_scopes), Some(&ps)) == Ordering::Equal
                {
                    accept_overwrite(
                        existing,
                        scope_depth,
                        spec.font_style,
                        spec.foreground,
                        spec.background,
                        spec.rule_index,
                    );
                    return;
                }
            }
            let (fs, fs_idx) = if spec.font_style == FONT_STYLE_NOT_SET {
                (node.main_rule.font_style, node.main_rule.font_style_index)
            } else {
                (spec.font_style, spec.rule_index)
            };
            let (fg, fg_idx) = if spec.foreground == 0 {
                (node.main_rule.foreground, node.main_rule.foreground_index)
            } else {
                (spec.foreground, spec.rule_index)
            };
            let (bg, bg_idx) = if spec.background == 0 {
                (node.main_rule.background, node.main_rule.background_index)
            } else {
                (spec.background, spec.rule_index)
            };
            node.exclusion_rules.push(TrieRule {
                scope_depth,
                parent_scopes: ps,
                exclusion: Some(ex.clone()),
                exclusion_key: spec.excl_key.map(str::to_string),
                font_style: fs,
                foreground: fg,
                background: bg,
                font_style_index: fs_idx,
                foreground_index: fg_idx,
                background_index: bg_idx,
                rule_index: spec.rule_index,
            });
            return;
        }

        let Some(ps) = spec.parent_scopes else {
            accept_overwrite(
                &mut node.main_rule,
                scope_depth,
                spec.font_style,
                spec.foreground,
                spec.background,
                spec.rule_index,
            );
            return;
        };

        for existing in &mut node.rules_with_parent_scopes {
            if str_arr_cmp(Some(&existing.parent_scopes), Some(ps)) == Ordering::Equal {
                accept_overwrite(
                    existing,
                    scope_depth,
                    spec.font_style,
                    spec.foreground,
                    spec.background,
                    spec.rule_index,
                );
                return;
            }
        }

        let (fs, fs_idx) = if spec.font_style == FONT_STYLE_NOT_SET {
            (node.main_rule.font_style, node.main_rule.font_style_index)
        } else {
            (spec.font_style, spec.rule_index)
        };
        let (fg, fg_idx) = if spec.foreground == 0 {
            (node.main_rule.foreground, node.main_rule.foreground_index)
        } else {
            (spec.foreground, spec.rule_index)
        };
        let (bg, bg_idx) = if spec.background == 0 {
            (node.main_rule.background, node.main_rule.background_index)
        } else {
            (spec.background, spec.rule_index)
        };
        node.rules_with_parent_scopes.push(TrieRule {
            scope_depth,
            parent_scopes: ps.to_vec(),
            exclusion: None,
            exclusion_key: None,
            font_style: fs,
            foreground: fg,
            background: bg,
            font_style_index: fs_idx,
            foreground_index: fg_idx,
            background_index: bg_idx,
            rule_index: spec.rule_index,
        });
        return;
    }

    let (head, tail) = match scope.find('.') {
        Some(idx) => (&scope[..idx], &scope[idx + 1..]),
        None => (scope, ""),
    };

    if !node.children.contains_key(head) {
        let child = TrieNode {
            main_rule: node.main_rule.clone(),
            rules_with_parent_scopes: node.rules_with_parent_scopes.clone(),
            exclusion_rules: node.exclusion_rules.clone(),
            children: HashMap::new(),
        };
        node.children.insert(head.to_string(), child);
    }

    if let Some(child) = node.children.get_mut(head) {
        insert_into_trie(child, scope_depth + 1, tail, spec);
    }
}

fn lookup_trie_node<'a>(mut curr: &'a TrieNode, mut rest: &str) -> &'a TrieNode {
    while !rest.is_empty() {
        let (head, tail) = match rest.find('.') {
            Some(idx) => (&rest[..idx], &rest[idx + 1..]),
            None => (rest, ""),
        };
        let Some(child) = curr.children.get(head) else {
            break;
        };
        curr = child;
        rest = tail;
    }
    curr
}

fn get_type_hierarchy(token_type: &str, super_types: &HashMap<String, String>) -> Vec<String> {
    let mut hierarchy = vec![token_type.to_string()];
    let mut seen: HashSet<&str> = HashSet::new();
    seen.insert(token_type);
    let mut curr = token_type;
    while let Some(sup) = super_types.get(curr) {
        if !seen.insert(sup.as_str()) {
            break;
        }
        hierarchy.push(sup.clone());
        curr = sup.as_str();
    }
    hierarchy
}

fn score_selector_slice<S: AsRef<str>>(
    sel: &SemanticTokenSelector,
    token_type: &str,
    modifiers: &[S],
    language: &str,
    super_types: &HashMap<String, String>,
) -> i32 {
    if sel.token_type.is_empty() {
        return -1;
    }
    let mut score: i32 = 0;
    if let Some(sel_lang) = &sel.language {
        if sel_lang != language {
            return -1;
        }
        score += 10;
    }
    if sel.token_type != "*" {
        let hierarchy = get_type_hierarchy(token_type, super_types);
        let Some(level) = hierarchy.iter().position(|t| t == &sel.token_type) else {
            return -1;
        };
        score += 100 - (level as i32);
    }
    for m in &sel.modifiers {
        if !modifiers.iter().any(|tm| tm.as_ref() == m) {
            return -1;
        }
    }
    score + (sel.modifiers.len() as i32) * 100
}

fn update_prop<T: Clone>(
    best_score: &mut i32,
    target: &mut Option<T>,
    match_score: i32,
    incoming: Option<&T>,
) {
    if *best_score <= match_score {
        if let Some(val) = incoming {
            *best_score = match_score;
            *target = Some(val.clone());
        }
    }
}

fn apply_semantic_style(
    result: &mut ResolvedSemanticStyle,
    scores: &mut SemanticScores,
    match_score: i32,
    style: &ResolvedSemanticStyle,
) {
    update_prop(
        &mut scores.foreground,
        &mut result.foreground,
        match_score,
        style.foreground.as_ref(),
    );
    update_prop(
        &mut scores.bold,
        &mut result.bold,
        match_score,
        style.bold.as_ref(),
    );
    update_prop(
        &mut scores.italic,
        &mut result.italic,
        match_score,
        style.italic.as_ref(),
    );
    update_prop(
        &mut scores.underline,
        &mut result.underline,
        match_score,
        style.underline.as_ref(),
    );
    update_prop(
        &mut scores.strikethrough,
        &mut result.strikethrough,
        match_score,
        style.strikethrough.as_ref(),
    );
}

const DEFAULT_SEMANTIC_PROBES: &[(&str, &[&[&str]])] = &[
    ("comment", &[&["comment"]]),
    ("string", &[&["string"]]),
    ("keyword", &[&["keyword.control"]]),
    ("number", &[&["constant.numeric"]]),
    ("regexp", &[&["constant.regexp"]]),
    ("operator", &[&["keyword.operator"]]),
    ("namespace", &[&["entity.name.namespace"]]),
    ("type", &[&["entity.name.type"], &["support.type"]]),
    ("struct", &[&["entity.name.type.struct"]]),
    ("class", &[&["entity.name.type.class"], &["support.class"]]),
    ("interface", &[&["entity.name.type.interface"]]),
    ("enum", &[&["entity.name.type.enum"]]),
    ("typeParameter", &[&["entity.name.type.parameter"]]),
    (
        "function",
        &[&["entity.name.function"], &["support.function"]],
    ),
    (
        "method",
        &[&["entity.name.function.member"], &["support.function"]],
    ),
    ("macro", &[&["entity.name.function.preprocessor"]]),
    (
        "variable",
        &[&["variable.other.readwrite"], &["entity.name.variable"]],
    ),
    ("parameter", &[&["variable.parameter"]]),
    ("property", &[&["variable.other.property"]]),
    ("enumMember", &[&["variable.other.enummember"]]),
    ("event", &[&["variable.other.event"]]),
    (
        "decorator",
        &[&["entity.name.decorator"], &["entity.name.function"]],
    ),
    ("variable.readonly", &[&["variable.other.constant"]]),
    (
        "property.readonly",
        &[&["variable.other.constant.property"]],
    ),
    ("type.defaultLibrary", &[&["support.type"]]),
    ("class.defaultLibrary", &[&["support.class"]]),
    ("interface.defaultLibrary", &[&["support.class"]]),
    (
        "variable.defaultLibrary",
        &[&["support.variable"], &["support.other.variable"]],
    ),
    ("variable.defaultLibrary.readonly", &[&["support.constant"]]),
    ("property.defaultLibrary", &[&["support.variable.property"]]),
    (
        "property.defaultLibrary.readonly",
        &[&["support.constant.property"]],
    ),
    ("function.defaultLibrary", &[&["support.function"]]),
    ("member.defaultLibrary", &[&["support.function"]]),
];

#[cfg(test)]
mod tests {
    use super::*;

    fn tm_rule(
        scopes: &[&str],
        fg: Option<&str>,
        bg: Option<&str>,
        font_style: Option<&str>,
    ) -> TextMateRule {
        TextMateRule {
            scopes: scopes.iter().map(|s| (*s).to_string()).collect(),
            foreground: fg.map(str::to_string),
            background: bg.map(str::to_string),
            font_style: font_style.map(str::to_string),
        }
    }

    #[test]
    fn test_prefix_and_hex_validation() {
        assert!(scope_matches_prefix("keyword.control.flow.rust", "keyword"));
        assert!(scope_matches_prefix(
            "keyword.control.flow.rust",
            "keyword.control"
        ));
        assert!(scope_matches_prefix("keyword", "keyword"));
        assert!(!scope_matches_prefix("keywords", "keyword"));
        assert!(!scope_matches_prefix("keywords.control", "keyword"));
        assert!(!scope_matches_prefix("keyword_other", "keyword"));
        assert!(!scope_matches_prefix("", "keyword"));
        assert!(!scope_matches_prefix("keyword", ""));
        assert!(scope_matches_prefix(
            "comment.line.double-slash.rs",
            "comment.line.double-slash"
        ));
        assert!(scope_matches_prefix("source.c++.embedded", "source.c++"));

        assert!(is_valid_hex_color("#fff"));
        assert!(is_valid_hex_color("#aBcD"));
        assert!(is_valid_hex_color("#1e1e1e"));
        assert!(is_valid_hex_color("#12345678"));
        assert!(!is_valid_hex_color("#12345"));
        assert!(!is_valid_hex_color("123456"));
        assert!(!is_valid_hex_color("#gggggg"));
        assert!(!is_valid_hex_color("red"));
    }

    #[test]
    fn test_font_style_bits_roundtrip_and_parsing() {
        let all = FontStyle::from_str_lossy("bold italic underline strikethrough");
        assert!(all.italic && all.bold && all.underline && all.strikethrough);
        assert_eq!(all.bits(), 15);
        assert_eq!(FontStyle::from_bits(15), all);
        assert_eq!(all.to_style_string(), "italic bold underline strikethrough");
        assert_eq!(all.to_string(), "italic bold underline strikethrough");

        let empty = FontStyle::from_str_lossy("");
        assert_eq!(empty, FontStyle::NONE);
        assert!(empty.is_empty());
        assert_eq!(empty.bits(), 0);
        assert_eq!(empty.to_style_string(), "");
    }

    #[test]
    fn test_dark_plus_specificity_and_stack_depth() {
        let rules = vec![
            tm_rule(
                &["comment", "punctuation.definition.comment"],
                Some("#6A9955"),
                None,
                None,
            ),
            tm_rule(&["keyword"], Some("#569CD6"), None, None),
            tm_rule(&["keyword.control"], Some("#C586C0"), None, None),
            tm_rule(&["keyword.operator"], Some("#D4D4D4"), None, None),
            tm_rule(
                &["keyword.operator.new, keyword.operator.expression"],
                Some("#569CD6"),
                None,
                None,
            ),
            tm_rule(
                &["entity.name.function", "support.function"],
                Some("#DCDCAA"),
                None,
                None,
            ),
            tm_rule(
                &["meta.function.rust"],
                Some("#FF0000"),
                None,
                Some("italic"),
            ),
        ];
        let matcher = TextMateThemeMatcher::with_defaults(&rules, Some("#d4d4d4"), Some("#1e1e1e"));
        assert_eq!(matcher.defaults().foreground.as_deref(), Some("#D4D4D4"));
        assert_eq!(matcher.defaults().background.as_deref(), Some("#1E1E1E"));

        // Deeper stack level (`entity.name.function.rust`) beats shallower (`meta.function.rust`)
        // for foreground while inheriting `italic` from the enclosing `meta.function.rust`.
        let fn_style = matcher.match_scope_stack(&[
            "source.rust",
            "meta.function.rust",
            "entity.name.function.rust",
        ]);
        assert_eq!(fn_style.foreground.as_deref(), Some("#DCDCAA"));
        assert_eq!(
            fn_style.font_style,
            Some(FontStyle {
                italic: true,
                ..FontStyle::NONE
            })
        );

        // Segment-prefix specificity: keyword.operator.new (3) > keyword.operator (2) > keyword (1)
        let kw_new = matcher.match_scope_str("source.ts keyword.operator.new.ts");
        assert_eq!(kw_new.foreground.as_deref(), Some("#569CD6"));

        let kw_ctrl = matcher.match_scope_str("source.rs keyword.control.flow.rs");
        assert_eq!(kw_ctrl.foreground.as_deref(), Some("#C586C0"));

        // Non-boundary scope must NOT match `keyword`
        let non_match = matcher.match_scope_str("source.rs keywords.custom");
        assert_eq!(non_match.foreground.as_deref(), Some("#D4D4D4"));
    }

    #[test]
    fn test_font_style_reset_vs_inherit_and_backgrounds() {
        let rules = vec![
            tm_rule(&["comment"], Some("#5C6370"), None, Some("italic")),
            tm_rule(&["comment.block.documentation"], None, None, Some("")),
            tm_rule(&["keyword"], Some("#859900"), None, Some("bold")),
            tm_rule(&["keyword.control"], Some("#CB4B16"), None, None),
            tm_rule(&["keyword.control.flow"], None, None, Some("")),
            tm_rule(&["invalid"], Some("#F8F8F0"), Some("#F92672"), Some("")),
            tm_rule(
                &["invalid.deprecated"],
                Some("#F8F8F0"),
                Some("#AE81FF"),
                None,
            ),
        ];
        let matcher = TextMateThemeMatcher::new(&rules);

        // `comment.block.documentation` resets italic to NONE while inheriting foreground #5C6370.
        let doc = matcher.match_scope_stack(&["source.rs", "comment.block.documentation.rs"]);
        assert_eq!(doc.foreground.as_deref(), Some("#5C6370"));
        assert_eq!(doc.font_style, Some(FontStyle::NONE));

        // `keyword.control` inherits bold from `keyword`; `keyword.control.flow` resets bold and
        // inherits `#CB4B16` from `keyword.control`.
        let kw_ctrl = matcher.match_scope_stack(&["source.rs", "keyword.control.if.rs"]);
        assert_eq!(kw_ctrl.foreground.as_deref(), Some("#CB4B16"));
        assert_eq!(
            kw_ctrl.font_style,
            Some(FontStyle {
                bold: true,
                ..FontStyle::NONE
            })
        );

        let kw_flow = matcher.match_scope_stack(&["source.rs", "keyword.control.flow.rs"]);
        assert_eq!(kw_flow.foreground.as_deref(), Some("#CB4B16"));
        assert_eq!(kw_flow.font_style, Some(FontStyle::NONE));

        // Background color override + inheritance
        let inv = matcher.match_scope_stack(&["source.js", "invalid.deprecated.js"]);
        assert_eq!(inv.foreground.as_deref(), Some("#F8F8F0"));
        assert_eq!(inv.background.as_deref(), Some("#AE81FF"));
        assert_eq!(inv.font_style, Some(FontStyle::NONE));
    }

    #[test]
    fn test_descendant_chains_child_combinator_and_tie_breaking() {
        let rules = vec![
            tm_rule(&["variable"], Some("#111111"), None, Some("bold")),
            tm_rule(&["source.js variable"], Some("#222222"), None, None),
            tm_rule(&["variable.other"], None, None, Some("italic")),
            tm_rule(
                &["source.js meta.alpha.one meta.b variable.special"],
                Some("#444444"),
                None,
                None,
            ),
            tm_rule(
                &["source.js meta.b variable.special"],
                Some("#555555"),
                None,
                None,
            ),
            tm_rule(&["meta.b variable.special"], Some("#555550"), None, None),
            tm_rule(
                &["meta.block > variable.direct"],
                Some("#666666"),
                None,
                None,
            ),
            // Last-wins tie-breaking for equal specificity
            tm_rule(&["entity.name.function"], Some("#A6E22E"), None, None),
            tm_rule(
                &["entity.name.function"],
                Some("#A6E22F"),
                None,
                Some("bold"),
            ),
        ];
        let matcher = TextMateThemeMatcher::new(&rules);

        // Exact `vscode-textmate` trie semantics: depth-2 `variable.other` beats depth-1 `source.js variable`
        // and inherits foreground `#111111` from `_mainRule` (`variable`).
        let v = matcher.match_scope_stack(&["source.js", "meta.block.js", "variable.other.js"]);
        assert_eq!(v.foreground.as_deref(), Some("#111111"));
        assert_eq!(
            v.font_style,
            Some(FontStyle {
                italic: true,
                ..FontStyle::NONE
            })
        );

        // More specific / more parent scopes win when deeper parent scopes match
        let deep = matcher.match_scope_stack(&[
            "source.js",
            "meta.alpha.one",
            "meta.b",
            "variable.special",
        ]);
        assert_eq!(deep.foreground.as_deref(), Some("#444444"));
        let mid = matcher.match_scope_stack(&["source.js", "meta.b", "variable.special"]);
        assert_eq!(mid.foreground.as_deref(), Some("#555555"));
        let shallow = matcher.match_scope_stack(&["source.ts", "meta.b", "variable.special"]);
        assert_eq!(shallow.foreground.as_deref(), Some("#555550"));

        // Child combinator `>` requires immediate parent
        let direct = matcher.match_scope_stack(&["source.js", "meta.block", "variable.direct"]);
        assert_eq!(direct.foreground.as_deref(), Some("#666666"));
        let indirect = matcher.match_scope_stack(&[
            "source.js",
            "meta.block",
            "meta.inner",
            "variable.direct",
        ]);
        // `meta.block > variable.direct` does not match, falling back to `source.js variable` (#222222)
        assert_eq!(indirect.foreground.as_deref(), Some("#222222"));

        // Equal specificity tie-break: last rule in theme wins
        let func = matcher.match_scope_stack(&["source.rs", "entity.name.function.rs"]);
        assert_eq!(func.foreground.as_deref(), Some("#A6E22F"));
        assert_eq!(
            func.font_style,
            Some(FontStyle {
                bold: true,
                ..FontStyle::NONE
            })
        );
    }

    #[test]
    fn test_exclusion_selectors_all_forms() {
        let rules = vec![
            tm_rule(&["string"], Some("#CE9178"), None, Some("italic")),
            tm_rule(
                &["string - string.interpolated"],
                Some("#00FF00"),
                None,
                None,
            ),
            tm_rule(
                &["source.js - (comment | string)"],
                Some("#AAAAAA"),
                None,
                None,
            ),
            tm_rule(&["keyword"], Some("#569CD6"), None, None),
            tm_rule(
                &["keyword - keyword.operator"],
                Some("#C586C0"),
                None,
                Some("bold"),
            ),
            tm_rule(
                &["source.py - (string - string.interpolated)"],
                Some("#778899"),
                None,
                None,
            ),
            tm_rule(
                &["(entity.name.function | support.function) - meta.macro"],
                Some("#FFD700"),
                None,
                Some("underline"),
            ),
            tm_rule(
                &["token.info-token - token.info-token.sub"],
                Some("#123456"),
                None,
                None,
            ),
            // Interleaved exclusion followed by unconditional fontStyle-only rule
            tm_rule(&["meta.tag - meta.tag.void"], Some("#ABCDEF"), None, None),
            tm_rule(&["meta.tag"], None, None, Some("bold")),
        ];
        let matcher = TextMateThemeMatcher::new(&rules);

        // Simple exclusion matches non-interpolated string, excluded on interpolated string
        let str_plain = matcher.match_scope_stack(&["source.js", "string.quoted.double.js"]);
        assert_eq!(str_plain.foreground.as_deref(), Some("#00FF00"));
        assert_eq!(
            str_plain.font_style,
            Some(FontStyle {
                italic: true,
                ..FontStyle::NONE
            })
        );

        let str_interp = matcher.match_scope_stack(&[
            "source.js",
            "string.quoted.double.js",
            "string.interpolated.js",
        ]);
        assert_eq!(str_interp.foreground.as_deref(), Some("#CE9178"));

        // Grouped OR exclusion `source.js - (comment | string)`
        assert_eq!(
            matcher
                .match_scope_stack(&["source.js", "variable.other.js"])
                .foreground
                .as_deref(),
            Some("#AAAAAA")
        );
        assert_eq!(
            matcher
                .match_scope_stack(&["source.js", "comment.line.double-slash.js"])
                .foreground,
            None
        );

        // `keyword - keyword.operator`
        let kw_ctrl = matcher.match_scope_stack(&["source.js", "keyword.control.js"]);
        assert_eq!(kw_ctrl.foreground.as_deref(), Some("#C586C0"));
        assert_eq!(kw_ctrl.font_style.map(FontStyle::bits), Some(2));
        let kw_op = matcher.match_scope_stack(&["source.js", "keyword.operator.js"]);
        assert_eq!(kw_op.foreground.as_deref(), Some("#569CD6"));
        assert_eq!(kw_op.font_style, None);

        // Nested exclusion `source.py - (string - string.interpolated)`
        assert_eq!(
            matcher
                .match_scope_stack(&["source.py", "string.quoted.py"])
                .foreground
                .as_deref(),
            Some("#00FF00")
        );
        assert_eq!(
            matcher
                .match_scope_stack(&["source.py", "string.quoted.py", "string.interpolated.py"])
                .foreground
                .as_deref(),
            Some("#CE9178")
        );
        // On a python token inside interpolated string with no overriding foreground on string:
        let py_only = TextMateThemeMatcher::new(&[tm_rule(
            &["source.py - (string - string.interpolated)"],
            Some("#778899"),
            None,
            None,
        )]);
        assert_eq!(
            py_only
                .match_scope_stack(&["source.py", "string.quoted.py"])
                .foreground,
            None
        );
        assert_eq!(
            py_only
                .match_scope_stack(&["source.py", "string.quoted.py", "string.interpolated.py"])
                .foreground
                .as_deref(),
            Some("#778899")
        );

        // Grouped positive OR + exclusion
        let fn_ok = matcher.match_scope_stack(&["source.rust", "support.function.rust"]);
        assert_eq!(fn_ok.foreground.as_deref(), Some("#FFD700"));
        let fn_macro = matcher.match_scope_stack(&[
            "source.rust",
            "meta.macro.rust",
            "entity.name.function.rust",
        ]);
        assert_eq!(fn_macro.foreground, None);

        // Hyphen inside scope name + exclusion operator
        assert_eq!(
            matcher
                .match_scope_stack(&["token.info-token"])
                .foreground
                .as_deref(),
            Some("#123456")
        );
        assert_eq!(
            matcher
                .match_scope_stack(&["token.info-token.sub"])
                .foreground,
            None
        );

        // Interleaved exclusion + unconditional fontStyle rule
        let tag_div = matcher.match_scope_stack(&["text.html", "meta.tag.div"]);
        assert_eq!(tag_div.foreground.as_deref(), Some("#ABCDEF"));
        assert_eq!(tag_div.font_style.map(FontStyle::bits), Some(2));
        let tag_void = matcher.match_scope_stack(&["text.html", "meta.tag.void"]);
        assert_eq!(tag_void.foreground, None);
        assert_eq!(tag_void.font_style.map(FontStyle::bits), Some(2));
    }

    #[test]
    fn test_semantic_selector_parsing_and_exact_vscode_scoring() {
        assert_eq!(SemanticTokenSelector::parse(""), None);
        assert_eq!(SemanticTokenSelector::parse(".readonly"), None);
        assert_eq!(SemanticTokenSelector::parse(":rust"), None);

        let s = SemanticTokenSelector::parse("variable.static.readonly:rust").unwrap();
        assert_eq!(s.token_type, "variable");
        assert_eq!(s.language.as_deref(), Some("rust"));
        assert_eq!(s.id(), "variable.readonly.static:rust");

        assert_eq!(
            SemanticTokenSelector::parse("*")
                .unwrap()
                .score("variable", &[], "rust"),
            0
        );
        assert_eq!(
            SemanticTokenSelector::parse("*:rust")
                .unwrap()
                .score("variable", &[], "rust"),
            10
        );
        assert_eq!(
            SemanticTokenSelector::parse("*:python")
                .unwrap()
                .score("variable", &[], "rust"),
            -1
        );
        assert_eq!(
            SemanticTokenSelector::parse("variable")
                .unwrap()
                .score("variable", &[], "rust"),
            100
        );
        assert_eq!(
            SemanticTokenSelector::parse("*.readonly").unwrap().score(
                "variable",
                &["readonly"],
                "rust"
            ),
            100
        );
        assert_eq!(
            SemanticTokenSelector::parse("variable:rust")
                .unwrap()
                .score("variable", &[], "rust"),
            110
        );
        assert_eq!(
            SemanticTokenSelector::parse("*.readonly:rust")
                .unwrap()
                .score("variable", &["readonly"], "rust"),
            110
        );
        assert_eq!(
            SemanticTokenSelector::parse("variable.readonly")
                .unwrap()
                .score("variable", &["readonly", "static"], "rust"),
            200
        );
        assert_eq!(
            SemanticTokenSelector::parse("variable.readonly.static:rust")
                .unwrap()
                .score("variable", &["readonly", "static"], "rust"),
            310
        );
        // Built-in superType: `member` -> `method` scores 99
        assert_eq!(
            SemanticTokenSelector::parse("method")
                .unwrap()
                .score("member", &[], "typescript"),
            99
        );
        assert_eq!(
            SemanticTokenSelector::parse("member")
                .unwrap()
                .score("member", &[], "typescript"),
            100
        );
    }

    #[test]
    fn test_semantic_matcher_resolution_tie_breaking_and_font_style_override() {
        let rules = vec![
            SemanticTokenRule {
                selector: "variable".into(),
                style: SemanticTokenStyle {
                    foreground: Some("#9CDCFE".into()),
                    italic: Some(true),
                    ..Default::default()
                },
            },
            SemanticTokenRule {
                selector: "*.readonly".into(),
                style: SemanticTokenStyle {
                    bold: Some(true),
                    ..Default::default()
                },
            },
            SemanticTokenRule {
                selector: "variable.readonly".into(),
                style: SemanticTokenStyle {
                    foreground: Some("#4FC1FF".into()),
                    italic: Some(false),
                    ..Default::default()
                },
            },
            SemanticTokenRule {
                selector: "variable.readonly:rust".into(),
                style: SemanticTokenStyle {
                    font_style: Some(String::new()), // resets all 4 booleans to Some(false)
                    bold: Some(true),                // ignored because fontStyle is present
                    ..Default::default()
                },
            },
            SemanticTokenRule {
                selector: "*.deprecated".into(),
                style: SemanticTokenStyle {
                    strikethrough: Some(true),
                    ..Default::default()
                },
            },
        ];
        let mut matcher = SemanticTokenMatcher::new(&rules);

        let ts = matcher.match_token("variable", &["readonly", "deprecated"], "typescript");
        assert_eq!(
            ts,
            ResolvedSemanticStyle {
                foreground: Some("#4FC1FF".into()),
                bold: Some(true),
                italic: Some(false),
                underline: None,
                strikethrough: Some(true),
            }
        );

        // `variable.readonly:rust` scores 210 and its `fontStyle: ""` clears all 4 flags!
        let rs = matcher.match_token("variable", &["readonly", "deprecated"], "rust");
        assert_eq!(
            rs,
            ResolvedSemanticStyle {
                foreground: Some("#4FC1FF".into()),
                bold: Some(false),
                italic: Some(false),
                underline: Some(false),
                strikethrough: Some(false),
            }
        );

        // Custom superType + cycle safety
        matcher.register_super_type("customVar", "variable");
        matcher.register_super_type("cycA", "cycB");
        matcher.register_super_type("cycB", "cycA");
        let no_mods: &[&str] = &[];
        let custom = matcher.match_token("customVar", no_mods, "rust");
        assert_eq!(custom.foreground.as_deref(), Some("#9CDCFE"));
        assert_eq!(custom.italic, Some(true));
        let cyc = matcher.match_token("cycA", no_mods, "rust");
        assert_eq!(cyc, ResolvedSemanticStyle::default());

        // Verify &[String] works as well as &[&str]
        let owned_mods = vec!["readonly".to_string()];
        let owned_res = matcher.match_token("variable", &owned_mods, "typescript");
        assert_eq!(owned_res.foreground.as_deref(), Some("#4FC1FF"));
        assert_eq!(owned_res.bold, Some(true));

        // Equal score tie-break (both `variable` and `*.readonly` score 100 -> last-wins)
        let tie_matcher = SemanticTokenMatcher::new(&[
            SemanticTokenRule {
                selector: "variable".into(),
                style: SemanticTokenStyle::from_foreground("#111111"),
            },
            SemanticTokenRule {
                selector: "*.readonly".into(),
                style: SemanticTokenStyle::from_foreground("#222222"),
            },
        ]);
        assert_eq!(
            tie_matcher
                .match_token("variable", &["readonly"], "rust")
                .foreground
                .as_deref(),
            Some("#222222")
        );

        // `apply_over` merges semantic style on top of base TextMate style
        let base = ResolvedTokenStyle {
            foreground: Some("#D4D4D4".into()),
            background: Some("#1E1E1E".into()),
            font_style: Some(FontStyle {
                underline: true,
                italic: true,
                ..FontStyle::NONE
            }),
        };
        let overlaid = ts.apply_over(&base);
        assert_eq!(overlaid.foreground.as_deref(), Some("#4FC1FF"));
        assert_eq!(overlaid.background.as_deref(), Some("#1E1E1E"));
        assert_eq!(
            overlaid.font_style,
            Some(FontStyle {
                italic: false,
                bold: true,
                underline: true,
                strikethrough: true,
            })
        );
    }

    #[test]
    fn test_semantic_fallback_to_textmate_probes() {
        let tm = TextMateThemeMatcher::new(&[
            tm_rule(&["comment"], Some("#5C6370"), None, Some("italic")),
            tm_rule(&["variable.other.constant"], Some("#4FC1FF"), None, None),
            tm_rule(&["support.function"], Some("#DCDCAA"), None, None),
        ]);
        let sem = SemanticTokenMatcher::new(&[SemanticTokenRule {
            selector: "*.deprecated".into(),
            style: SemanticTokenStyle {
                strikethrough: Some(true),
                ..Default::default()
            },
        }]);

        let resolved = sem.match_token_with_textmate_fallback(
            "variable",
            &["readonly", "deprecated"],
            "typescript",
            &tm,
        );
        assert_eq!(resolved.foreground.as_deref(), Some("#4FC1FF"));
        assert_eq!(resolved.strikethrough, Some(true));

        // Explicit semantic foreground locks it while unset italic falls back to TextMate `comment`
        let sem_override = SemanticTokenMatcher::new(&[SemanticTokenRule {
            selector: "comment".into(),
            style: SemanticTokenStyle::from_foreground("#FFFFFF"),
        }]);
        let no_mods: &[&str] = &[];
        let comment =
            sem_override.match_token_with_textmate_fallback("comment", no_mods, "rust", &tm);
        assert_eq!(comment.foreground.as_deref(), Some("#FFFFFF"));
        assert_eq!(comment.italic, Some(true));

        // `member.defaultLibrary` probes `support.function`
        let member_dl = sem.match_token_with_textmate_fallback(
            "member",
            &["defaultLibrary"],
            "typescript",
            &tm,
        );
        assert_eq!(member_dl.foreground.as_deref(), Some("#DCDCAA"));
    }

    #[test]
    fn test_default_rules_empty_stack_and_invalid_hex_ignored() {
        let rules = vec![
            tm_rule(&[], Some("#abc"), Some("#1234"), Some("italic")),
            tm_rule(&[",keyword,"], Some("not-a-color"), None, Some("bold")),
            tm_rule(&[], Some("#def"), None, None),
        ];
        let matcher = TextMateThemeMatcher::with_defaults(&rules, Some("#000000"), Some("#ffffff"));

        // Scope-less rules override `with_defaults`, with later scope-less rule winning per field
        assert_eq!(matcher.defaults().foreground.as_deref(), Some("#DEF"));
        assert_eq!(matcher.defaults().background.as_deref(), Some("#1234"));
        assert_eq!(
            matcher.defaults().font_style,
            Some(FontStyle {
                italic: true,
                ..FontStyle::NONE
            })
        );

        let empty_stack: &[&str] = &[];
        assert_eq!(&matcher.match_scope_stack(empty_stack), matcher.defaults());

        // Invalid hex color `"not-a-color"` is ignored while `bold` applies
        let kw = matcher.match_scope_stack(&["keyword.control"]);
        assert_eq!(kw.foreground.as_deref(), Some("#DEF"));
        assert_eq!(
            kw.font_style,
            Some(FontStyle {
                bold: true,
                ..FontStyle::NONE
            })
        );
    }

    #[test]
    fn test_one_dark_pro_and_monokai_stack_inheritance() {
        let one_dark = TextMateThemeMatcher::with_defaults(
            &[
                tm_rule(&["string"], Some("#98C379"), None, None),
                tm_rule(&["meta.template.expression"], Some("#ABB2BF"), None, None),
                tm_rule(&["variable"], Some("#E06C75"), None, None),
                tm_rule(
                    &["variable.parameter.function.language.special.self.python"],
                    Some("#E5C07B"),
                    None,
                    Some("italic bold"),
                ),
            ],
            Some("#ABB2BF"),
            Some("#282C34"),
        );

        let interp_var = one_dark.match_scope_stack(&[
            "source.ts",
            "string.template.ts",
            "meta.template.expression.ts",
            "variable.other.ts",
        ]);
        assert_eq!(interp_var.foreground.as_deref(), Some("#E06C75"));

        let py_self = one_dark.match_scope_stack(&[
            "source.python",
            "meta.function.python",
            "variable.parameter.function.language.special.self.python",
        ]);
        assert_eq!(py_self.foreground.as_deref(), Some("#E5C07B"));
        assert_eq!(py_self.font_style.map(FontStyle::bits), Some(3));
    }

    #[test]
    fn test_semantic_extend_rules_user_customizations_and_to_font_style() {
        let mut matcher = SemanticTokenMatcher::new(&[SemanticTokenRule {
            selector: "variable.readonly".into(),
            style: SemanticTokenStyle {
                foreground: Some("#4FC1FF".into()),
                bold: Some(true),
                ..Default::default()
            },
        }]);
        // User customization overrides theme rule of identical specificity (last-wins)
        matcher.extend_rules(&[SemanticTokenRule {
            selector: "variable.readonly".into(),
            style: SemanticTokenStyle {
                foreground: Some("#FF00AA".into()),
                underline: Some(true),
                ..Default::default()
            },
        }]);

        let resolved = matcher.match_token("variable", &["readonly"], "rust");
        assert_eq!(resolved.foreground.as_deref(), Some("#FF00AA"));
        assert_eq!(resolved.bold, Some(true));
        assert_eq!(resolved.underline, Some(true));
        assert_eq!(
            resolved.to_font_style(),
            Some(FontStyle {
                italic: false,
                bold: true,
                underline: true,
                strikethrough: false,
            })
        );
        assert_eq!(ResolvedSemanticStyle::default().to_font_style(), None);
    }

    #[test]
    fn test_semantic_default_language_parsing_and_all_font_style_combos() {
        let with_default =
            SemanticTokenSelector::parse_with_default_language("variable.readonly", Some("rust"))
                .unwrap();
        assert_eq!(with_default.language.as_deref(), Some("rust"));
        assert_eq!(with_default.id(), "variable.readonly:rust");

        let explicit = SemanticTokenSelector::parse_with_default_language(
            "variable.readonly:python",
            Some("rust"),
        )
        .unwrap();
        assert_eq!(explicit.language.as_deref(), Some("python"));

        let style = SemanticTokenStyle {
            foreground: Some("#aabbcc".into()),
            font_style: Some("italic underline strikethrough".into()),
            bold: Some(true), // overridden by font_style
            ..Default::default()
        };
        let norm = style.normalize();
        assert_eq!(norm.foreground.as_deref(), Some("#AABBCC"));
        assert_eq!(norm.bold, Some(false));
        assert_eq!(norm.italic, Some(true));
        assert_eq!(norm.underline, Some(true));
        assert_eq!(norm.strikethrough, Some(true));
    }

    #[test]
    fn test_semantic_fallback_ignores_editor_and_scopeless_defaults() {
        let no_mods: &[&str] = &[];
        let sem = SemanticTokenMatcher::new(&[]);

        // Case 1: TextMateThemeMatcher constructed with editor defaults via `with_defaults(...)`
        let tm_with_editor_defaults = TextMateThemeMatcher::with_defaults(
            &[tm_rule(&["support.type"], Some("#4EC9B0"), None, None)],
            Some("#D4D4D4"),
            Some("#1E1E1E"),
        );
        // `type` probes `["entity.name.type"]` first (no rule), MUST fall through to `["support.type"]`
        let ty = sem.match_token_with_textmate_fallback(
            "type",
            no_mods,
            "typescript",
            &tm_with_editor_defaults,
        );
        assert_eq!(ty.foreground.as_deref(), Some("#4EC9B0"));

        // `macro` probes `["entity.name.function.preprocessor"]` (no rule), MUST stay `None`
        // so `apply_over` does NOT clobber base TextMate highlighting with editor default color
        let mac = sem.match_token_with_textmate_fallback(
            "macro",
            no_mods,
            "rust",
            &tm_with_editor_defaults,
        );
        assert_eq!(mac, ResolvedSemanticStyle::default());

        // Case 2: Theme containing an explicit scope-less default rule (e.g. Monokai/Solarized)
        let tm_with_scopeless = TextMateThemeMatcher::new(&[
            tm_rule(&[], Some("#F8F8F2"), Some("#272822"), Some("italic")),
            tm_rule(&["support.type"], Some("#66D9EF"), None, None),
        ]);
        let ty2 = sem.match_token_with_textmate_fallback(
            "type",
            no_mods,
            "typescript",
            &tm_with_scopeless,
        );
        assert_eq!(ty2.foreground.as_deref(), Some("#66D9EF"));
        assert_eq!(ty2.italic, None);

        let mac2 =
            sem.match_token_with_textmate_fallback("macro", no_mods, "rust", &tm_with_scopeless);
        assert_eq!(mac2, ResolvedSemanticStyle::default());
    }
}
