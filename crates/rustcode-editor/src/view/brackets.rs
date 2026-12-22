//! Rainbow Bracket-Pair Colorization, Vertical + Horizontal + Active Scope Guides,
//! and zero-full-copy line-windowed `matching_bracket_pair` (handling Rust lifetimes `'a`,
//! raw strings `r#"..."#`, char literals `'x'`/`'\u{...}'`, and comments).

#![forbid(unsafe_code)]

use crate::cursor::Position;
use crate::model::piece_table::PieceTable;
use crate::model::{byte_offset_to_utf16_col, utf16_col_to_byte_offset};

/// Lines longer than this get no bracket colours, guides or matching (VS Code stops the same
/// features at `editor.maxTokenizationLineLength`). Scanning them on every frame froze the
/// app on a single-line 1 MB JSON file.
pub const BRACKET_MAX_LINE_LEN: usize = 20_000;

/// UTF-16 column of increasing byte offsets in one line, in one pass over the line.
struct Utf16Cursor {
    byte: usize,
    col: usize,
}

impl Utf16Cursor {
    fn new() -> Self {
        Self { byte: 0, col: 0 }
    }

    fn col_at(&mut self, line: &str, byte_offset: usize) -> usize {
        if byte_offset < self.byte {
            *self = Self::new();
        }
        let end = byte_offset.min(line.len());
        if let Some(chunk) = line.get(self.byte..end) {
            self.col += chunk.chars().map(char::len_utf16).sum::<usize>();
            self.byte = end;
            self.col
        } else {
            byte_offset_to_utf16_col(line, byte_offset)
        }
    }
}
use rustcode_platform::render::Rgba;

/// Maximum lines scanned above/below cursor in `matching_bracket_pair` (zero full-buffer `to_string()`).
pub const BRACKET_MATCH_MAX_LINE_WINDOW: usize = 2048;

pub const DEFAULT_COLORIZED_BRACKET_PAIRS: &[(u8, u8)] = &[
    (b'(', b')'),
    (b'[', b']'),
    (b'{', b'}'),
];

#[derive(Debug, Clone, PartialEq)]
pub struct BracketColorConfig {
    pub enabled: bool,
    pub guides_enabled: bool,
    pub palette: Vec<Rgba>,
    pub unexpected_color: Rgba,
    /// Optional explicit single-ASCII-byte `(open, close)` pairs derived from
    /// `language-configuration.json`'s `colorizedBracketPairs`. When `None`, defaults
    /// to `()`, `[]`, `{}`. When `Some(empty)`, bracket colorization is disabled.
    pub colorized_pairs: Option<Vec<(u8, u8)>>,
}

impl Default for BracketColorConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            guides_enabled: true,
            palette: vec![
                Rgba::new(0.98, 0.84, 0.25, 1.0), // gold
                Rgba::new(0.85, 0.44, 0.84, 1.0), // orchid
                Rgba::new(0.24, 0.72, 0.98, 1.0), // sky blue
                Rgba::new(0.38, 0.84, 0.48, 1.0), // green
                Rgba::new(0.95, 0.58, 0.24, 1.0), // orange
                Rgba::new(0.35, 0.84, 0.84, 1.0), // cyan
            ],
            unexpected_color: Rgba::new(0.95, 0.25, 0.25, 1.0),
            colorized_pairs: None,
        }
    }
}

