//! Incremental syntax highlighter with spec-compliant VS Code TextMate & Semantic Token
//! scope resolution (`scope_matcher.rs`) and bounded line caching.

use crate::syntax::registry::GrammarRegistry;
use crate::syntax::scope::{Grammar, GrammarState, SyntaxScope, TokenSpan};
use crate::syntax::semantic::{overlay_semantic_tokens, SemanticTokenOverlay};
#[cfg(feature = "desktop")]
use crate::syntax::treesitter::TreeSitterDocument;
use rustcode_platform::fs::hash_content;
use rustcode_platform::render::Rgba;
use rustcode_platform::theme::{
    ColorTheme, FontStyle, SemanticTokenMatcher, TextMateThemeMatcher,
};
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

const MAX_LINE_CACHE_ENTRIES: usize = 4096;

#[derive(Debug, Clone)]
struct LineCacheEntry {
    tokens: Vec<TokenSpan>,
    end_state: Option<GrammarState>,
    text_hash: u64,
}

pub struct SyntaxHighlighter {
    grammar: Arc<dyn Grammar>,
    theme: ColorTheme,
    tm_matcher: TextMateThemeMatcher,
    sem_matcher: SemanticTokenMatcher,
    scope_style_cache: HashMap<SyntaxScope, (Rgba, Option<Rgba>, Option<FontStyle>)>,
    cache: BTreeMap<usize, LineCacheEntry>,
    semantic_overlay: Option<SemanticTokenOverlay>,
    /// Optional explicit override for TextMate vs `tree-sitter` tokenization precedence.
    /// `None` uses `self.grammar.prefer_over_tree_sitter()` (so extension/user TextMate grammars
    /// take precedence over bundled `tree-sitter`, while built-in grammars allow `tree-sitter`).
    prefer_textmate: Option<bool>,
    #[cfg(feature = "desktop")]
    tree_sitter: Option<TreeSitterDocument>,
}

impl SyntaxHighlighter {
    /// Maximum cached highlighted lines before eviction kicks in.
    pub const MAX_LINE_CACHE_ENTRIES: usize = MAX_LINE_CACHE_ENTRIES;

    pub fn new(grammar: Arc<dyn Grammar>, theme: ColorTheme) -> Self {
        let tm_matcher = theme.build_textmate_matcher();
        let sem_matcher = theme.build_semantic_matcher();
        Self {
            grammar,
            theme,
            tm_matcher,
            sem_matcher,
            scope_style_cache: HashMap::new(),
            cache: BTreeMap::new(),
            semantic_overlay: None,
            prefer_textmate: None,
            #[cfg(feature = "desktop")]
            tree_sitter: None,
        }
    }

    pub fn for_language(lang_id: &str, theme: ColorTheme, registry: &GrammarRegistry) -> Self {
        let grammar = registry
            .get_by_id(lang_id)
            .or_else(|| registry.get_by_id("plaintext"))
            .unwrap_or_else(|| Arc::new(crate::syntax::registry::PlainTextGrammar));
        Self::new(grammar, theme)
    }

    /// Explicitly force TextMate (`Some(true)`), `tree-sitter` (`Some(false)`), or automatic
    /// precedence (`None`: extension/user TextMate grammars override `tree-sitter`).
    pub fn set_prefer_textmate(&mut self, prefer: Option<bool>) {
        if self.prefer_textmate != prefer {
            self.prefer_textmate = prefer;
            self.cache.clear();
        }
    }

    /// Returns `true` when line tokenization will use TextMate / `self.grammar` rather than `tree-sitter`.
    pub fn uses_textmate_precedence(&self) -> bool {
        self.prefer_textmate
            .unwrap_or_else(|| self.grammar.prefer_over_tree_sitter())
    }

    /// Returns `true` when tokenizing line `N` depends on sequential `GrammarState` from lines `0..N`.
    /// When `tree-sitter` is active, any line can be queried directly in random access without warming
    /// up preceding lines.
    pub fn requires_sequential_warmup(&self) -> bool {
        #[cfg(feature = "desktop")]
        {
            if !self.uses_textmate_precedence() && self.tree_sitter.is_some() {
                return false;
            }
        }
        true
    }

    #[cfg(feature = "desktop")]
    pub fn enable_tree_sitter(&mut self, lang_id: &str, initial_text: &str) -> bool {
        if let Ok(doc) = TreeSitterDocument::new(lang_id, initial_text) {
            self.tree_sitter = Some(doc);
            self.cache.clear();
            true
        } else {
            self.tree_sitter = None;
            false
        }
    }

