//! Comment- and formatting-preserving JSONC edit engine.
//!
//! Ported from Microsoft `jsonc-parser` 3.3.1 (`modify`, `applyEdits`, `format`,
//! `parseTree`, `stripComments`) and verified via `rust-anything` differential
//! testing against upstream `jsonc-parser`.

#![forbid(unsafe_code)]

use serde_json::Value;

/// Formatting options controlling indentation and line endings for JSONC edits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormattingOptions {
    pub tab_size: usize,
    pub insert_spaces: bool,
    pub eol: String,
}

impl Default for FormattingOptions {
    fn default() -> Self {
        Self {
            tab_size: 4,
            insert_spaces: true,
            eol: "\n".to_string(),
        }
    }
}

impl FormattingOptions {
    /// Detect indentation (`tab_size`, `insert_spaces`) and line ending (`\r\n`, `\n`, `\r`)
    /// from an existing JSONC document, falling back to [`FormattingOptions::default()`].
    pub fn detect(text: &str) -> Self {
        let eol = detect_eol(text).unwrap_or("\n").to_string();
        let mut scanner = Scanner::new(text);
        let mut after_line_break = false;
        let mut pending_indent: Option<&str> = None;

        loop {
            let kind = scanner.scan();
            match kind {
                SyntaxKind::Eof => break,
                SyntaxKind::LineBreakTrivia => {
                    after_line_break = true;
                    pending_indent = None;
                }
                SyntaxKind::Trivia => {
                    if after_line_break && pending_indent.is_none() {
                        pending_indent =
                            Some(&text[scanner.get_token_offset()..scanner.get_position()]);
                    }
                }
                SyntaxKind::CloseBrace | SyntaxKind::CloseBracket => {
                    after_line_break = false;
                    pending_indent = None;
                }
                _ => {
                    if after_line_break {
                        if let Some(ws) = pending_indent {
                            if ws.starts_with('\t') {
                                return Self {
                                    tab_size: 4,
                                    insert_spaces: false,
                                    eol,
                                };
                            }
                            let space_count = ws.bytes().take_while(|&b| b == b' ').count();
                            if space_count > 0 {
                                return Self {
                                    tab_size: space_count.clamp(1, 16),
                                    insert_spaces: true,
                                    eol,
                                };
                            }
                        }
                    }
                    after_line_break = false;
                    pending_indent = None;
                }
            }
        }

        Self {
            tab_size: 4,
            insert_spaces: true,
            eol,
        }
    }
}

/// A single segment in a JSON path (object property key or array element index).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JsonPathSegment {
    Key(String),
    Index(usize),
}

/// Modify a JSONC document at `path` while preserving all comments and untouched formatting.
///
/// - `value = Some(v)`: sets or replaces the property/element at `path`, creating intermediate
///   objects or arrays as needed. For array paths, `Index(i)` with `i < len` replaces element
///   `i`, while `Index(i)` with `i >= len` (e.g. `Index(usize::MAX)`) appends to the array.
/// - `value = None`: deletes the property/element at `path` (deleting a missing object property
///   is a no-op and returns the original text unchanged).
pub fn modify_jsonc(
    text: &str,
    path: &[JsonPathSegment],
    value: Option<&Value>,
    options: &FormattingOptions,
) -> Result<String, String> {
    let internal_path: Vec<PathSeg> = path.iter().map(PathSeg::from_public).collect();
    let fmt_opts = normalize_options(options);
    let edits = set_property(text, &internal_path, value.cloned(), &fmt_opts, false)?;
    Ok(apply_edits(text, edits))
}

/// Insert an element into a JSONC array at `path` at `index` without overwriting existing
/// elements (`index >= len` appends to the end), preserving comments and formatting.
pub fn insert_jsonc_array_element(
    text: &str,
    path: &[JsonPathSegment],
    index: usize,
    value: &Value,
    options: &FormattingOptions,
) -> Result<String, String> {
    let mut internal_path: Vec<PathSeg> = path.iter().map(PathSeg::from_public).collect();
    internal_path.push(PathSeg::Index(index));
    let fmt_opts = normalize_options(options);
    let edits = set_property(text, &internal_path, Some(value.clone()), &fmt_opts, true)?;
    Ok(apply_edits(text, edits))
}

/// Convenience helper for VS Code `settings.json` edits.
///
/// Detects indentation and EOL from `text` via [`FormattingOptions::detect`]:
/// - If `dotted_or_flat_key` already exists as a flat top-level key (e.g. `"editor.fontSize"`),
///   updates or deletes it in place.
/// - Otherwise, if a matching nested path already exists (e.g. `"editor": { "fontSize": ... }`),
///   updates or deletes that nested key in place.
/// - Otherwise, inserts as a flat top-level key `Key(dotted_or_flat_key)` (VS Code convention).
/// - When `value` is `None` and the document is empty/comment-only or the key is absent,
///   returns `Ok(text.to_string())`.
pub fn set_jsonc_property(
    text: &str,
    dotted_or_flat_key: &str,
    value: Option<&Value>,
) -> Result<String, String> {
    if dotted_or_flat_key.is_empty() {
        return Err("Configuration key must not be empty".to_string());
    }

    let options = FormattingOptions::detect(text);
    let (nodes, root) = parse_tree(text);
    let flat_path = vec![JsonPathSegment::Key(dotted_or_flat_key.to_string())];

    let Some(root_id) = root else {
        if value.is_none() {
            return Ok(text.to_string());
        }
        return modify_jsonc(text, &flat_path, value, &options);
    };

    let flat_seg = [PathSeg::Key(dotted_or_flat_key.encode_utf16().collect())];
    if find_node_at_location(&nodes, Some(root_id), &flat_seg).is_some() {
        return modify_jsonc(text, &flat_path, value, &options);
    }

    if dotted_or_flat_key.contains('.') {
        let parts: Vec<&str> = dotted_or_flat_key.split('.').collect();
        if !parts.iter().any(|p| p.is_empty()) {
            if let Some(nested_path) = find_existing_nested_path(&nodes, root_id, &parts) {
                return modify_jsonc(text, &nested_path, value, &options);
            }
        }
    }

    if value.is_none() && nodes[root_id].kind == NodeKind::Object {
        return Ok(text.to_string());
    }

    modify_jsonc(text, &flat_path, value, &options)
}

/// Strip `//` line comments and `/* ... */` block comments from JSONC while preserving
/// exact line structure (non-newline comment characters are replaced with spaces, while
/// strings containing `//` or `/*` are left untouched).
pub fn strip_jsonc_comments(text: &str) -> String {
    let mut scanner = Scanner::new(text);
    let mut out = String::with_capacity(text.len());
    let mut offset = 0usize;
    loop {
        let pos = scanner.get_position();
        let kind = scanner.scan();
        match kind {
            SyntaxKind::LineCommentTrivia | SyntaxKind::BlockCommentTrivia | SyntaxKind::Eof => {
                if offset != pos {
                    out.push_str(&text[offset..pos]);
                }
                if matches!(
                    kind,
                    SyntaxKind::LineCommentTrivia | SyntaxKind::BlockCommentTrivia
                ) {
                    let comment_slice = &text[scanner.get_token_offset()..scanner.get_position()];
                    for ch in comment_slice.chars() {
                        if ch == '\r' || ch == '\n' {
                            out.push(ch);
                        } else {
                            out.push(' ');
                        }
                    }
                }
                offset = scanner.get_position();
                if kind == SyntaxKind::Eof {
                    break;
                }
            }
            _ => {}
        }
    }
    out
}

// ============================================================================
// Internal helpers
// ============================================================================

fn normalize_options(options: &FormattingOptions) -> FormatOpts {
    FormatOpts {
        tab_size: if options.tab_size == 0 {
            4
        } else {
            options.tab_size.min(64)
        },
        insert_spaces: options.insert_spaces,
        eol: if options.eol.is_empty() {
            "\n".to_string()
        } else {
            options.eol.clone()
        },
    }
}