impl BracketColorConfig {
    /// Extract single-ASCII-byte `(open, close)` pairs from `LanguageConfiguration::colorizedBracketPairs`.
    pub fn pairs_from_language_config(pairs: &[[String; 2]]) -> Vec<(u8, u8)> {
        pairs
            .iter()
            .filter_map(|pair| {
                let ob = pair[0].as_bytes();
                let cb = pair[1].as_bytes();
                if ob.len() == 1 && cb.len() == 1 && ob[0] != cb[0] && ob[0].is_ascii() && cb[0].is_ascii() {
                    Some((ob[0], cb[0]))
                } else {
                    None
                }
            })
            .collect()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct BracketSpan {
    pub line: usize,
    pub byte_start: usize,
    pub byte_end: usize,
    pub depth: usize,
    pub color: Rgba,
    pub is_unmatched: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BracketGuide {
    pub line: usize,
    pub column: usize,
    pub color: Rgba,
}

/// Horizontal connector segment rendered on the opening/closing line of a bracket pair guide.
#[derive(Debug, Clone, PartialEq)]
pub struct HorizontalBracketGuide {
    pub line: usize,
    pub start_col: usize,
    pub end_col: usize,
    pub color: Rgba,
    pub is_active: bool,
}

/// Highlighted active bracket pair guide enclosing the cursor.
#[derive(Debug, Clone, PartialEq)]
pub struct ActiveBracketGuide {
    pub open_pos: Position,
    pub close_pos: Position,
    pub depth: usize,
    pub color: Rgba,
    pub vertical_guides: Vec<BracketGuide>,
    pub horizontal_guides: Vec<HorizontalBracketGuide>,
}

/// Full bracket analysis output including spans, vertical guides, horizontal guides, and active pair guide.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct BracketAnalysis {
    pub spans: Vec<BracketSpan>,
    pub vertical_guides: Vec<BracketGuide>,
    pub horizontal_guides: Vec<HorizontalBracketGuide>,
    pub active_guide: Option<ActiveBracketGuide>,
}

fn is_open_in_pairs(b: u8, pairs: &[(u8, u8)]) -> bool {
    pairs.iter().any(|&(o, _)| o == b)
}

fn is_close_in_pairs(b: u8, pairs: &[(u8, u8)]) -> bool {
    pairs.iter().any(|&(_, c)| c == b)
}

fn matching_open_in_pairs(close: u8, pairs: &[(u8, u8)]) -> Option<u8> {
    pairs.iter().find_map(|&(o, c)| (c == close).then_some(o))
}

fn is_open_bracket(b: u8) -> bool {
    matches!(b, b'(' | b'[' | b'{')
}

fn matching_open(close: u8) -> Option<u8> {
    match close {
        b')' => Some(b'('),
        b']' => Some(b'['),
        b'}' => Some(b'{'),
        _ => None,
    }
}

fn is_rust_ident_boundary(prev: u8) -> bool {
    !prev.is_ascii_alphanumeric() && prev != b'_' && prev < 0x80
}

/// Recognizes a single-line char literal (`'x'`, `'\n'`, `'\''`, `'\x7f'`, `'\u{1234}'`)
/// starting at `quote_idx`, returning the byte index immediately past the closing `'`.
/// Returns `None` for Rust lifetimes like `'a`, `'static`, `'_`.
fn parse_char_literal_end(bytes: &[u8], quote_idx: usize) -> Option<usize> {
    let n = bytes.len();
    if quote_idx + 2 >= n || bytes[quote_idx] != b'\'' {
        return None;
    }
    if bytes[quote_idx + 1] == b'\\' {
        let mut i = quote_idx + 2;
        if i >= n {
            return None;
        }
        if bytes[i] == b'u' && i + 1 < n && bytes[i + 1] == b'{' {
            i += 2;
            let hex_start = i;
            while i < n && i < hex_start + 8 && bytes[i] != b'}' {
                if !bytes[i].is_ascii_hexdigit() && bytes[i] != b'_' {
                    return None;
                }
                i += 1;
            }
            if i < n && bytes[i] == b'}' && i + 1 < n && bytes[i + 1] == b'\'' {
                return Some(i + 2);
            }
            return None;
        }
        i += 1;
        while i < n && i <= quote_idx + 6 {
            if bytes[i] == b'\'' {
                return Some(i + 1);
            }
            if matches!(bytes[i], b';' | b'{' | b'}' | b'(' | b')' | b'[' | b']') {
                return None;
            }
            i += 1;
        }
        None
    } else {
        let rest = std::str::from_utf8(&bytes[quote_idx + 1..]).ok()?;
        let mut chars = rest.chars();
        let ch = chars.next()?;
        if ch == '\'' {
            return None;
        }
        let next = chars.next()?;
        if next == '\'' {
            Some(quote_idx + 1 + ch.len_utf8() + 1)
        } else {
            None
        }
    }
}

/// Persistent cross-line lexer state for skipping strings, raw strings, char literals,
/// Rust lifetimes, and line/block comments accurately across lines without `to_string()`.
#[derive(Debug, Clone, Default)]
struct BracketLexState {
    block_comment_depth: usize,
    in_string: Option<u8>,
    in_raw_string_hashes: Option<usize>,
    in_triple_quote: Option<u8>,
    is_rust: bool,
    is_python: bool,
    allow_single_quote_string: bool,
    allow_backtick_template: bool,
}

impl BracketLexState {
    fn for_language(lang_id: &str) -> Self {
        let lang = lang_id.to_ascii_lowercase();
        let is_rust = matches!(lang.as_str(), "rust" | "rs");
        let is_python = matches!(lang.as_str(), "python" | "py");
        let allow_single_quote_string = matches!(
            lang.as_str(),
            "javascript"
                | "typescript"
                | "js"
                | "ts"
                | "javascriptreact"
                | "typescriptreact"
                | "python"
                | "py"
                | "css"
                | "scss"
                | "html"
                | "yaml"
                | "toml"
                | "sql"
        );
        let allow_backtick_template = matches!(
            lang.as_str(),
            "javascript"
                | "typescript"
                | "js"
                | "ts"
                | "javascriptreact"
                | "typescriptreact"
                | "go"
        );
        Self {
            block_comment_depth: 0,
            in_string: None,
            in_raw_string_hashes: None,
            in_triple_quote: None,
            is_rust,
            is_python,
            allow_single_quote_string,
            allow_backtick_template,
        }
    }

    /// Scans a single line, returning `(byte_index, bracket_byte)` for every real code bracket
    /// matching the standard `()`, `[]`, `{}` pairs.
    fn scan_line_brackets(&mut self, line: &str) -> Vec<(usize, u8)> {
        self.scan_line_brackets_with_pairs(line, DEFAULT_COLORIZED_BRACKET_PAIRS)
    }

    /// Scans a single line, returning `(byte_index, bracket_byte)` for every real code bracket
    /// belonging to `pairs`.
    fn scan_line_brackets_with_pairs(&mut self, line: &str, pairs: &[(u8, u8)]) -> Vec<(usize, u8)> {
        if let Some(q) = self.in_string {
            let keep_multiline = q == b'`' || (q == b'"' && self.is_rust);
            if !keep_multiline {
                self.in_string = None;
            }
        }

        let bytes = line.as_bytes();
        let mut out = Vec::new();
        let mut i = 0usize;
        let mut escaped = false;

        while i < bytes.len() {
            let b = bytes[i];

            if self.block_comment_depth > 0 {
                if self.is_rust && b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
                    self.block_comment_depth += 1;
                    i += 2;
                } else if b == b'*' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                    self.block_comment_depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
                continue;
            }

            if let Some(hashes) = self.in_raw_string_hashes {
                if b == b'"'
                    && i + 1 + hashes <= bytes.len()
                    && bytes[i + 1..i + 1 + hashes].iter().all(|&c| c == b'#')
                {
                    self.in_raw_string_hashes = None;
                    i += 1 + hashes;
                } else {
                    i += 1;
                }
                continue;
            }

            if let Some(tq) = self.in_triple_quote {
                if escaped {
                    escaped = false;
                    i += 1;
                } else if b == b'\\' {
                    escaped = true;
                    i += 1;
                } else if b == tq
                    && i + 2 < bytes.len()
                    && bytes[i + 1] == tq
                    && bytes[i + 2] == tq
                {
                    self.in_triple_quote = None;
                    i += 3;
                } else {
                    i += 1;
                }
                continue;
            }

            if let Some(q) = self.in_string {
                if escaped {
                    escaped = false;
                } else if b == b'\\' {
                    escaped = true;
                } else if b == q {
                    self.in_string = None;
                }
                i += 1;
                continue;
            }

            // Line comments
            if self.is_python && b == b'#' {
                break;
            }
            if b == b'/' && i + 1 < bytes.len() {
                if bytes[i + 1] == b'/' {
                    break;
                }
                if bytes[i + 1] == b'*' {
                    self.block_comment_depth = 1;
                    i += 2;
                    continue;
                }
            }

            // Python triple-quoted strings
            if self.is_python
                && (b == b'"' || b == b'\'')
                && i + 2 < bytes.len()
                && bytes[i + 1] == b
                && bytes[i + 2] == b
            {
                self.in_triple_quote = Some(b);
                i += 3;
                continue;
            }

            // Rust raw strings: r"...", r#"..."#, br#"..."#, cr#"..."#
            if self.is_rust {
                let r_pos = if b == b'r' && (i == 0 || is_rust_ident_boundary(bytes[i - 1])) {
                    Some(i)
                } else if (b == b'b' || b == b'c')
                    && i + 1 < bytes.len()
                    && bytes[i + 1] == b'r'
                    && (i == 0 || is_rust_ident_boundary(bytes[i - 1]))
                {
                    Some(i + 1)
                } else {
                    None
                };
                if let Some(rp) = r_pos {
                    let mut j = rp + 1;
                    while j < bytes.len() && bytes[j] == b'#' {
                        j += 1;
                    }
                    if j < bytes.len() && bytes[j] == b'"' {
                        let hashes = j - (rp + 1);
                        self.in_raw_string_hashes = Some(hashes);
                        i = j + 1;
                        continue;
                    }
                }
            }

            if b == b'"' {
                self.in_string = Some(b'"');
                i += 1;
                continue;
            }

            if b == b'`' && self.allow_backtick_template {
                self.in_string = Some(b'`');
                i += 1;
                continue;
            }

            if b == b'\'' {
                if self.allow_single_quote_string {
                    self.in_string = Some(b'\'');
                    i += 1;
                    continue;
                } else if let Some(end_idx) = parse_char_literal_end(bytes, i) {
                    i = end_idx;
                    continue;
                } else {
                    // Rust lifetime (`'a`, `'static`, `'_`) — NOT a string delimiter!
                    i += 1;
                    continue;
                }
            }

            if is_open_in_pairs(b, pairs) || is_close_in_pairs(b, pairs) {
                out.push((i, b));
            }
            i += 1;
        }

        out
    }
}

/// Zero-`to_string()` matching bracket pair lookup scanning line-by-line within a bounded window
/// `[pos.line - BRACKET_MATCH_MAX_LINE_WINDOW ..= pos.line + BRACKET_MATCH_MAX_LINE_WINDOW]`.
///
/// Correctly skips Rust lifetimes (`'a`), raw strings (`r#"..."#`), char literals (`'('`),
/// double/single/template strings, and comments.
pub fn matching_bracket_pair(
    buf: &PieceTable,
    pos: Position,
    language_id: &str,
) -> Option<(Position, Position)> {
    let line_count = buf.line_count();
    if line_count == 0 || pos.line >= line_count {
        return None;
    }

    if buf
        .line_len_bytes(pos.line)
        .is_some_and(|len| len > BRACKET_MAX_LINE_LEN)
    {
        return None;
    }
    let win_start = pos.line.saturating_sub(BRACKET_MATCH_MAX_LINE_WINDOW);
    let win_end = (pos.line + BRACKET_MATCH_MAX_LINE_WINDOW).min(line_count - 1);

    // Phase 1: scan `[win_start..=pos.line]` to get accurate lexer state and code brackets on `pos.line`
    let mut lex = BracketLexState::for_language(language_id);
    let mut prefix_brackets: Vec<(usize, usize, u8)> = Vec::new(); // (line, byte_idx, byte)
    let mut cursor_line_content = String::new();
    let mut cursor_line_brackets: Vec<(usize, u8)> = Vec::new();

    for line_idx in win_start..=pos.line {
        let line = buf.get_line_content(line_idx).unwrap_or_default();
        let line_brackets = lex.scan_line_brackets(&line);
        if line_idx == pos.line {
            cursor_line_content = line;
            cursor_line_brackets = line_brackets;
        } else {
            for (b_idx, ch) in line_brackets {
                prefix_brackets.push((line_idx, b_idx, ch));
            }
        }
    }

    let cursor_byte = utf16_col_to_byte_offset(&cursor_line_content, pos.column);
    // Prefer bracket directly at cursor, otherwise immediately before cursor (matches VS Code).
    let target = cursor_line_brackets
        .iter()
        .copied()
        .find(|&(b_idx, _)| b_idx == cursor_byte)
        .or_else(|| {
            cursor_byte.checked_sub(1).and_then(|prev| {
                cursor_line_brackets
                    .iter()
                    .copied()
                    .find(|&(b_idx, _)| b_idx == prev)
            })
        })?;

    let (target_byte, ch) = target;
    let target_col = byte_offset_to_utf16_col(&cursor_line_content, target_byte);
    let target_pos = Position::new(pos.line, target_col);

    if is_open_bracket(ch) {
        let partner = match ch {
            b'(' => b')',
            b'[' => b']',
            b'{' => b'}',
            _ => return None,
        };
        let mut depth = 0usize;
        // Scan remainder of cursor line
        for &(b_idx, b) in &cursor_line_brackets {
            if b_idx < target_byte {
                continue;
            }
            if b == ch {
                depth += 1;
            } else if b == partner {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    let partner_col = byte_offset_to_utf16_col(&cursor_line_content, b_idx);
                    return Some((target_pos, Position::new(pos.line, partner_col)));
                }
            }
        }
        // Continue scanning forward line-by-line within bounded window
        for line_idx in (pos.line + 1)..=win_end {
            let line = buf.get_line_content(line_idx).unwrap_or_default();
            let line_brackets = lex.scan_line_brackets(&line);
            for (b_idx, b) in line_brackets {
                if b == ch {
                    depth += 1;
                } else if b == partner {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        let partner_col = byte_offset_to_utf16_col(&line, b_idx);
                        return Some((target_pos, Position::new(line_idx, partner_col)));
                    }
                }
            }
        }
        None
    } else if let Some(partner) = matching_open(ch) {
        let mut depth = 0usize;
        // Scan backward on cursor line first
        for &(b_idx, b) in cursor_line_brackets.iter().rev() {
            if b_idx > target_byte {
                continue;
            }
            if b == ch {
                depth += 1;
            } else if b == partner {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    let partner_col = byte_offset_to_utf16_col(&cursor_line_content, b_idx);
                    return Some((target_pos, Position::new(pos.line, partner_col)));
                }
            }
        }
        // Walk collected code brackets from `[win_start..pos.line)` in reverse (zero extra reads!)
        for &(line_idx, b_idx, b) in prefix_brackets.iter().rev() {
            if b == ch {
                depth += 1;
            } else if b == partner {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    let line = buf.get_line_content(line_idx).unwrap_or_default();
                    let partner_col = byte_offset_to_utf16_col(&line, b_idx);
                    return Some((target_pos, Position::new(line_idx, partner_col)));
                }
            }
        }
        None
    } else {
        None
    }
}