    #[cfg(feature = "desktop")]
    pub fn has_tree_sitter(&self) -> bool {
        self.tree_sitter.is_some()
    }

    #[cfg(feature = "desktop")]
    pub fn sync_tree_sitter_text(&mut self, new_text: &str) {
        if let Some(ts) = self.tree_sitter.as_mut() {
            if ts.text() != new_text {
                ts.sync_text(new_text);
                self.cache.clear();
            }
        }
    }

    #[cfg(feature = "desktop")]
    pub fn apply_tree_sitter_edit(
        &mut self,
        start_byte: usize,
        deleted_len: usize,
        inserted_text: &str,
        new_full_text: &str,
    ) {
        if let Some(ts) = self.tree_sitter.as_mut() {
            ts.apply_byte_edit(start_byte, deleted_len, inserted_text, new_full_text);
            self.cache.clear();
        }
    }

    #[cfg(feature = "desktop")]
    pub fn tree_sitter_document(&self) -> Option<&TreeSitterDocument> {
        self.tree_sitter.as_ref()
    }

    pub fn grammar(&self) -> &Arc<dyn Grammar> {
        &self.grammar
    }

    pub fn set_grammar(&mut self, grammar: Arc<dyn Grammar>) {
        self.grammar = grammar;
        self.scope_style_cache.clear();
        self.cache.clear();
        #[cfg(feature = "desktop")]
        {
            self.tree_sitter = None;
        }
    }

    pub fn theme(&self) -> &ColorTheme {
        &self.theme
    }

    /// Update theme, recompile TextMate/semantic matchers, and drop cached line tokens so every
    /// line is styled from scratch by the new theme: colour and font style (bold, italic,
    /// underline, strikethrough). Re-styling cached tokens in place kept a style the old theme
    /// set where the new theme sets none, e.g. Dracula's italics after going back to Dark+
    /// (hand-test note N7).
    pub fn set_theme(&mut self, theme: ColorTheme) {
        self.tm_matcher = theme.build_textmate_matcher();
        self.sem_matcher = theme.build_semantic_matcher();
        self.scope_style_cache.clear();
        self.theme = theme;
        self.cache.clear();
    }

    /// Invalidate line cache from a specific line index onwards (e.g. after an edit).
    pub fn invalidate_from(&mut self, line_idx: usize) {
        self.cache.split_off(&line_idx);
    }

    /// Incrementally update cached tokenization after an edit replacing
    /// `[start_line, old_end_excl)` with `[start_line, new_end_excl)`.
    ///
    /// Re-tokenizes only the edited lines and preserves cached lines below the edit whenever the
    /// outgoing `GrammarState` is unchanged (stopping propagation like VS Code's TextMate cache).
    /// Falls back to [`Self::invalidate_from`] on large multi-line edits, active semantic overlays,
    /// uncached neighbors, lines exceeding `max_tokenization_line_len`, or `GrammarState` divergence.
    pub fn invalidate_line_edit_incremental(
        &mut self,
        start_line: usize,
        old_end_excl: usize,
        new_end_excl: usize,
        max_tokenization_line_len: usize,
        mut copy_line: impl FnMut(usize, &mut String) -> bool,
    ) {
        const MAX_INCREMENTAL_LINES: usize = 64;
        if self.cache.is_empty()
            || self.semantic_overlay.is_some()
            || old_end_excl < start_line
            || new_end_excl < start_line
            || new_end_excl.saturating_sub(start_line) > MAX_INCREMENTAL_LINES
        {
            self.invalidate_from(start_line);
            return;
        }
        if start_line > 0 && !self.cache.contains_key(&(start_line - 1)) {
            self.invalidate_from(start_line);
            return;
        }
        let prev_tail_end_state: Option<GrammarState> = if old_end_excl > start_line {
            let Some(entry) = self.cache.get(&(old_end_excl - 1)) else {
                self.invalidate_from(start_line);
                return;
            };
            entry.end_state.clone()
        } else if start_line > 0 {
            self.cache
                .get(&(start_line - 1))
                .and_then(|e| e.end_state.clone())
        } else {
            None
        };

        let mut line_buf = String::new();
        if old_end_excl == new_end_excl {
            for l in start_line..old_end_excl {
                self.cache.remove(&l);
            }
            for l in start_line..new_end_excl {
                if !copy_line(l, &mut line_buf) || line_buf.len() > max_tokenization_line_len {
                    self.invalidate_from(l);
                    return;
                }
                let _ = self.get_line_tokens(l, &line_buf);
            }
            let new_tail_end_state = if new_end_excl > start_line {
                self.cache
                    .get(&(new_end_excl - 1))
                    .and_then(|e| e.end_state.clone())
            } else if start_line > 0 {
                self.cache
                    .get(&(start_line - 1))
                    .and_then(|e| e.end_state.clone())
            } else {
                None
            };
            if new_tail_end_state != prev_tail_end_state {
                self.invalidate_from(new_end_excl);
            }
            return;
        }

        let tail = self.cache.split_off(&old_end_excl);
        self.cache.split_off(&start_line);
        for l in start_line..new_end_excl {
            if !copy_line(l, &mut line_buf) || line_buf.len() > max_tokenization_line_len {
                self.invalidate_from(l);
                return;
            }
            let _ = self.get_line_tokens(l, &line_buf);
        }
        let new_tail_end_state = if new_end_excl > start_line {
            self.cache
                .get(&(new_end_excl - 1))
                .and_then(|e| e.end_state.clone())
        } else if start_line > 0 {
            self.cache
                .get(&(start_line - 1))
                .and_then(|e| e.end_state.clone())
        } else {
            None
        };
        if new_tail_end_state == prev_tail_end_state {
            let delta = new_end_excl as isize - old_end_excl as isize;
            for (k, entry) in tail {
                if self.cache.len() >= MAX_LINE_CACHE_ENTRIES {
                    break;
                }
                let shifted = (k as isize + delta) as usize;
                self.cache.insert(shifted, entry);
            }
        }
    }