fn find_existing_nested_path(
    nodes: &[AstNode],
    node_id: usize,
    parts: &[&str],
) -> Option<Vec<JsonPathSegment>> {
    if parts.is_empty() {
        return Some(Vec::new());
    }
    if nodes[node_id].kind != NodeKind::Object {
        return None;
    }
    for i in (1..=parts.len()).rev() {
        let candidate = if i == 1 {
            parts[0].to_string()
        } else {
            parts[..i].join(".")
        };
        let seg = [PathSeg::Key(candidate.encode_utf16().collect())];
        if let Some(child_id) = find_node_at_location(nodes, Some(node_id), &seg) {
            if let Some(mut rest) = find_existing_nested_path(nodes, child_id, &parts[i..]) {
                let mut full = Vec::with_capacity(1 + rest.len());
                full.push(JsonPathSegment::Key(candidate));
                full.append(&mut rest);
                return Some(full);
            }
        }
    }
    None
}

// ============================================================================
// JSONC Scanner (matches jsonc-parser/lib/esm/impl/scanner.js)
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SyntaxKind {
    OpenBrace,
    CloseBrace,
    OpenBracket,
    CloseBracket,
    Comma,
    Colon,
    NullKeyword,
    TrueKeyword,
    FalseKeyword,
    StringLiteral,
    NumericLiteral,
    LineCommentTrivia,
    BlockCommentTrivia,
    LineBreakTrivia,
    Trivia,
    Unknown,
    Eof,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScanError {
    None,
    UnexpectedEndOfComment,
    UnexpectedEndOfString,
    UnexpectedEndOfNumber,
    InvalidUnicode,
    InvalidEscapeCharacter,
    InvalidCharacter,
}

fn is_ws_byte(b: u8) -> bool {
    b == b' ' || b == b'\t'
}

fn is_line_break_byte(b: u8) -> bool {
    b == b'\n' || b == b'\r'
}

fn is_unknown_content_byte(b: u8) -> bool {
    if is_ws_byte(b) || is_line_break_byte(b) {
        return false;
    }
    !matches!(b, b'}' | b']' | b'{' | b'[' | b'"' | b':' | b',' | b'/')
}

struct Scanner<'a> {
    text: &'a str,
    bytes: &'a [u8],
    pos: usize,
    token_offset: usize,
    token: SyntaxKind,
    scan_error: ScanError,
    string_value: Vec<u16>,
}

impl<'a> Scanner<'a> {
    fn new(text: &'a str) -> Self {
        Self {
            text,
            bytes: text.as_bytes(),
            pos: 0,
            token_offset: 0,
            token: SyntaxKind::Unknown,
            scan_error: ScanError::None,
            string_value: Vec::new(),
        }
    }

    fn get_position(&self) -> usize {
        self.pos
    }

    fn get_token(&self) -> SyntaxKind {
        self.token
    }

    fn get_token_offset(&self) -> usize {
        self.token_offset
    }

    fn get_token_length(&self) -> usize {
        self.pos.saturating_sub(self.token_offset)
    }

    fn get_token_error(&self) -> ScanError {
        self.scan_error
    }

    fn scan_hex_digits(&mut self, count: usize) -> Option<u16> {
        let mut digits = 0;
        let mut val: u16 = 0;
        while digits < count && self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            let d = match b {
                b'0'..=b'9' => u16::from(b - b'0'),
                b'A'..=b'F' => u16::from(b - b'A' + 10),
                b'a'..=b'f' => u16::from(b - b'a' + 10),
                _ => break,
            };
            val = val.wrapping_mul(16).wrapping_add(d);
            self.pos += 1;
            digits += 1;
        }
        if digits < count {
            None
        } else {
            Some(val)
        }
    }

    fn scan_number(&mut self) {
        if self.bytes.get(self.pos) == Some(&b'0') {
            self.pos += 1;
        } else {
            self.pos += 1;
            while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
                self.pos += 1;
            }
        }
        if self.bytes.get(self.pos) == Some(&b'.') {
            self.pos += 1;
            if self.bytes.get(self.pos).is_some_and(u8::is_ascii_digit) {
                self.pos += 1;
                while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
                    self.pos += 1;
                }
            } else {
                self.scan_error = ScanError::UnexpectedEndOfNumber;
                return;
            }
        }
        if matches!(self.bytes.get(self.pos), Some(&b'E' | &b'e')) {
            self.pos += 1;
            if matches!(self.bytes.get(self.pos), Some(&b'+' | &b'-')) {
                self.pos += 1;
            }
            if self.bytes.get(self.pos).is_some_and(u8::is_ascii_digit) {
                self.pos += 1;
                while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
                    self.pos += 1;
                }
            } else {
                self.scan_error = ScanError::UnexpectedEndOfNumber;
            }
        }
    }

    fn scan_string(&mut self) {
        self.string_value.clear();
        let mut start = self.pos;
        let len = self.bytes.len();
        loop {
            if self.pos >= len {
                self.string_value
                    .extend(self.text[start..self.pos].encode_utf16());
                self.scan_error = ScanError::UnexpectedEndOfString;
                break;
            }
            let ch = self.bytes[self.pos];
            if ch == b'"' {
                self.string_value
                    .extend(self.text[start..self.pos].encode_utf16());
                self.pos += 1;
                break;
            }
            if ch == b'\\' {
                self.string_value
                    .extend(self.text[start..self.pos].encode_utf16());
                self.pos += 1;
                if self.pos >= len {
                    self.scan_error = ScanError::UnexpectedEndOfString;
                    break;
                }
                let ch2 = self.bytes[self.pos];
                match ch2 {
                    b'"' => {
                        self.pos += 1;
                        self.string_value.push(u16::from(b'"'));
                    }
                    b'\\' => {
                        self.pos += 1;
                        self.string_value.push(u16::from(b'\\'));
                    }
                    b'/' => {
                        self.pos += 1;
                        self.string_value.push(u16::from(b'/'));
                    }
                    b'b' => {
                        self.pos += 1;
                        self.string_value.push(0x08);
                    }
                    b'f' => {
                        self.pos += 1;
                        self.string_value.push(0x0C);
                    }
                    b'n' => {
                        self.pos += 1;
                        self.string_value.push(0x0A);
                    }
                    b'r' => {
                        self.pos += 1;
                        self.string_value.push(0x0D);
                    }
                    b't' => {
                        self.pos += 1;
                        self.string_value.push(0x09);
                    }
                    b'u' => {
                        self.pos += 1;
                        if let Some(u) = self.scan_hex_digits(4) {
                            self.string_value.push(u);
                        } else {
                            self.scan_error = ScanError::InvalidUnicode;
                        }
                    }
                    _ => {
                        let ch_len = self.text[self.pos..]
                            .chars()
                            .next()
                            .map_or(1, char::len_utf8);
                        self.pos += ch_len;
                        self.scan_error = ScanError::InvalidEscapeCharacter;
                    }
                }
                start = self.pos;
                continue;
            }
            if ch <= 0x1F {
                if is_line_break_byte(ch) {
                    self.string_value
                        .extend(self.text[start..self.pos].encode_utf16());
                    self.scan_error = ScanError::UnexpectedEndOfString;
                    break;
                }
                self.scan_error = ScanError::InvalidCharacter;
            }
            self.pos += 1;
        }
    }

    fn scan(&mut self) -> SyntaxKind {
        self.scan_error = ScanError::None;
        self.token_offset = self.pos;
        let len = self.bytes.len();
        if self.pos >= len {
            self.token_offset = len;
            self.token = SyntaxKind::Eof;
            return self.token;
        }
        let code = self.bytes[self.pos];
        if is_ws_byte(code) {
            while self.pos < len && is_ws_byte(self.bytes[self.pos]) {
                self.pos += 1;
            }
            self.token = SyntaxKind::Trivia;
            return self.token;
        }
        if is_line_break_byte(code) {
            self.pos += 1;
            if code == b'\r' && self.bytes.get(self.pos) == Some(&b'\n') {
                self.pos += 1;
            }
            self.token = SyntaxKind::LineBreakTrivia;
            return self.token;
        }
        self.token = match code {
            b'{' => {
                self.pos += 1;
                SyntaxKind::OpenBrace
            }
            b'}' => {
                self.pos += 1;
                SyntaxKind::CloseBrace
            }
            b'[' => {
                self.pos += 1;
                SyntaxKind::OpenBracket
            }
            b']' => {
                self.pos += 1;
                SyntaxKind::CloseBracket
            }
            b':' => {
                self.pos += 1;
                SyntaxKind::Colon
            }
            b',' => {
                self.pos += 1;
                SyntaxKind::Comma
            }
            b'"' => {
                self.pos += 1;
                self.scan_string();
                SyntaxKind::StringLiteral
            }
            b'/' => {
                if self.bytes.get(self.pos + 1) == Some(&b'/') {
                    self.pos += 2;
                    while self.pos < len && !is_line_break_byte(self.bytes[self.pos]) {
                        self.pos += 1;
                    }
                    SyntaxKind::LineCommentTrivia
                } else if self.bytes.get(self.pos + 1) == Some(&b'*') {
                    self.pos += 2;
                    let safe_len = len.saturating_sub(1);
                    let mut closed = false;
                    while self.pos < safe_len {
                        let ch = self.bytes[self.pos];
                        if ch == b'*' && self.bytes.get(self.pos + 1) == Some(&b'/') {
                            self.pos += 2;
                            closed = true;
                            break;
                        }
                        self.pos += 1;
                        if is_line_break_byte(ch)
                            && ch == b'\r'
                            && self.bytes.get(self.pos) == Some(&b'\n')
                        {
                            self.pos += 1;
                        }
                    }
                    if !closed {
                        self.pos = len;
                        self.scan_error = ScanError::UnexpectedEndOfComment;
                    }
                    SyntaxKind::BlockCommentTrivia
                } else {
                    self.pos += 1;
                    SyntaxKind::Unknown
                }
            }
            b'-' => {
                self.pos += 1;
                if self.pos == len || !self.bytes[self.pos].is_ascii_digit() {
                    SyntaxKind::Unknown
                } else {
                    self.scan_number();
                    SyntaxKind::NumericLiteral
                }
            }
            b'0'..=b'9' => {
                self.scan_number();
                SyntaxKind::NumericLiteral
            }
            _ => {
                while self.pos < len && is_unknown_content_byte(self.bytes[self.pos]) {
                    self.pos += 1;
                }
                if self.token_offset != self.pos {
                    match &self.text[self.token_offset..self.pos] {
                        "true" => SyntaxKind::TrueKeyword,
                        "false" => SyntaxKind::FalseKeyword,
                        "null" => SyntaxKind::NullKeyword,
                        _ => SyntaxKind::Unknown,
                    }
                } else {
                    let ch_len = self.text[self.pos..]
                        .chars()
                        .next()
                        .map_or(1, char::len_utf8);
                    self.pos += ch_len;
                    SyntaxKind::Unknown
                }
            }
        };
        self.token
    }
}