/// Alias for [`matching_bracket_pair`].
pub fn find_matching_bracket_pair(
    buf: &PieceTable,
    pos: Position,
    language_id: &str,
) -> Option<(Position, Position)> {
    matching_bracket_pair(buf, pos, language_id)
}

/// Scan a bounded window `[start_line.saturating_sub(256)..=end_line]` to compute
/// rainbow bracket colors & scope guides for lines in `[start_line..=end_line]`.
///
/// Upgraded to handle Rust lifetimes `'a`, raw strings `r#"..."#`, and char literals without
/// breaking existing call sites.
pub fn compute_visible_brackets(
    buf: &PieceTable,
    start_line: usize,
    end_line: usize,
    cfg: &BracketColorConfig,
) -> (Vec<BracketSpan>, Vec<BracketGuide>) {
    let analysis = compute_visible_brackets_with_cursor(buf, start_line, end_line, None, "rust", cfg);
    (analysis.spans, analysis.vertical_guides)
}

/// Full rainbow bracket colorization + vertical, horizontal, and active cursor-enclosing guides.
pub fn compute_visible_brackets_with_cursor(
    buf: &PieceTable,
    start_line: usize,
    end_line: usize,
    cursor: Option<Position>,
    language_id: &str,
    cfg: &BracketColorConfig,
) -> BracketAnalysis {
    if (!cfg.enabled && !cfg.guides_enabled) || cfg.palette.is_empty() {
        return BracketAnalysis::default();
    }
    let active_pairs = cfg
        .colorized_pairs
        .as_deref()
        .unwrap_or(DEFAULT_COLORIZED_BRACKET_PAIRS);
    if active_pairs.is_empty() {
        return BracketAnalysis::default();
    }
    let line_count = buf.line_count();
    if line_count == 0 || start_line >= line_count {
        return BracketAnalysis::default();
    }
    let last_line = end_line.min(line_count - 1);
    let prefix_start = start_line.saturating_sub(256);

    #[derive(Clone, Copy)]
    struct StackEntry {
        open_byte: u8,
        depth: usize,
        open_line: usize,
        open_col: usize,
        indent_col: usize,
    }

    let mut stack: Vec<StackEntry> = Vec::new();
    let mut lex = BracketLexState::for_language(language_id);
    let mut spans = Vec::new();
    let mut vertical_guides = Vec::new();
    let mut horizontal_guides = Vec::new();
    let mut matched_pairs: Vec<(Position, Position, usize, usize)> = Vec::new(); // (open, close, depth, indent_col)

    for line_idx in prefix_start..=last_line {
        let Some(line) = buf.get_line_content(line_idx) else {
            continue;
        };
        let in_viewport = line_idx >= start_line;
        if in_viewport && cfg.guides_enabled {
            for entry in &stack {
                vertical_guides.push(BracketGuide {
                    line: line_idx,
                    column: entry.indent_col,
                    color: cfg.palette[entry.depth % cfg.palette.len()].with_alpha(0.35),
                });
            }
        }

        if line.len() > BRACKET_MAX_LINE_LEN {
            continue;
        }
        let indent_col = line.chars().take_while(|c| *c == ' ' || *c == '\t').count();
        let line_brackets = lex.scan_line_brackets_with_pairs(&line, active_pairs);
        let mut cols = Utf16Cursor::new();

        for (byte_idx, b) in line_brackets {
            let utf16_col = cols.col_at(&line, byte_idx);
            if is_open_in_pairs(b, active_pairs) {
                let depth = stack.len();
                stack.push(StackEntry {
                    open_byte: b,
                    depth,
                    open_line: line_idx,
                    open_col: utf16_col,
                    indent_col,
                });
                if in_viewport && cfg.enabled {
                    spans.push(BracketSpan {
                        line: line_idx,
                        byte_start: byte_idx,
                        byte_end: byte_idx + 1,
                        depth,
                        color: cfg.palette[depth % cfg.palette.len()],
                        is_unmatched: false,
                    });
                }
            } else if let Some(expected_open) = matching_open_in_pairs(b, active_pairs) {
                let popped = if stack
                    .last()
                    .is_some_and(|entry| entry.open_byte == expected_open)
                {
                    stack.pop()
                } else {
                    None
                };
                if let Some(entry) = popped {
                    let color = cfg.palette[entry.depth % cfg.palette.len()];
                    if in_viewport && cfg.enabled {
                        spans.push(BracketSpan {
                            line: line_idx,
                            byte_start: byte_idx,
                            byte_end: byte_idx + 1,
                            depth: entry.depth,
                            color,
                            is_unmatched: false,
                        });
                    }
                    // Emit horizontal connector guides for multi-line pairs
                    if line_idx > entry.open_line && cfg.guides_enabled {
                        if entry.open_line >= start_line && entry.open_col > entry.indent_col {
                            horizontal_guides.push(HorizontalBracketGuide {
                                line: entry.open_line,
                                start_col: entry.indent_col,
                                end_col: entry.open_col,
                                color: color.with_alpha(0.45),
                                is_active: false,
                            });
                        }
                        if in_viewport && utf16_col > entry.indent_col {
                            horizontal_guides.push(HorizontalBracketGuide {
                                line: line_idx,
                                start_col: entry.indent_col,
                                end_col: utf16_col,
                                color: color.with_alpha(0.45),
                                is_active: false,
                            });
                        }
                    }
                    matched_pairs.push((
                        Position::new(entry.open_line, entry.open_col),
                        Position::new(line_idx, utf16_col),
                        entry.depth,
                        entry.indent_col,
                    ));
                } else if in_viewport && cfg.enabled {
                    spans.push(BracketSpan {
                        line: line_idx,
                        byte_start: byte_idx,
                        byte_end: byte_idx + 1,
                        depth: 0,
                        color: cfg.unexpected_color,
                        is_unmatched: true,
                    });
                }
            }
        }
    }

    // Bounded forward scan past `last_line` so enclosing blocks whose closing bracket lies
    // below the viewport still resolve their exact closing pair and active guide.
    if let Some(cur) = cursor {
        if !stack.is_empty() && last_line + 1 < line_count {
            let forward_end = last_line
                .saturating_add(BRACKET_MATCH_MAX_LINE_WINDOW)
                .min(line_count - 1);
            for line_idx in (last_line + 1)..=forward_end {
                if !stack
                    .iter()
                    .any(|e| Position::new(e.open_line, e.open_col) <= cur)
                {
                    break;
                }
                let Some(line) = buf.get_line_content(line_idx) else {
                    continue;
                };
                if line.len() > BRACKET_MAX_LINE_LEN {
                    continue;
                }
                let indent_col = line.chars().take_while(|c| *c == ' ' || *c == '\t').count();
                let line_brackets = lex.scan_line_brackets_with_pairs(&line, active_pairs);
                let mut cols = Utf16Cursor::new();
                for (byte_idx, b) in line_brackets {
                    let utf16_col = cols.col_at(&line, byte_idx);
                    if is_open_in_pairs(b, active_pairs) {
                        let depth = stack.len();
                        stack.push(StackEntry {
                            open_byte: b,
                            depth,
                            open_line: line_idx,
                            open_col: utf16_col,
                            indent_col,
                        });
                    } else if let Some(expected_open) = matching_open_in_pairs(b, active_pairs) {
                        let popped = if stack
                            .last()
                            .is_some_and(|entry| entry.open_byte == expected_open)
                        {
                            stack.pop()
                        } else {
                            None
                        };
                        if let Some(entry) = popped {
                            if entry.open_line <= last_line {
                                let color = cfg.palette[entry.depth % cfg.palette.len()];
                                if entry.open_line >= start_line
                                    && entry.open_col > entry.indent_col
                                    && cfg.guides_enabled
                                {
                                    horizontal_guides.push(HorizontalBracketGuide {
                                        line: entry.open_line,
                                        start_col: entry.indent_col,
                                        end_col: entry.open_col,
                                        color: color.with_alpha(0.45),
                                        is_active: false,
                                    });
                                }
                                matched_pairs.push((
                                    Position::new(entry.open_line, entry.open_col),
                                    Position::new(line_idx, utf16_col),
                                    entry.depth,
                                    entry.indent_col,
                                ));
                            }
                        }
                    }
                }
            }
            // If an enclosing block extends even further past `forward_end`, include the
            // still-open stack entries so huge functions still highlight active guides.
            if forward_end + 1 < line_count {
                let fallback_close = Position::new(line_count - 1, 0).max(cur);
                for entry in &stack {
                    let open_pos = Position::new(entry.open_line, entry.open_col);
                    if open_pos <= cur {
                        matched_pairs.push((
                            open_pos,
                            fallback_close,
                            entry.depth,
                            entry.indent_col,
                        ));
                    }
                }
            }
        }
    }

    // Determine active bracket guide enclosing `cursor` (innermost matched pair containing cursor)
    let active_guide = cursor.and_then(|cur| {
        let innermost = matched_pairs
            .iter()
            .filter(|(open, close, _, _)| *open <= cur && cur <= *close)
            .max_by(|a, b| a.0.cmp(&b.0).then_with(|| b.1.cmp(&a.1)))
            .copied()?;
        let (open_pos, close_pos, depth, indent_col) = innermost;
        let active_color = cfg.palette[depth % cfg.palette.len()].with_alpha(0.9);
        let mut act_v = Vec::new();
        let mut act_h = Vec::new();

        if close_pos.line > open_pos.line {
            let v_start = (open_pos.line + 1).max(start_line);
            let v_end = close_pos.line.min(last_line);
            for l in v_start..=v_end {
                act_v.push(BracketGuide {
                    line: l,
                    column: indent_col,
                    color: active_color,
                });
            }
            if open_pos.line >= start_line && open_pos.column > indent_col {
                act_h.push(HorizontalBracketGuide {
                    line: open_pos.line,
                    start_col: indent_col,
                    end_col: open_pos.column,
                    color: active_color,
                    is_active: true,
                });
            }
            if close_pos.line <= last_line && close_pos.column > indent_col {
                act_h.push(HorizontalBracketGuide {
                    line: close_pos.line,
                    start_col: indent_col,
                    end_col: close_pos.column,
                    color: active_color,
                    is_active: true,
                });
            }
        }
        // Also flag matching horizontal guides as active
        for hg in &mut horizontal_guides {
            if (hg.line == open_pos.line && hg.end_col == open_pos.column)
                || (hg.line == close_pos.line && hg.end_col == close_pos.column)
            {
                hg.is_active = true;
                hg.color = active_color;
            }
        }

        Some(ActiveBracketGuide {
            open_pos,
            close_pos,
            depth,
            color: active_color,
            vertical_guides: act_v,
            horizontal_guides: act_h,
        })
    });

    BracketAnalysis {
        spans,
        vertical_guides,
        horizontal_guides,
        active_guide,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_bracket_pair_colorization_skips_strings_and_detects_unmatched() {
        let src = "fn main() {\n    let s = \"([{\"; // )\n    let x = [1];\n}\n]\n";
        let buf = PieceTable::from_str(src);
        let cfg = BracketColorConfig::default();
        let (spans, guides) = compute_visible_brackets(&buf, 0, 4, &cfg);

        assert!(!spans.iter().any(|s| s.line == 1 && s.byte_start > 10));
        let open_curly = spans
            .iter()
            .find(|s| s.line == 0 && s.byte_start == 10)
            .unwrap();
        let close_curly = spans
            .iter()
            .find(|s| s.line == 3 && s.byte_start == 0)
            .unwrap();
        assert_eq!(open_curly.depth, close_curly.depth);
        assert_eq!(open_curly.color, close_curly.color);
        let bad = spans.iter().find(|s| s.line == 4).unwrap();
        assert!(bad.is_unmatched);
        assert_eq!(bad.color, cfg.unexpected_color);
        assert!(!guides.is_empty());
    }

    #[test]
    fn test_rust_lifetimes_raw_strings_char_literals_and_active_horizontal_guides() {
        let src = "\
fn parse<'a, 'b>(input: &'a str) -> &'b str {
    let raw = r#\"([{\"#;
    let ch = '(';
    let esc = '\\'';
    let uni = '\\u{28}';
    if !input.is_empty() {
        return input;
    }
    raw
}
";
        let buf = PieceTable::from_str(src);
        let cfg = BracketColorConfig::default();

        // Rust lifetimes `'a` and `'b` MUST NOT poison quote state, so `{` on line 0 matches `}` on line 9!
        let pair = matching_bracket_pair(&buf, Position::new(0, 44), "rust").expect("match");
        assert_eq!(pair.0, Position::new(0, 44));
        assert_eq!(pair.1, Position::new(9, 0));

        // Backward match from closing `}` on line 9 back to line 0 `{`
        let back_pair = matching_bracket_pair(&buf, Position::new(9, 0), "rust").expect("back");
        assert_eq!(back_pair.0, Position::new(9, 0));
        assert_eq!(back_pair.1, Position::new(0, 44));

        // Raw string and char literal brackets must NOT produce spans
        let analysis = compute_visible_brackets_with_cursor(
            &buf,
            0,
            9,
            Some(Position::new(6, 10)),
            "rust",
            &cfg,
        );
        assert!(!analysis.spans.iter().any(|s| s.line == 1));
        assert!(!analysis.spans.iter().any(|s| s.line == 2));
        assert!(!analysis.spans.iter().any(|s| s.line == 3));
        assert!(!analysis.spans.iter().any(|s| s.line == 4));
        assert!(analysis.spans.iter().all(|s| !s.is_unmatched));

        // Horizontal + active guides highlight the enclosing `if { ... }` pair around line 6
        assert!(!analysis.horizontal_guides.is_empty());
        let active = analysis.active_guide.expect("active guide");
        assert_eq!(active.open_pos.line, 5);
        assert_eq!(active.close_pos.line, 7);
        assert!(!active.vertical_guides.is_empty());
        assert!(!active.horizontal_guides.is_empty());
        assert!(analysis.horizontal_guides.iter().any(|g| g.is_active));
    }

    #[test]
    fn test_active_bracket_guide_when_closing_bracket_is_below_viewport() {
        let mut src = String::from("fn large_fn() {\n");
        for i in 1..119 {
            src.push_str(&format!("    let x_{i} = {i};\n"));
        }
        src.push_str("}\n");
        let buf = PieceTable::from_str(&src);
        let cfg = BracketColorConfig::default();

        // Viewport only shows lines 0..=25; closing `}` is way off-screen on line 119!
        let analysis = compute_visible_brackets_with_cursor(
            &buf,
            0,
            25,
            Some(Position::new(10, 8)),
            "rust",
            &cfg,
        );
        let active = analysis
            .active_guide
            .expect("active guide must resolve when closing bracket is below viewport");
        assert_eq!(active.open_pos, Position::new(0, 14));
        assert_eq!(active.close_pos, Position::new(119, 0));
        assert_eq!(active.vertical_guides.len(), 25); // lines 1..=25
        assert_eq!(active.vertical_guides[0].line, 1);
        assert_eq!(active.vertical_guides.last().unwrap().line, 25);
        assert!(active.horizontal_guides.iter().any(|g| g.line == 0 && g.is_active));
    }
}