    /// Clear entire syntax cache.
    pub fn invalidate_all(&mut self) {
        self.cache.clear();
    }

    /// Replace LSP semantic token overlay and invalidate cached lines.
    pub fn set_semantic_tokens(&mut self, overlay: SemanticTokenOverlay) {
        self.semantic_overlay = if overlay.is_empty() {
            None
        } else {
            Some(overlay)
        };
        self.cache.clear();
    }

    /// Clear LSP semantic token overlay and invalidate cached lines.
    pub fn clear_semantic_tokens(&mut self) {
        if self.semantic_overlay.take().is_some() {
            self.cache.clear();
        }
    }

    /// Whether an active LSP semantic token overlay is loaded.
    pub fn has_semantic_tokens(&self) -> bool {
        self.semantic_overlay.is_some()
    }

    /// Number of cached lines.
    pub fn cache_len(&self) -> usize {
        self.cache.len()
    }

    /// Retrieve token spans for a line, tokenizing incrementally if not cached.
    pub fn get_line_tokens(&mut self, line_idx: usize, line_text: &str) -> &[TokenSpan] {
        let text_hash = hash_content(line_text);

        if let Some(entry) = self.cache.get(&line_idx) {
            if entry.text_hash == text_hash {
                return &self.cache[&line_idx].tokens;
            }
        }

        #[cfg(feature = "desktop")]
        let (mut tokens, end_state) =
            match (self.uses_textmate_precedence(), self.tree_sitter.as_ref()) {
                (false, Some(ts)) => (ts.line_tokens(line_idx, line_text), None),
                _ => {
                    let prev_state = if line_idx > 0 {
                        self.cache
                            .get(&(line_idx - 1))
                            .and_then(|e| e.end_state.as_ref())
                    } else {
                        None
                    };
                    self.grammar.tokenize_line_at(line_idx, line_text, prev_state)
                }
            };

        #[cfg(not(feature = "desktop"))]
        let (mut tokens, end_state) = {
            let prev_state = if line_idx > 0 {
                self.cache
                    .get(&(line_idx - 1))
                    .and_then(|e| e.end_state.as_ref())
            } else {
                None
            };
            self.grammar.tokenize_line_at(line_idx, line_text, prev_state)
        };

        if let Some(overlay) = &self.semantic_overlay {
            let sem_spans = overlay.tokens_for_line(line_idx);
            if !sem_spans.is_empty() {
                let lang_id = tokens.first().map_or(0, |t| t.metadata.language_id());
                tokens = overlay_semantic_tokens(tokens, line_text, sem_spans, lang_id);
            }
        }

        // Resolve foreground, background, and fontStyle for each token span via scope_matcher
        let lang_id = self.grammar.language_id();
        for span in &mut tokens {
            if span.tm_scope.is_none() && span.semantic_token.is_none() {
                let (fg, bg, fs_opt) = *self.scope_style_cache.entry(span.scope).or_insert_with(|| {
                    Self::resolve_base_scope_style(&self.tm_matcher, lang_id, span.scope)
                });
                span.color = Some(fg);
                span.background = bg;
                if let Some(fs) = fs_opt {
                    span.metadata = span.metadata.with_font_style(
                        fs.bold,
                        fs.italic,
                        fs.underline,
                        fs.strikethrough,
                    );
                }
            } else {
                Self::apply_span_theme_style(
                    &self.theme,
                    &self.tm_matcher,
                    &self.sem_matcher,
                    lang_id,
                    span,
                );
            }
        }

        // Bound cache capacity for 100 MB+ files by evicting the farthest cached line
        if self.cache.len() >= MAX_LINE_CACHE_ENTRIES && !self.cache.contains_key(&line_idx) {
            let first_key = self.cache.keys().next().copied();
            let last_key = self.cache.keys().next_back().copied();
            if let (Some(fk), Some(lk)) = (first_key, last_key) {
                let evict = if fk.abs_diff(line_idx) >= lk.abs_diff(line_idx) {
                    fk
                } else {
                    lk
                };
                self.cache.remove(&evict);
            }
        }

        self.cache.insert(
            line_idx,
            LineCacheEntry {
                tokens,
                end_state,
                text_hash,
            },
        );

        &self.cache[&line_idx].tokens
    }