// ============================================================================
// Fault-tolerant AST parser (matches jsonc-parser/lib/esm/impl/parser.js)
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NodeKind {
    Object,
    Array,
    Property,
    String,
    Number,
    Boolean,
    Null,
}

impl NodeKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Object => "object",
            Self::Array => "array",
            Self::Property => "property",
            Self::String => "string",
            Self::Number => "number",
            Self::Boolean => "boolean",
            Self::Null => "null",
        }
    }
}

struct AstNode {
    kind: NodeKind,
    offset: usize,
    length: usize,
    parent: Option<usize>,
    children: Vec<usize>,
    key_units: Option<Vec<u16>>,
}

struct TreeBuilder {
    nodes: Vec<AstNode>,
    current_parent: usize,
}

impl TreeBuilder {
    fn new() -> Self {
        Self {
            nodes: vec![AstNode {
                kind: NodeKind::Array,
                offset: 0,
                length: 0,
                parent: None,
                children: Vec::new(),
                key_units: None,
            }],
            current_parent: 0,
        }
    }

    fn push_node(
        &mut self,
        kind: NodeKind,
        offset: usize,
        length: usize,
        key_units: Option<Vec<u16>>,
    ) -> usize {
        let id = self.nodes.len();
        self.nodes.push(AstNode {
            kind,
            offset,
            length,
            parent: Some(self.current_parent),
            children: Vec::new(),
            key_units,
        });
        self.nodes[self.current_parent].children.push(id);
        id
    }

    fn ensure_property_complete(&mut self, end_offset: usize) {
        if self.nodes[self.current_parent].kind == NodeKind::Property {
            let start = self.nodes[self.current_parent].offset;
            self.nodes[self.current_parent].length = end_offset.saturating_sub(start);
            if let Some(p) = self.nodes[self.current_parent].parent {
                self.current_parent = p;
            }
        }
    }

    fn on_object_begin(&mut self, offset: usize) {
        let id = self.push_node(NodeKind::Object, offset, 0, None);
        self.current_parent = id;
    }

    fn on_object_property(&mut self, name: Vec<u16>, offset: usize, length: usize) {
        let prop_id = self.push_node(NodeKind::Property, offset, 0, None);
        self.current_parent = prop_id;
        self.push_node(NodeKind::String, offset, length, Some(name));
    }

    fn on_object_end(&mut self, offset: usize, length: usize) {
        let end = offset + length;
        self.ensure_property_complete(end);
        let start = self.nodes[self.current_parent].offset;
        self.nodes[self.current_parent].length = end.saturating_sub(start);
        if let Some(p) = self.nodes[self.current_parent].parent {
            self.current_parent = p;
        }
        self.ensure_property_complete(end);
    }

    fn on_array_begin(&mut self, offset: usize) {
        let id = self.push_node(NodeKind::Array, offset, 0, None);
        self.current_parent = id;
    }

    fn on_array_end(&mut self, offset: usize, length: usize) {
        let end = offset + length;
        let start = self.nodes[self.current_parent].offset;
        self.nodes[self.current_parent].length = end.saturating_sub(start);
        if let Some(p) = self.nodes[self.current_parent].parent {
            self.current_parent = p;
        }
        self.ensure_property_complete(end);
    }

    fn on_literal(&mut self, kind: NodeKind, offset: usize, length: usize) {
        self.push_node(kind, offset, length, None);
        self.ensure_property_complete(offset + length);
    }

    fn on_comma(&mut self, offset: usize) {
        if self.nodes[self.current_parent].kind == NodeKind::Property {
            self.ensure_property_complete(offset);
        }
    }
}

struct TreeParser<'a> {
    scanner: Scanner<'a>,
    builder: TreeBuilder,
}

impl<'a> TreeParser<'a> {
    fn scan_next(&mut self) -> SyntaxKind {
        loop {
            let token = self.scanner.scan();
            match token {
                SyntaxKind::LineCommentTrivia
                | SyntaxKind::BlockCommentTrivia
                | SyntaxKind::Unknown
                | SyntaxKind::Trivia
                | SyntaxKind::LineBreakTrivia => {}
                _ => return token,
            }
        }
    }

    fn skip_tokens(&mut self, skip_until_after: &[SyntaxKind], skip_until: &[SyntaxKind]) {
        if skip_until_after.is_empty() && skip_until.is_empty() {
            return;
        }
        let mut token = self.scanner.get_token();
        while token != SyntaxKind::Eof {
            if skip_until_after.contains(&token) {
                self.scan_next();
                break;
            }
            if skip_until.contains(&token) {
                break;
            }
            token = self.scan_next();
        }
    }

    fn parse_string(&mut self, is_value: bool) -> bool {
        let offset = self.scanner.get_token_offset();
        let length = self.scanner.get_token_length();
        if is_value {
            self.builder.on_literal(NodeKind::String, offset, length);
        } else {
            let name = self.scanner.string_value.clone();
            self.builder.on_object_property(name, offset, length);
        }
        self.scan_next();
        true
    }