    fn build_scope_stack(lang_id: &str, span: &TokenSpan) -> Vec<String> {
        let mut stack = Vec::with_capacity(4);
        if let Some(tm_scope) = &span.tm_scope {
            let parts: Vec<&str> = tm_scope.split_whitespace().collect();
            let has_root = parts
                .first()
                .is_some_and(|p| p.starts_with("source.") || p.starts_with("text."));
            if !has_root && !lang_id.is_empty() && lang_id != "plaintext" {
                stack.push(format!("source.{lang_id}"));
            }
            for part in parts {
                stack.push(part.to_string());
            }
        } else {
            if !lang_id.is_empty() && lang_id != "plaintext" {
                stack.push(format!("source.{lang_id}"));
            }
            let base = span.scope.as_scope_str();
            if base != "text" {
                stack.push(base.to_string());
            }
        }
        stack
    }

    fn resolve_base_scope_style(
        tm_matcher: &TextMateThemeMatcher,
        lang_id: &str,
        scope: SyntaxScope,
    ) -> (Rgba, Option<Rgba>, Option<FontStyle>) {
        let mut stack = Vec::with_capacity(2);
        if !lang_id.is_empty() && lang_id != "plaintext" {
            stack.push(format!("source.{lang_id}"));
        }
        let base = scope.as_scope_str();
        if base != "text" {
            stack.push(base.to_string());
        }
        let tm_without_defaults = tm_matcher.match_scope_stack_without_defaults(&stack);
        let resolved = tm_matcher.match_scope_stack(&stack);
        let matched_theme_fg = tm_without_defaults.foreground.is_some();
        let matched_theme_fs = tm_without_defaults.font_style.is_some();
        let fg = if matched_theme_fg || scope == SyntaxScope::Plain {
            resolved
                .foreground
                .as_deref()
                .and_then(Rgba::from_hex)
                .unwrap_or_else(|| Self::fallback_palette_color(scope))
        } else {
            Self::fallback_palette_color(scope)
        };
        let bg = tm_without_defaults
            .background
            .as_deref()
            .and_then(Rgba::from_hex);
        let fs_opt = matched_theme_fs.then(|| resolved.font_style.unwrap_or(FontStyle::NONE));
        (fg, bg, fs_opt)
    }