    fn parse_literal(&mut self) -> bool {
        let offset = self.scanner.get_token_offset();
        let length = self.scanner.get_token_length();
        match self.scanner.get_token() {
            SyntaxKind::NumericLiteral => {
                self.builder.on_literal(NodeKind::Number, offset, length);
            }
            SyntaxKind::NullKeyword => {
                self.builder.on_literal(NodeKind::Null, offset, length);
            }
            SyntaxKind::TrueKeyword | SyntaxKind::FalseKeyword => {
                self.builder.on_literal(NodeKind::Boolean, offset, length);
            }
            _ => return false,
        }
        self.scan_next();
        true
    }

    fn parse_property(&mut self) -> bool {
        if self.scanner.get_token() != SyntaxKind::StringLiteral {
            self.skip_tokens(&[], &[SyntaxKind::CloseBrace, SyntaxKind::Comma]);
            return false;
        }
        self.parse_string(false);
        if self.scanner.get_token() == SyntaxKind::Colon {
            self.scan_next();
            if !self.parse_value() {
                self.skip_tokens(&[], &[SyntaxKind::CloseBrace, SyntaxKind::Comma]);
            }
        } else {
            self.skip_tokens(&[], &[SyntaxKind::CloseBrace, SyntaxKind::Comma]);
        }
        true
    }

    fn parse_object(&mut self) -> bool {
        self.builder
            .on_object_begin(self.scanner.get_token_offset());
        self.scan_next();
        while self.scanner.get_token() != SyntaxKind::CloseBrace
            && self.scanner.get_token() != SyntaxKind::Eof
        {
            if self.scanner.get_token() == SyntaxKind::Comma {
                self.builder.on_comma(self.scanner.get_token_offset());
                self.scan_next();
            }
            if !self.parse_property() {
                self.skip_tokens(&[], &[SyntaxKind::CloseBrace, SyntaxKind::Comma]);
            }
        }
        self.builder.on_object_end(
            self.scanner.get_token_offset(),
            self.scanner.get_token_length(),
        );
        if self.scanner.get_token() != SyntaxKind::CloseBrace {
            self.skip_tokens(&[SyntaxKind::CloseBrace], &[]);
        } else {
            self.scan_next();
        }
        true
    }

    fn parse_array(&mut self) -> bool {
        self.builder.on_array_begin(self.scanner.get_token_offset());
        self.scan_next();
        while self.scanner.get_token() != SyntaxKind::CloseBracket
            && self.scanner.get_token() != SyntaxKind::Eof
        {
            if self.scanner.get_token() == SyntaxKind::Comma {
                self.builder.on_comma(self.scanner.get_token_offset());
                self.scan_next();
            }
            if !self.parse_value() {
                self.skip_tokens(&[], &[SyntaxKind::CloseBracket, SyntaxKind::Comma]);
            }
        }
        self.builder.on_array_end(
            self.scanner.get_token_offset(),
            self.scanner.get_token_length(),
        );
        if self.scanner.get_token() != SyntaxKind::CloseBracket {
            self.skip_tokens(&[SyntaxKind::CloseBracket], &[]);
        } else {
            self.scan_next();
        }
        true
    }

    fn parse_value(&mut self) -> bool {
        match self.scanner.get_token() {
            SyntaxKind::OpenBracket => self.parse_array(),
            SyntaxKind::OpenBrace => self.parse_object(),
            SyntaxKind::StringLiteral => self.parse_string(true),
            _ => self.parse_literal(),
        }
    }
}

fn parse_tree(text: &str) -> (Vec<AstNode>, Option<usize>) {
    let mut parser = TreeParser {
        scanner: Scanner::new(text),
        builder: TreeBuilder::new(),
    };
    parser.scan_next();
    if parser.scanner.get_token() != SyntaxKind::Eof {
        parser.parse_value();
    }
    let mut nodes = parser.builder.nodes;
    let root = nodes[0].children.first().copied();
    if let Some(root_id) = root {
        nodes[root_id].parent = None;
    }
    (nodes, root)
}

#[derive(Debug, Clone)]
enum PathSeg {
    Key(Vec<u16>),
    Index(usize),
}

impl PathSeg {
    fn from_public(seg: &JsonPathSegment) -> Self {
        match seg {
            JsonPathSegment::Key(k) => Self::Key(k.encode_utf16().collect()),
            JsonPathSegment::Index(i) => Self::Index(*i),
        }
    }
}

fn find_node_at_location(
    nodes: &[AstNode],
    root: Option<usize>,
    path: &[PathSeg],
) -> Option<usize> {
    let mut node_id = root?;
    for seg in path {
        match seg {
            PathSeg::Key(key_units) => {
                let node = &nodes[node_id];
                if node.kind != NodeKind::Object {
                    return None;
                }
                let mut found = None;
                for &prop_id in &node.children {
                    let prop = &nodes[prop_id];
                    if prop.children.len() == 2
                        && nodes[prop.children[0]].key_units.as_deref()
                            == Some(key_units.as_slice())
                    {
                        found = Some(prop.children[1]);
                        break;
                    }
                }
                node_id = found?;
            }
            PathSeg::Index(idx) => {
                let node = &nodes[node_id];
                if node.kind != NodeKind::Array || *idx >= node.children.len() {
                    return None;
                }
                node_id = node.children[*idx];
            }
        }
    }
    Some(node_id)
}

// ============================================================================
// Formatter (matches jsonc-parser/lib/esm/impl/format.js)
// ============================================================================

#[derive(Debug, Clone)]
struct Edit {
    offset: usize,
    length: usize,
    content: String,
}

#[derive(Debug, Clone)]
struct FormatOpts {
    tab_size: usize,
    insert_spaces: bool,
    eol: String,
}

fn is_eol_byte(b: u8) -> bool {
    b == b'\r' || b == b'\n'
}

fn repeat_str(s: &str, count: isize) -> String {
    if count <= 0 || s.is_empty() {
        return String::new();
    }
    s.repeat(count as usize)
}

fn compute_indent_level(content: &str, tab_size: usize) -> isize {
    let tab = if tab_size == 0 { 4 } else { tab_size };
    let mut n_chars = 0usize;
    for b in content.bytes() {
        if b == b' ' {
            n_chars += 1;
        } else if b == b'\t' {
            n_chars += tab;
        } else {
            break;
        }
    }
    (n_chars / tab) as isize
}

fn detect_eol(text: &str) -> Option<&'static str> {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\r' {
            if bytes.get(i + 1) == Some(&b'\n') {
                return Some("\r\n");
            }
            return Some("\r");
        } else if bytes[i] == b'\n' {
            return Some("\n");
        }
        i += 1;
    }
    None
}

fn get_eol<'a>(opts_eol: &'a str, text: &str) -> &'a str {
    if let Some(detected) = detect_eol(text) {
        return detected;
    }
    if opts_eol.is_empty() {
        "\n"
    } else {
        opts_eol
    }
}

fn format_range(
    document_text: &str,
    range: Option<(usize, usize)>,
    options: &FormatOpts,
) -> Vec<Edit> {
    let doc_bytes = document_text.as_bytes();
    let (format_text, format_text_start, range_start, range_end, initial_indent_level) =
        if let Some((offset, length)) = range {
            let r_start = offset;
            let r_end = offset + length;
            let mut fmt_start = r_start;
            while fmt_start > 0 && !is_eol_byte(doc_bytes[fmt_start - 1]) {
                fmt_start -= 1;
            }
            let mut end_off = r_end;
            while end_off < doc_bytes.len() && !is_eol_byte(doc_bytes[end_off]) {
                end_off += 1;
            }
            let slice = &document_text[fmt_start..end_off];
            let init_indent = compute_indent_level(slice, options.tab_size);
            (slice, fmt_start, r_start, r_end, init_indent)
        } else {
            (document_text, 0, 0, document_text.len(), 0)
        };

    let eol = get_eol(&options.eol, document_text);
    let tab_size = if options.tab_size == 0 {
        4
    } else {
        options.tab_size
    };
    let indent_value = if options.insert_spaces {
        " ".repeat(tab_size)
    } else {
        "\t".to_string()
    };

    let mut scanner = Scanner::new(format_text);
    let mut number_line_breaks: usize = 0;
    let mut indent_level: isize = 0;
    let mut has_error = false;
    let mut edit_operations: Vec<Edit> = Vec::new();

    let new_lines_and_indent = |n_breaks: usize, lvl: isize| -> String {
        let mut s = if n_breaks > 1 {
            eol.repeat(n_breaks)
        } else {
            eol.to_string()
        };
        let total = initial_indent_level + lvl;
        if total > 0 {
            s.push_str(&repeat_str(&indent_value, total));
        }
        s
    };

    let scan_next = |sc: &mut Scanner<'_>, n_breaks: &mut usize, err: &mut bool| -> SyntaxKind {
        let mut token = sc.scan();
        *n_breaks = 0;
        while matches!(token, SyntaxKind::Trivia | SyntaxKind::LineBreakTrivia) {
            if token == SyntaxKind::LineBreakTrivia {
                *n_breaks = 1;
            }
            token = sc.scan();
        }
        *err = token == SyntaxKind::Unknown || sc.get_token_error() != ScanError::None;
        token
    };

    let mut add_edit = |text: &str, start_offset: usize, end_offset: usize, err: bool| {
        if !err
            && (range.is_none() || (start_offset < range_end && end_offset > range_start))
            && &document_text[start_offset..end_offset] != text
        {
            edit_operations.push(Edit {
                offset: start_offset,
                length: end_offset - start_offset,
                content: text.to_string(),
            });
        }
    };

    let mut first_token = scan_next(&mut scanner, &mut number_line_breaks, &mut has_error);
    if first_token != SyntaxKind::Eof {
        let first_token_start = scanner.get_token_offset() + format_text_start;
        let initial_indent = repeat_str(&indent_value, initial_indent_level);
        add_edit(
            &initial_indent,
            format_text_start,
            first_token_start,
            has_error,
        );
    }

    while first_token != SyntaxKind::Eof {
        let mut first_token_end =
            scanner.get_token_offset() + scanner.get_token_length() + format_text_start;
        let mut second_token = scan_next(&mut scanner, &mut number_line_breaks, &mut has_error);
        let mut replace_content = String::new();
        let mut needs_line_break = false;

        while number_line_breaks == 0
            && matches!(
                second_token,
                SyntaxKind::LineCommentTrivia | SyntaxKind::BlockCommentTrivia
            )
        {
            let comment_token_start = scanner.get_token_offset() + format_text_start;
            add_edit(" ", first_token_end, comment_token_start, has_error);
            first_token_end =
                scanner.get_token_offset() + scanner.get_token_length() + format_text_start;
            needs_line_break = second_token == SyntaxKind::LineCommentTrivia;
            replace_content = if needs_line_break {
                new_lines_and_indent(number_line_breaks, indent_level)
            } else {
                String::new()
            };
            second_token = scan_next(&mut scanner, &mut number_line_breaks, &mut has_error);
        }

        if second_token == SyntaxKind::CloseBrace {
            if first_token != SyntaxKind::OpenBrace {
                indent_level -= 1;
                replace_content = new_lines_and_indent(number_line_breaks, indent_level);
            }
        } else if second_token == SyntaxKind::CloseBracket {
            if first_token != SyntaxKind::OpenBracket {
                indent_level -= 1;
                replace_content = new_lines_and_indent(number_line_breaks, indent_level);
            }
        } else {
            match first_token {
                SyntaxKind::OpenBracket | SyntaxKind::OpenBrace => {
                    indent_level += 1;
                    replace_content = new_lines_and_indent(number_line_breaks, indent_level);
                }
                SyntaxKind::Comma | SyntaxKind::LineCommentTrivia => {
                    replace_content = new_lines_and_indent(number_line_breaks, indent_level);
                }
                SyntaxKind::BlockCommentTrivia => {
                    if number_line_breaks > 0 {
                        replace_content = new_lines_and_indent(number_line_breaks, indent_level);
                    } else if !needs_line_break {
                        replace_content = " ".to_string();
                    }
                }
                SyntaxKind::Colon => {
                    if !needs_line_break {
                        replace_content = " ".to_string();
                    }
                }
                SyntaxKind::StringLiteral => {
                    if second_token == SyntaxKind::Colon && !needs_line_break {
                        replace_content.clear();
                    }
                }
                SyntaxKind::NullKeyword
                | SyntaxKind::TrueKeyword
                | SyntaxKind::FalseKeyword
                | SyntaxKind::NumericLiteral
                | SyntaxKind::CloseBrace
                | SyntaxKind::CloseBracket => {
                    if matches!(
                        second_token,
                        SyntaxKind::LineCommentTrivia | SyntaxKind::BlockCommentTrivia
                    ) && !needs_line_break
                    {
                        replace_content = " ".to_string();
                    } else if second_token != SyntaxKind::Comma && second_token != SyntaxKind::Eof {
                        has_error = true;
                    }
                }
                SyntaxKind::Unknown => {
                    has_error = true;
                }
                _ => {}
            }
            if number_line_breaks > 0
                && matches!(
                    second_token,
                    SyntaxKind::LineCommentTrivia | SyntaxKind::BlockCommentTrivia
                )
            {
                replace_content = new_lines_and_indent(number_line_breaks, indent_level);
            }
        }

        if second_token == SyntaxKind::Eof {
            replace_content.clear();
        }

        let second_token_start = scanner.get_token_offset() + format_text_start;
        add_edit(
            &replace_content,
            first_token_end,
            second_token_start,
            has_error,
        );
        first_token = second_token;
    }

    edit_operations
}

// ============================================================================
// Edit application & modification (matches jsonc-parser/lib/esm/impl/edit.js)
// ============================================================================

fn apply_edit(text: &str, edit: &Edit) -> String {
    let mut out = String::with_capacity(text.len() - edit.length + edit.content.len());
    out.push_str(&text[..edit.offset]);
    out.push_str(&edit.content);
    out.push_str(&text[edit.offset + edit.length..]);
    out
}

fn apply_edits(text: &str, mut edits: Vec<Edit>) -> String {
    edits.sort_by(|a, b| a.offset.cmp(&b.offset).then(a.length.cmp(&b.length)));
    let mut result = text.to_string();
    for edit in edits.iter().rev() {
        result = apply_edit(&result, edit);
    }
    result
}

fn with_formatting(text: &str, edit: Edit, options: &FormatOpts) -> Vec<Edit> {
    let mut new_text = apply_edit(text, &edit);
    let mut begin = edit.offset;
    let mut end = edit.offset + edit.content.len();
    if edit.length == 0 || edit.content.is_empty() {
        let bytes = new_text.as_bytes();
        while begin > 0 && !is_eol_byte(bytes[begin - 1]) {
            begin -= 1;
        }
        while end < bytes.len() && !is_eol_byte(bytes[end]) {
            end += 1;
        }
    }
    let fmt_edits = format_range(&new_text, Some((begin, end - begin)), options);
    for fmt_edit in fmt_edits.iter().rev() {
        new_text = apply_edit(&new_text, fmt_edit);
        begin = begin.min(fmt_edit.offset);
        end = end.max(fmt_edit.offset + fmt_edit.length);
        end = end + fmt_edit.content.len() - fmt_edit.length;
    }
    let edit_length = text.len() - (new_text.len() - end) - begin;
    vec![Edit {
        offset: begin,
        length: edit_length,
        content: new_text[begin..end].to_string(),
    }]
}

fn utf16_to_string(units: &[u16]) -> String {
    String::from_utf16_lossy(units)
}

fn serialize_value(val: &Value) -> Result<String, String> {
    serde_json::to_string(val).map_err(|e| format!("Failed to serialize JSON value: {e}"))
}