    fn apply_span_theme_style(
        theme: &ColorTheme,
        tm_matcher: &TextMateThemeMatcher,
        sem_matcher: &SemanticTokenMatcher,
        lang_id: &str,
        span: &mut TokenSpan,
    ) {
        let scope_stack = Self::build_scope_stack(lang_id, span);
        let tm_without_defaults = tm_matcher.match_scope_stack_without_defaults(&scope_stack);
        let mut resolved = tm_matcher.match_scope_stack(&scope_stack);
        let mut matched_theme_fg = tm_without_defaults.foreground.is_some();
        let mut matched_theme_fs = tm_without_defaults.font_style.is_some();

        if let Some((ref token_type, ref modifiers)) = span.semantic_token {
            if theme.is_semantic_highlighting_enabled() || !theme.semantic_token_colors.is_empty() {
                let mut explicit = sem_matcher.match_token(token_type, modifiers, lang_id);
                let explicit_matched =
                    explicit.foreground.is_some() || explicit.to_font_style().is_some();
                if explicit_matched {
                    if explicit.foreground.is_none() && !matched_theme_fg {
                        let probed = sem_matcher.match_token_with_textmate_fallback(
                            token_type,
                            modifiers,
                            lang_id,
                            tm_matcher,
                        );
                        explicit.foreground = probed.foreground;
                    }
                    if explicit.foreground.is_some() {
                        matched_theme_fg = true;
                    }
                    if explicit.to_font_style().is_some() {
                        matched_theme_fs = true;
                    }
                    resolved = explicit.apply_over(&resolved);
                } else {
                    let probed = sem_matcher.match_token_with_textmate_fallback(
                        token_type,
                        modifiers,
                        lang_id,
                        tm_matcher,
                    );
                    if probed.foreground.is_some() {
                        matched_theme_fg = true;
                    }
                    if probed.to_font_style().is_some() {
                        matched_theme_fs = true;
                    }
                    resolved = probed.apply_over(&resolved);
                }
            }
        }

        // Foreground color: prefer matched theme token color, then editor.foreground for Plain,
        // or VS Code fallback palette when theme has no matching token rule.
        let fg = if matched_theme_fg {
            resolved
                .foreground
                .as_deref()
                .and_then(Rgba::from_hex)
                .unwrap_or_else(|| Self::fallback_palette_color(span.scope))
        } else if span.scope == SyntaxScope::Plain {
            resolved
                .foreground
                .as_deref()
                .and_then(Rgba::from_hex)
                .unwrap_or_else(|| Self::fallback_palette_color(SyntaxScope::Plain))
        } else {
            Self::fallback_palette_color(span.scope)
        };
        span.color = Some(fg);

        // Token background: only apply when explicitly set by a tokenColor rule (not editor.background)
        span.background = tm_without_defaults
            .background
            .as_deref()
            .and_then(Rgba::from_hex);

        // FontStyle: honor explicit theme reset (`fontStyle: ""` -> FontStyle::NONE) vs inherit
        if matched_theme_fs {
            let fs = resolved.font_style.unwrap_or(FontStyle::NONE);
            span.metadata = span
                .metadata
                .with_font_style(fs.bold, fs.italic, fs.underline, fs.strikethrough);
        }
    }

    /// Resolve a `TokenSpan`'s foreground color using `TextMateThemeMatcher` & `SemanticTokenMatcher`.
    pub fn resolve_span_color(theme: &ColorTheme, span: &TokenSpan) -> Rgba {
        let tm_matcher = theme.build_textmate_matcher();
        let sem_matcher = theme.build_semantic_matcher();
        let mut copy = span.clone();
        Self::apply_span_theme_style(theme, &tm_matcher, &sem_matcher, "", &mut copy);
        copy.color
            .unwrap_or_else(|| Self::fallback_palette_color(span.scope))
    }

    /// Resolve a `SyntaxScope` to an `Rgba` foreground color using `TextMateThemeMatcher`.
    pub fn resolve_color(theme: &ColorTheme, scope: SyntaxScope) -> Rgba {
        let matcher = theme.build_textmate_matcher();
        let scope_str = scope.as_scope_str();
        let matched = matcher.match_scope_stack_without_defaults(&[scope_str]);
        if let Some(hex) = matched.foreground.as_deref() {
            if let Some(color) = Rgba::from_hex(hex) {
                return color;
            }
        }
        Self::fallback_palette_color(scope)
    }