fn set_property(
    text: &str,
    original_path: &[PathSeg],
    mut value: Option<Value>,
    options: &FormatOpts,
    is_array_insertion: bool,
) -> Result<Vec<Edit>, String> {
    let mut path = original_path.to_vec();
    let (nodes, root) = parse_tree(text);
    let mut parent: Option<usize> = None;
    let mut last_segment: Option<PathSeg> = None;

    while let Some(seg) = path.pop() {
        last_segment = Some(seg.clone());
        parent = find_node_at_location(&nodes, root, &path);
        if parent.is_none() {
            if let Some(v) = value.take() {
                value = Some(match seg {
                    PathSeg::Key(k) => {
                        let mut map = serde_json::Map::new();
                        map.insert(utf16_to_string(&k), v);
                        Value::Object(map)
                    }
                    PathSeg::Index(_) => Value::Array(vec![v]),
                });
            } else {
                break;
            }
        } else {
            break;
        }
    }

    let Some(parent_id) = parent else {
        let Some(v) = value else {
            return Err("Can not delete in empty document".to_string());
        };
        let (offset, length) = root.map_or((0, 0), |r| (nodes[r].offset, nodes[r].length));
        return Ok(with_formatting(
            text,
            Edit {
                offset,
                length,
                content: serialize_value(&v)?,
            },
            options,
        ));
    };

    let parent_node = &nodes[parent_id];
    if parent_node.kind == NodeKind::Object {
        if let Some(PathSeg::Key(ref key_units)) = last_segment {
            let existing_prop_idx = parent_node.children.iter().position(|&prop_id| {
                let prop = &nodes[prop_id];
                prop.children.len() == 2
                    && nodes[prop.children[0]].key_units.as_deref() == Some(key_units.as_slice())
            });
            if let Some(prop_idx) = existing_prop_idx {
                let prop_id = parent_node.children[prop_idx];
                let prop_node = &nodes[prop_id];
                let val_node = &nodes[prop_node.children[1]];
                if let Some(v) = value {
                    return Ok(with_formatting(
                        text,
                        Edit {
                            offset: val_node.offset,
                            length: val_node.length,
                            content: serialize_value(&v)?,
                        },
                        options,
                    ));
                }
                let remove_begin;
                let mut remove_end = prop_node.offset + prop_node.length;
                if prop_idx > 0 {
                    let prev = &nodes[parent_node.children[prop_idx - 1]];
                    remove_begin = prev.offset + prev.length;
                } else {
                    remove_begin = parent_node.offset + 1;
                    if parent_node.children.len() > 1 {
                        let next = &nodes[parent_node.children[1]];
                        remove_end = next.offset;
                    }
                }
                return Ok(with_formatting(
                    text,
                    Edit {
                        offset: remove_begin,
                        length: remove_end.saturating_sub(remove_begin),
                        content: String::new(),
                    },
                    options,
                ));
            }
            let Some(v) = value else {
                return Ok(Vec::new());
            };
            let key_json = serialize_value(&Value::String(utf16_to_string(key_units)))?;
            let val_json = serialize_value(&v)?;
            let new_prop = format!("{key_json}: {val_json}");
            let edit = if let Some(&last_child_id) = parent_node.children.last() {
                let prev = &nodes[last_child_id];
                Edit {
                    offset: prev.offset + prev.length,
                    length: 0,
                    content: format!(",{new_prop}"),
                }
            } else {
                Edit {
                    offset: parent_node.offset + 1,
                    length: 0,
                    content: new_prop,
                }
            };
            return Ok(with_formatting(text, edit, options));
        }
    }

    if parent_node.kind == NodeKind::Array {
        if let Some(PathSeg::Index(idx)) = last_segment {
            let child_len = parent_node.children.len();
            if value.is_none() {
                if idx < child_len {
                    let to_remove = &nodes[parent_node.children[idx]];
                    let edit = if child_len == 1 {
                        let has_close = text
                            .as_bytes()
                            .get(parent_node.offset + parent_node.length.saturating_sub(1))
                            == Some(&b']');
                        let remove_len = if has_close {
                            parent_node.length.saturating_sub(2)
                        } else {
                            parent_node.length.saturating_sub(1)
                        };
                        Edit {
                            offset: parent_node.offset + 1,
                            length: remove_len,
                            content: String::new(),
                        }
                    } else if child_len - 1 == idx {
                        let prev = &nodes[parent_node.children[idx - 1]];
                        let offset = prev.offset + prev.length;
                        let end_offset = to_remove.offset + to_remove.length;
                        Edit {
                            offset,
                            length: end_offset.saturating_sub(offset),
                            content: String::new(),
                        }
                    } else {
                        let next = &nodes[parent_node.children[idx + 1]];
                        Edit {
                            offset: to_remove.offset,
                            length: next.offset.saturating_sub(to_remove.offset),
                            content: String::new(),
                        }
                    };
                    return Ok(with_formatting(text, edit, options));
                }
                return Err(format!(
                    "Can not remove Array index {idx} as length is not sufficient"
                ));
            }

            if let Some(ref v) = value {
                let new_prop = serialize_value(v)?;
                let edit = if !is_array_insertion && idx < child_len {
                    let to_modify = &nodes[parent_node.children[idx]];
                    Edit {
                        offset: to_modify.offset,
                        length: to_modify.length,
                        content: new_prop,
                    }
                } else if child_len == 0 || idx == 0 {
                    Edit {
                        offset: parent_node.offset + 1,
                        length: 0,
                        content: if child_len == 0 {
                            new_prop
                        } else {
                            format!("{new_prop},")
                        },
                    }
                } else {
                    let clamped = idx.min(child_len);
                    let prev = &nodes[parent_node.children[clamped - 1]];
                    Edit {
                        offset: prev.offset + prev.length,
                        length: 0,
                        content: format!(",{new_prop}"),
                    }
                };
                return Ok(with_formatting(text, edit, options));
            }
        }
    }

    let noun = if !matches!(last_segment, Some(PathSeg::Index(_))) {
        "index"
    } else {
        "property"
    };
    Err(format!(
        "Can not add {noun} to parent of type {}",
        parent_node.kind.as_str()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn opts_2sp() -> FormattingOptions {
        FormattingOptions {
            tab_size: 2,
            insert_spaces: true,
            eol: "\n".to_string(),
        }
    }

    #[test]
    fn preserves_line_block_and_inline_comments_on_update_and_add() {
        let src = "{\n  // Top settings comment\n  \"editor.fontSize\": 14, // inline comment\n  /* Multi-line\n     block comment */\n  \"editor.tabSize\": 4\n}\n";

        let updated = modify_jsonc(
            src,
            &[JsonPathSegment::Key("editor.fontSize".into())],
            Some(&json!(18)),
            &opts_2sp(),
        )
        .unwrap();
        assert_eq!(
            updated,
            "{\n  // Top settings comment\n  \"editor.fontSize\": 18, // inline comment\n  /* Multi-line\n     block comment */\n  \"editor.tabSize\": 4\n}\n"
        );

        let added = modify_jsonc(
            &updated,
            &[JsonPathSegment::Key("editor.wordWrap".into())],
            Some(&json!("on")),
            &opts_2sp(),
        )
        .unwrap();
        assert!(added.contains("// Top settings comment"));
        assert!(added.contains("// inline comment"));
        assert!(added.contains("/* Multi-line\n     block comment */"));
        assert!(added.contains("\"editor.wordWrap\": \"on\""));
        let parsed: Value = serde_json::from_str(&strip_jsonc_comments(&added)).unwrap();
        assert_eq!(parsed["editor.fontSize"], json!(18));
        assert_eq!(parsed["editor.tabSize"], json!(4));
        assert_eq!(parsed["editor.wordWrap"], json!("on"));
    }

    #[test]
    fn preserves_inline_block_comments_around_value() {
        let src = "{\n  \"a\": /* before */ 1 /* after */,\n  \"b\": 2\n}\n";
        let out = modify_jsonc(
            src,
            &[JsonPathSegment::Key("a".into())],
            Some(&json!(42)),
            &opts_2sp(),
        )
        .unwrap();
        assert_eq!(
            out,
            "{\n  \"a\": /* before */ 42 /* after */,\n  \"b\": 2\n}\n"
        );
    }

    #[test]
    fn preserves_comments_inside_strings_and_escaped_quotes() {
        let src = "{\n  \"url\": \"https://example.com/*not-a-comment*/\",\n  \"quote\": \"he said \\\"hi\\\" // still string\",\n  \"editor.fontSize\": 14\n}\n";
        let out = set_jsonc_property(src, "editor.fontSize", Some(&json!(16))).unwrap();
        assert!(out.contains("\"https://example.com/*not-a-comment*/\""));
        assert!(out.contains("\"he said \\\"hi\\\" // still string\""));
        assert!(out.contains("\"editor.fontSize\": 16"));

        let stripped = strip_jsonc_comments(&out);
        let parsed: Value = serde_json::from_str(&stripped).unwrap();
        assert_eq!(parsed["url"], json!("https://example.com/*not-a-comment*/"));
        assert_eq!(parsed["quote"], json!("he said \"hi\" // still string"));
        assert_eq!(parsed["editor.fontSize"], json!(16));
    }

    #[test]
    fn handles_trailing_commas_cleanly() {
        let src = "{\n  // comment\n  \"a\": 1,\n}\n";
        let added = modify_jsonc(
            src,
            &[JsonPathSegment::Key("b".into())],
            Some(&json!(2)),
            &opts_2sp(),
        )
        .unwrap();
        assert_eq!(added, "{\n  // comment\n  \"a\": 1,\n  \"b\": 2,\n}\n");

        let deleted = modify_jsonc(
            &added,
            &[JsonPathSegment::Key("b".into())],
            None,
            &opts_2sp(),
        )
        .unwrap();
        assert_eq!(deleted, "{\n  // comment\n  \"a\": 1,\n}\n");
    }

    #[test]
    fn deletes_first_middle_last_and_missing_object_keys() {
        let src = "{\n  // c1\n  \"a\": 1,\n  // c2\n  \"b\": 2,\n  // c3\n  \"c\": 3\n}\n";

        let no_b =
            modify_jsonc(src, &[JsonPathSegment::Key("b".into())], None, &opts_2sp()).unwrap();
        assert_eq!(no_b, "{\n  // c1\n  \"a\": 1,\n  // c3\n  \"c\": 3\n}\n");

        let no_a = modify_jsonc(
            &no_b,
            &[JsonPathSegment::Key("a".into())],
            None,
            &opts_2sp(),
        )
        .unwrap();
        assert_eq!(no_a, "{\n  \"c\": 3\n}\n");

        let no_missing = modify_jsonc(
            &no_a,
            &[JsonPathSegment::Key("doesNotExist".into())],
            None,
            &opts_2sp(),
        )
        .unwrap();
        assert_eq!(no_missing, no_a);

        let empty = modify_jsonc(
            &no_a,
            &[JsonPathSegment::Key("c".into())],
            None,
            &opts_2sp(),
        )
        .unwrap();
        assert_eq!(empty, "{\n}\n");
    }

    #[test]
    fn handles_nested_language_overrides_and_creates_missing_parents() {
        let src = "{\n  // Top\n  \"editor.fontSize\": 14\n}\n";
        let created = modify_jsonc(
            src,
            &[
                JsonPathSegment::Key("[rust]".into()),
                JsonPathSegment::Key("editor.tabSize".into()),
            ],
            Some(&json!(4)),
            &opts_2sp(),
        )
        .unwrap();
        assert_eq!(
            created,
            "{\n  // Top\n  \"editor.fontSize\": 14,\n  \"[rust]\": {\n    \"editor.tabSize\": 4\n  }\n}\n"
        );

        let updated = modify_jsonc(
            &created,
            &[
                JsonPathSegment::Key("[rust]".into()),
                JsonPathSegment::Key("editor.tabSize".into()),
            ],
            Some(&json!(2)),
            &opts_2sp(),
        )
        .unwrap();
        assert!(updated.contains("// Top"));
        let parsed: Value = serde_json::from_str(&strip_jsonc_comments(&updated)).unwrap();
        assert_eq!(parsed["[rust]"]["editor.tabSize"], json!(2));
    }

    #[test]
    fn set_jsonc_property_respects_flat_and_existing_nested_keys() {
        // Flat key in empty file -> creates flat dotted key
        let created = set_jsonc_property("", "editor.fontSize", Some(&json!(16))).unwrap();
        assert_eq!(created, "{\n    \"editor.fontSize\": 16\n}");

        // Existing nested key -> updates in place without duplicating flat key
        let nested = "{\n  // nested style\n  \"editor\": {\n    \"fontSize\": 14,\n    \"tabSize\": 2\n  }\n}\n";
        let updated = set_jsonc_property(nested, "editor.fontSize", Some(&json!(20))).unwrap();
        assert!(updated.contains("// nested style"));
        let parsed: Value = serde_json::from_str(&strip_jsonc_comments(&updated)).unwrap();
        assert_eq!(parsed["editor"]["fontSize"], json!(20));
        assert_eq!(parsed["editor"]["tabSize"], json!(2));
        assert!(parsed.get("editor.fontSize").is_none());

        // Delete existing nested key -> leaves sibling intact
        let deleted = set_jsonc_property(&updated, "editor.fontSize", None).unwrap();
        let parsed_del: Value = serde_json::from_str(&strip_jsonc_comments(&deleted)).unwrap();
        assert!(parsed_del["editor"].get("fontSize").is_none());
        assert_eq!(parsed_del["editor"]["tabSize"], json!(2));

        // Delete on empty/comment-only file is a clean no-op
        assert_eq!(set_jsonc_property("", "editor.fontSize", None).unwrap(), "");
        assert_eq!(
            set_jsonc_property("// comment\n", "editor.fontSize", None).unwrap(),
            "// comment\n"
        );
    }

    #[test]
    fn keybindings_array_append_insert_replace_delete_preserves_comments() {
        let kb = "[\n  // User keybindings\n  {\n    \"key\": \"ctrl+shift+p\",\n    \"command\": \"workbench.action.showCommands\"\n  }\n]\n";

        // Append via Index(usize::MAX)
        let appended = modify_jsonc(
            kb,
            &[JsonPathSegment::Index(usize::MAX)],
            Some(&json!({"key": "ctrl+b", "command": "workbench.action.toggleSidebarVisibility"})),
            &opts_2sp(),
        )
        .unwrap();
        assert!(appended.contains("// User keybindings"));
        let parsed: Value = serde_json::from_str(&strip_jsonc_comments(&appended)).unwrap();
        assert_eq!(parsed.as_array().unwrap().len(), 2);
        assert_eq!(parsed[1]["key"], json!("ctrl+b"));

        // Insert at index 0 without overwriting
        let inserted = insert_jsonc_array_element(
            &appended,
            &[],
            0,
            &json!({"key": "f1", "command": "help"}),
            &opts_2sp(),
        )
        .unwrap();
        let parsed2: Value = serde_json::from_str(&strip_jsonc_comments(&inserted)).unwrap();
        assert_eq!(parsed2.as_array().unwrap().len(), 3);
        assert_eq!(parsed2[0]["key"], json!("f1"));
        assert_eq!(parsed2[1]["key"], json!("ctrl+shift+p"));
        assert_eq!(parsed2[2]["key"], json!("ctrl+b"));

        // Replace element 1's nested key
        let replaced = modify_jsonc(
            &inserted,
            &[
                JsonPathSegment::Index(1),
                JsonPathSegment::Key("key".into()),
            ],
            Some(&json!("ctrl+p")),
            &opts_2sp(),
        )
        .unwrap();
        let parsed3: Value = serde_json::from_str(&strip_jsonc_comments(&replaced)).unwrap();
        assert_eq!(parsed3[1]["key"], json!("ctrl+p"));

        // Delete last and first elements
        let del_last =
            modify_jsonc(&replaced, &[JsonPathSegment::Index(2)], None, &opts_2sp()).unwrap();
        let parsed4: Value = serde_json::from_str(&strip_jsonc_comments(&del_last)).unwrap();
        assert_eq!(parsed4.as_array().unwrap().len(), 2);

        let del_first =
            modify_jsonc(&del_last, &[JsonPathSegment::Index(0)], None, &opts_2sp()).unwrap();
        let parsed5: Value = serde_json::from_str(&strip_jsonc_comments(&del_first)).unwrap();
        assert_eq!(parsed5.as_array().unwrap().len(), 1);
        assert_eq!(parsed5[0]["key"], json!("ctrl+p"));

        // Single-line array delete last produces valid JSON
        let single =
            modify_jsonc("[1, 2]", &[JsonPathSegment::Index(1)], None, &opts_2sp()).unwrap();
        assert_eq!(single, "[\n  1\n]");
    }

    #[test]
    fn preserves_crlf_and_tabs_and_detects_formatting() {
        let crlf_tabs = "{\r\n\t// tab comment\r\n\t\"a\": 1\r\n}\r\n";
        let detected = FormattingOptions::detect(crlf_tabs);
        assert!(!detected.insert_spaces);
        assert_eq!(detected.eol, "\r\n");

        let out = set_jsonc_property(crlf_tabs, "b", Some(&json!(2))).unwrap();
        assert_eq!(
            out,
            "{\r\n\t// tab comment\r\n\t\"a\": 1,\r\n\t\"b\": 2\r\n}\r\n"
        );

        let two_sp = "{\n  \"a\": 1\n}\n";
        let detected2 = FormattingOptions::detect(two_sp);
        assert!(detected2.insert_spaces);
        assert_eq!(detected2.tab_size, 2);
        assert_eq!(detected2.eol, "\n");
    }

    #[test]
    fn handles_unicode_cjk_emoji_bom_and_surrogate_escapes() {
        let src = "\u{FEFF}{\n  // 日本語コメント 🚀\n  \"greeting\": \"こんにちは 🎉\",\n  \"\\uD83D\\uDE00\": 1,\n  \"editor.fontSize\": 14,\n}\n";
        let out1 = set_jsonc_property(src, "editor.fontSize", Some(&json!(22))).unwrap();
        assert!(out1.starts_with('\u{FEFF}'));
        assert!(out1.contains("// 日本語コメント 🚀"));
        assert!(out1.contains("\"こんにちは 🎉\""));
        assert!(out1.contains("\"editor.fontSize\": 22"));

        let out2 = modify_jsonc(
            &out1,
            &[JsonPathSegment::Key("😀".into())],
            Some(&json!(99)),
            &opts_2sp(),
        )
        .unwrap();
        assert!(out2.contains("\"\\uD83D\\uDE00\": 99"));
    }

    #[test]
    fn strip_jsonc_comments_preserves_exact_line_structure() {
        let src = "{\r\n  // line 日本語 🚀\r\n  /* multi\r\n     block */\r\n  \"url\": \"https://a.b/*c*/\",\r\n  \"n\": 1\r\n}";
        let stripped = strip_jsonc_comments(src);
        assert_eq!(
            stripped.matches("\r\n").count(),
            src.matches("\r\n").count()
        );
        assert!(!stripped.contains("日本語"));
        assert!(!stripped.contains("multi"));
        let parsed: Value = serde_json::from_str(&stripped).unwrap();
        assert_eq!(parsed["url"], json!("https://a.b/*c*/"));
        assert_eq!(parsed["n"], json!(1));

        // Adjacent tokens separated only by a block comment do not fuse
        assert_eq!(strip_jsonc_comments("1/*c*/2"), "1     2");
        // Unclosed block comment at EOF does not panic
        assert_eq!(
            strip_jsonc_comments("{\"a\":1}/* unclosed"),
            "{\"a\":1}           "
        );
        assert_eq!(strip_jsonc_comments("/*"), "  ");
    }

    #[test]
    fn error_paths_return_clean_errors_without_panicking() {
        assert!(modify_jsonc("", &[JsonPathSegment::Key("a".into())], None, &opts_2sp()).is_err());
        assert!(modify_jsonc("[1, 2]", &[JsonPathSegment::Index(5)], None, &opts_2sp()).is_err());
        assert!(modify_jsonc(
            "{\"a\": 1}",
            &[
                JsonPathSegment::Key("a".into()),
                JsonPathSegment::Key("b".into()),
            ],
            Some(&json!(2)),
            &opts_2sp(),
        )
        .is_err());
        assert!(modify_jsonc(
            "[1, 2]",
            &[JsonPathSegment::Key("k".into())],
            Some(&json!(2)),
            &opts_2sp(),
        )
        .is_err());
        assert!(modify_jsonc(
            "{\"a\": 1}",
            &[JsonPathSegment::Index(0)],
            Some(&json!(2)),
            &opts_2sp(),
        )
        .is_err());
        assert!(set_jsonc_property("{}", "", Some(&json!(1))).is_err());
    }

    #[test]
    fn mixed_nested_dotted_keys_empty_containers_and_root_replace() {
        // Mixed nested object with dotted inner key: updates in place
        let mixed =
            "{\n  \"editor\": {\n    \"minimap.enabled\": true,\n    \"tabSize\": 4\n  }\n}\n";
        let updated =
            set_jsonc_property(mixed, "editor.minimap.enabled", Some(&json!(false))).unwrap();
        let parsed: Value = serde_json::from_str(&strip_jsonc_comments(&updated)).unwrap();
        assert_eq!(parsed["editor"]["minimap.enabled"], json!(false));
        assert_eq!(parsed["editor"]["tabSize"], json!(4));

        // Empty object & commented empty array
        let from_empty_obj = modify_jsonc(
            "{}",
            &[JsonPathSegment::Key("a".into())],
            Some(&json!(1)),
            &opts_2sp(),
        )
        .unwrap();
        assert_eq!(from_empty_obj, "{\n  \"a\": 1\n}");

        let from_commented_arr = modify_jsonc(
            "[\n  // Place your key bindings here\n]",
            &[JsonPathSegment::Index(usize::MAX)],
            Some(&json!({"key": "ctrl+s", "command": "save"})),
            &opts_2sp(),
        )
        .unwrap();
        assert!(from_commented_arr.contains("// Place your key bindings here"));
        assert!(from_commented_arr.contains("\"ctrl+s\""));

        // Replace root value via empty path
        let replaced_root = modify_jsonc(
            "{\"old\": 1}",
            &[],
            Some(&json!({"new": [1, 2]})),
            &opts_2sp(),
        )
        .unwrap();
        let parsed_root: Value = serde_json::from_str(&replaced_root).unwrap();
        assert_eq!(parsed_root, json!({"new": [1, 2]}));

        // FormattingOptions::detect ignores leading block comments and whitespace-only lines
        let tricky = "/*\n * Header\n */\n{\n   \n  \"a\": 1\n}\n";
        let detected = FormattingOptions::detect(tricky);
        assert!(detected.insert_spaces);
        assert_eq!(detected.tab_size, 2);
        assert_eq!(detected.eol, "\n");
    }

    #[test]
    fn utf8_char_boundary_regressions_do_not_panic() {
        // 1. Invalid backslash escape followed by multi-byte UTF-8 (e.g. unescaped Windows path)
        let invalid_esc = "{\n  \"a\": \"\\é\",\n  \"p\": \"C:\\Üser\\🚀\",\n  \"b\": 1\n}\n";
        let updated = set_jsonc_property(invalid_esc, "b", Some(&json!(2))).unwrap();
        assert_eq!(
            updated,
            "{\n  \"a\": \"\\é\",\n  \"p\": \"C:\\Üser\\🚀\",\n  \"b\": 2\n}\n"
        );
        assert_eq!(
            strip_jsonc_comments("{\"a\": \"\\é\"} // hi\n"),
            "{\"a\": \"\\é\"}      \n"
        );

        // 2. Deleting the sole element of an unclosed array ending in multi-byte UTF-8
        let unclosed = modify_jsonc(
            "[\"é",
            &[JsonPathSegment::Index(0)],
            None,
            &FormattingOptions::default(),
        )
        .unwrap();
        assert_eq!(unclosed, "[");

        let unclosed_emoji = modify_jsonc(
            "[\"🚀",
            &[JsonPathSegment::Index(0)],
            None,
            &FormattingOptions::default(),
        )
        .unwrap();
        assert_eq!(unclosed_emoji, "[");
    }
}