    fn fallback_palette_color(scope: SyntaxScope) -> Rgba {
        // VS Code Dark+ default fallback palette
        match scope {
            SyntaxScope::Comment
            | SyntaxScope::CommentLine
            | SyntaxScope::CommentBlock
            | SyntaxScope::CommentDoc => Rgba::from_hex("#6A9955").unwrap(),

            SyntaxScope::Keyword
            | SyntaxScope::KeywordControl
            | SyntaxScope::KeywordOperator
            | SyntaxScope::KeywordOther => Rgba::from_hex("#C586C0").unwrap(),

            SyntaxScope::String | SyntaxScope::StringQuoted | SyntaxScope::StringTemplate => {
                Rgba::from_hex("#CE9178").unwrap()
            }

            SyntaxScope::Number | SyntaxScope::ConstantNumeric => {
                Rgba::from_hex("#B5CEA8").unwrap()
            }

            SyntaxScope::ConstantLanguage => Rgba::from_hex("#4FC1FF").unwrap(),

            SyntaxScope::Type | SyntaxScope::EntityNameType | SyntaxScope::StorageType => {
                Rgba::from_hex("#4EC9B0").unwrap()
            }

            SyntaxScope::Function
            | SyntaxScope::EntityNameFunction
            | SyntaxScope::SupportFunction => Rgba::from_hex("#DCDCAA").unwrap(),

            SyntaxScope::Variable
            | SyntaxScope::VariableParameter
            | SyntaxScope::Property => Rgba::from_hex("#9CDCFE").unwrap(),

            SyntaxScope::Operator => Rgba::from_hex("#D4D4D4").unwrap(),

            SyntaxScope::MarkdownHeading => Rgba::from_hex("#569CD6").unwrap(),
            SyntaxScope::MarkdownBold => Rgba::from_hex("#4FC1FF").unwrap(),
            SyntaxScope::MarkdownItalic => Rgba::from_hex("#9CDCFE").unwrap(),
            SyntaxScope::MarkdownCode => Rgba::from_hex("#CE9178").unwrap(),
            SyntaxScope::MarkdownLink => Rgba::from_hex("#3794FF").unwrap(),

            SyntaxScope::Punctuation
            | SyntaxScope::PunctuationBracket
            | SyntaxScope::PunctuationDelimiter
            | SyntaxScope::Plain => Rgba::from_hex("#D4D4D4").unwrap(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::syntax::rust::RustGrammar;
    use crate::syntax::semantic::SemanticTokenSpan;
    use rustcode_platform::theme::ThemeService;

    #[test]
    fn test_syntax_highlighter_tokenization_and_caching() {
        let grammar = Arc::new(RustGrammar);
        let theme = ThemeService::default_dark_theme();
        let mut highlighter = SyntaxHighlighter::new(grammar, theme);

        let line = "let mut count: i32 = 42; // counter";
        let tokens1 = highlighter.get_line_tokens(0, line);
        assert!(!tokens1.is_empty());

        let keyword_count = tokens1
            .iter()
            .filter(|t| t.scope == SyntaxScope::Keyword)
            .count();
        assert_eq!(keyword_count, 2); // "let", "mut"

        // Tokens have resolved colors
        assert!(tokens1[0].color.is_some());
        let tokens1_len = tokens1.len();

        // Cache hit
        let tokens2_len = highlighter.get_line_tokens(0, line).len();
        assert_eq!(tokens1_len, tokens2_len);

        // Invalidation on edit
        highlighter.invalidate_from(0);
        let tokens3 = highlighter.get_line_tokens(0, "let updated = 1;");
        assert_eq!(tokens3.len(), 5);
    }

    #[test]
    fn test_syntax_highlighter_multiline_block_comments() {
        let grammar = Arc::new(RustGrammar);
        let theme = ThemeService::default_dark_theme();
        let mut highlighter = SyntaxHighlighter::new(grammar, theme);

        let line0 = "/* multiline start";
        let line1 = "middle comment line";
        let line2 = "end of comment */ let x = 10;";

        let t0 = highlighter.get_line_tokens(0, line0);
        assert_eq!(t0[0].scope, SyntaxScope::CommentBlock);

        let t1 = highlighter.get_line_tokens(1, line1);
        assert_eq!(t1[0].scope, SyntaxScope::CommentBlock);

        let t2 = highlighter.get_line_tokens(2, line2);
        assert_eq!(t2[0].scope, SyntaxScope::CommentBlock);
        assert!(t2.iter().any(|t| t.scope == SyntaxScope::Keyword));
    }

    #[test]
    fn test_syntax_highlighter_scope_matcher_font_style_background_and_semantic_tokens() {
        let theme = ThemeService::parse_theme_json(
            r##"{
                "name": "Rich Scope Test",
                "type": "dark",
                "semanticHighlighting": true,
                "colors": {
                    "editor.foreground": "#D4D4D4",
                    "editor.background": "#1E1E1E"
                },
                "tokenColors": [
                    {
                        "scope": "source.rust comment",
                        "settings": { "foreground": "#6A9955", "fontStyle": "italic" }
                    },
                    {
                        "scope": "string - string.template",
                        "settings": { "foreground": "#CE9178", "background": "#2A1E1A" }
                    },
                    {
                        "scope": "keyword",
                        "settings": { "foreground": "#569CD6", "fontStyle": "bold" }
                    }
                ],
                "semanticTokenColors": {
                    "function.deprecated:rust": {
                        "foreground": "#FF4444",
                        "strikethrough": true,
                        "bold": false
                    }
                }
            }"##,
        )
        .unwrap();

        let grammar = Arc::new(RustGrammar);
        let mut highlighter = SyntaxHighlighter::new(grammar, theme);
        highlighter.set_semantic_tokens(SemanticTokenOverlay::from_spans(vec![SemanticTokenSpan {
            line: 0,
            start_utf16: 3,
            length_utf16: 6,
            token_type: "function".to_string(),
            modifiers: vec!["deprecated".to_string()],
        }]));

        let line = "fn old_fn() { let s = \"hi\"; } // note";
        let tokens = highlighter.get_line_tokens(0, line);

        let fn_kw = tokens.iter().find(|t| &line[t.start..t.end] == "fn").unwrap();
        assert_eq!(fn_kw.color, Some(Rgba::from_hex("#569CD6").unwrap()));
        assert!(fn_kw.metadata.is_bold());

        let old_fn = tokens
            .iter()
            .find(|t| &line[t.start..t.end] == "old_fn")
            .unwrap();
        assert_eq!(old_fn.color, Some(Rgba::from_hex("#FF4444").unwrap()));
        assert!(old_fn.metadata.is_strikethrough());
        assert!(!old_fn.metadata.is_bold());

        let str_tok = tokens
            .iter()
            .find(|t| &line[t.start..t.end] == "\"hi\"")
            .unwrap();
        assert_eq!(str_tok.color, Some(Rgba::from_hex("#CE9178").unwrap()));
        assert_eq!(str_tok.background, Some(Rgba::from_hex("#2A1E1A").unwrap()));

        let comment_tok = tokens
            .iter()
            .find(|t| line[t.start..t.end].contains("// note"))
            .unwrap();
        assert_eq!(comment_tok.color, Some(Rgba::from_hex("#6A9955").unwrap()));
        assert!(comment_tok.metadata.is_italic());
    }

    /// Hand-test note N7: after a theme with italic and bold token styles, going back to a
    /// theme without them leaves no italic or bold behind, on lines styled before the switch.
    #[test]
    fn theme_switch_resets_font_styles_of_cached_lines() {
        let styled = ThemeService::parse_theme_json(
            r##"{
                "name": "Italic Test",
                "type": "dark",
                "tokenColors": [
                    {
                        "scope": "keyword",
                        "settings": { "foreground": "#FF79C6", "fontStyle": "italic bold" }
                    },
                    {
                        "scope": "entity.name",
                        "settings": { "fontStyle": "italic underline strikethrough" }
                    },
                    { "scope": "variable", "settings": { "fontStyle": "italic" } }
                ]
            }"##,
        )
        .unwrap();
        let plain = ThemeService::default_dark_theme();
        let line = "fn shape(a: i32, b: i32) -> Circle { let c = a; }";
        let mut highlighter = SyntaxHighlighter::new(Arc::new(RustGrammar), plain.clone());
        let styles = |h: &mut SyntaxHighlighter| {
            h.get_line_tokens(0, line)
                .iter()
                .map(|t| {
                    let m = t.metadata;
                    let font = (m.is_bold(), m.is_italic(), m.is_underline(), m.is_strikethrough());
                    (t.start, t.end, t.color, font)
                })
                .collect::<Vec<_>>()
        };
        let before = styles(&mut highlighter);
        highlighter.set_theme(styled);
        let during = styles(&mut highlighter);
        assert!(during.iter().any(|s| s.3 .1), "the italic theme styles something: {during:?}");
        highlighter.set_theme(plain);
        assert_eq!(styles(&mut highlighter), before);
    }

    #[test]
    fn test_custom_textmate_grammar_precedence_and_full_scope_font_style() {
        let theme = ThemeService::parse_theme_json(
            r##"{
                "name": "TM Precedence Theme",
                "type": "dark",
                "tokenColors": [
                    {
                        "scope": "source.rust.custom keyword.other.special",
                        "settings": { "foreground": "#FF00AA", "fontStyle": "bold italic underline" }
                    }
                ]
            }"##,
        )
        .unwrap();

        let custom_rust = Arc::new(
            crate::syntax::textmate::TextMateGrammar::from_json_str(
                r##"{
                    "scopeName": "source.rust.custom",
                    "patterns": [
                        { "match": "\\bmagic_kw\\b", "name": "keyword.other.special.rust" }
                    ]
                }"##,
                "rust",
                &["rs"],
            )
            .unwrap(),
        );
        let mut hl = SyntaxHighlighter::new(custom_rust, theme);
        assert!(hl.uses_textmate_precedence());
        #[cfg(feature = "desktop")]
        {
            assert!(hl.enable_tree_sitter("rust", "let magic_kw = 1;"));
            // Even with tree-sitter enabled, custom TextMate override takes precedence!
            assert!(hl.uses_textmate_precedence());
        }
        let line = "let magic_kw = 1;";
        let toks = hl.get_line_tokens(0, line);
        let kw = toks
            .iter()
            .find(|t| &line[t.start..t.end] == "magic_kw")
            .expect("custom TextMate token should win over tree-sitter");
        assert_eq!(kw.color, Some(Rgba::from_hex("#FF00AA").unwrap()));
        assert!(kw.metadata.is_bold());
        assert!(kw.metadata.is_italic());
        assert!(kw.metadata.is_underline());
    }

    #[test]
    fn test_highlighter_passes_line_idx_for_textmate_start_of_doc_anchor() {
        let theme = ThemeService::default_dark_theme();
        let tm = Arc::new(
            crate::syntax::textmate::TextMateGrammar::from_json_str(
                r##"{
                    "scopeName": "source.shebanghl",
                    "patterns": [
                        { "match": "\\A#!.*$", "name": "comment.line.shebang" },
                        { "match": "#.*$", "name": "comment.line.regular" }
                    ]
                }"##,
                "shebanghl",
                &["shhl"],
            )
            .unwrap(),
        );
        let mut hl = SyntaxHighlighter::new(tm, theme);
        let line0 = hl.get_line_tokens(0, "#!/bin/bash").to_vec();
        assert!(
            line0
                .iter()
                .any(|t| t.tm_scope.as_deref().is_some_and(|s| s.contains("comment.line.shebang"))),
            "expected \\A shebang match on line 0, got {line0:?}"
        );
        let line1 = hl.get_line_tokens(1, "#!/bin/bash").to_vec();
        assert!(
            line1
                .iter()
                .all(|t| !t.tm_scope.as_deref().is_some_and(|s| s.contains("comment.line.shebang"))),
            "expected \\A shebang NOT to match on line 1, got {line1:?}"
        );
        assert!(
            line1
                .iter()
                .any(|t| t.tm_scope.as_deref().is_some_and(|s| s.contains("comment.line.regular"))),
            "expected regular comment rule on line 1, got {line1:?}"
        );
    }

    #[test]
    fn test_invalidate_line_edit_incremental_preserves_and_invalidates_by_state() {
        let registry = GrammarRegistry::new();
        let theme = ThemeService::default_dark_theme();
        let mut hl = SyntaxHighlighter::for_language("rust", theme, &registry);
        let mut lines = vec![
            "let a = 1;".to_string(),
            "let b = 2;".to_string(),
            "let c = 3;".to_string(),
        ];
        for (i, l) in lines.iter().enumerate() {
            hl.get_line_tokens(i, l);
        }
        assert_eq!(hl.cache_len(), 3);

        // Same-line edit preserving Normal end state keeps lines 1 and 2 cached.
        lines[0] = "let alpha = 10;".to_string();
        hl.invalidate_line_edit_incremental(0, 1, 1, 20_000, |idx, out| {
            out.clear();
            if let Some(s) = lines.get(idx) {
                out.push_str(s);
                true
            } else {
                false
            }
        });
        assert_eq!(hl.cache_len(), 3);

        // Inserting a newline with matching end state shifts downstream cached lines.
        lines.insert(1, "let mid = 5;".to_string());
        hl.invalidate_line_edit_incremental(0, 1, 2, 20_000, |idx, out| {
            out.clear();
            if let Some(s) = lines.get(idx) {
                out.push_str(s);
                true
            } else {
                false
            }
        });
        assert_eq!(hl.cache_len(), 4);

        // Opening an unclosed block comment changes end state and invalidates lines below.
        lines[0] = "/* start comment".to_string();
        hl.invalidate_line_edit_incremental(0, 1, 1, 20_000, |idx, out| {
            out.clear();
            if let Some(s) = lines.get(idx) {
                out.push_str(s);
                true
            } else {
                false
            }
        });
        assert_eq!(hl.cache_len(), 1);
    }
}
