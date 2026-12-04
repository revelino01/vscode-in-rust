//! Comment- and formatting-preserving JSONC editing engine for `settings.json` and `keybindings.json`.
//!
//! Public API mirrors `configuration::jsonc_edit` (`FormattingOptions`, `JsonPathSegment`,
//! `modify_jsonc`, `insert_jsonc_array_element`, `set_jsonc_property`, `strip_jsonc_comments`)
//! so switching delegation to `jsonc_edit` after merge is a one-line import swap.

use serde_json::{json, Value};
use std::path::Path;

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
    /// Detect indentation (`insert_spaces`, `tab_size`) and EOL (`\r\n` / `\n` / `\r`)
    /// from existing JSONC text.
    pub fn detect(text: &str) -> Self {
        let eol = if text.contains("\r\n") {
            "\r\n".to_string()
        } else if text.contains('\n') {
            "\n".to_string()
        } else if text.contains('\r') {
            "\r".to_string()
        } else {
            "\n".to_string()
        };

        let mut insert_spaces = true;
        let mut tab_size = 4usize;

        for line in text.split(['\n', '\r']) {
            if line.is_empty() {
                continue;
            }
            let first = line.as_bytes()[0];
            if first == b'\t' {
                insert_spaces = false;
                tab_size = 4;
                break;
            } else if first == b' ' {
                let spaces = line.bytes().take_while(|&b| b == b' ').count();
                if spaces > 0 && spaces < line.len() {
                    insert_spaces = true;
                    tab_size = spaces.clamp(1, 8);
                    break;
                }
            }
        }

        Self {
            tab_size,
            insert_spaces,
            eol,
        }
    }

    pub fn indent_unit(&self) -> String {
        if self.insert_spaces {
            " ".repeat(self.tab_size.max(1))
        } else {
            "\t".to_string()
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JsonPathSegment {
    Key(String),
    Index(usize),
}

/// Strip `//` and `/* */` comments preserving exact line structure (strings untouched).
pub fn strip_jsonc_comments(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0usize;
    let len = bytes.len();

    while i < len {
        let b = bytes[i];
        if b == b'"' {
            let start = i;
            i += 1;
            while i < len {
                if bytes[i] == b'\\' {
                    i += 1;
                    if i < len {
                        let ch = text[i..].chars().next().unwrap();
                        i += ch.len_utf8();
                    }
                } else if bytes[i] == b'"' {
                    i += 1;
                    break;
                } else {
                    let ch = text[i..].chars().next().unwrap();
                    i += ch.len_utf8();
                }
            }
            out.push_str(&text[start..i]);
        } else if b == b'/' && i + 1 < len && bytes[i + 1] == b'/' {
            i += 2;
            while i < len && bytes[i] != b'\n' && bytes[i] != b'\r' {
                i += 1;
            }
        } else if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            i += 2;
            while i < len {
                if bytes[i] == b'*' && i + 1 < len && bytes[i + 1] == b'/' {
                    i += 2;
                    break;
                }
                if bytes[i] == b'\n' || bytes[i] == b'\r' {
                    out.push(bytes[i] as char);
                }
                i += 1;
            }
        } else {
            let ch = text[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }

    out
}

// ── Span-preserving JSONC AST ────────────────────────────────────────────────

#[derive(Debug, Clone)]
struct JsoncNode {
    start: usize,
    end: usize,
    kind: JsoncKind,
}

#[derive(Debug, Clone)]
enum JsoncKind {
    Object {
        properties: Vec<JsoncProperty>,
    },
    Array {
        elements: Vec<JsoncElement>,
    },
    Primitive,
}

#[derive(Debug, Clone)]
struct JsoncProperty {
    key: String,
    key_start: usize,
    value: JsoncNode,
    /// Byte offset of the comma immediately following this property, if present.
    comma_pos: Option<usize>,
}

#[derive(Debug, Clone)]
struct JsoncElement {
    value: JsoncNode,
    /// Byte offset of the comma immediately following this element, if present.
    comma_pos: Option<usize>,
}

struct Parser<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn new(src: &'a str) -> Self {
        let mut pos = 0;
        if src.starts_with('\u{FEFF}') {
            pos = '\u{FEFF}'.len_utf8();
        }
        Self {
            src,
            bytes: src.as_bytes(),
            pos,
        }
    }

    fn skip_ws_and_comments(&mut self) -> Result<(), String> {
        let len = self.bytes.len();
        while self.pos < len {
            let b = self.bytes[self.pos];
            if b.is_ascii_whitespace() {
                self.pos += 1;
            } else if b == b'/' && self.pos + 1 < len && self.bytes[self.pos + 1] == b'/' {
                self.pos += 2;
                while self.pos < len && self.bytes[self.pos] != b'\n' && self.bytes[self.pos] != b'\r'
                {
                    self.pos += 1;
                }
            } else if b == b'/' && self.pos + 1 < len && self.bytes[self.pos + 1] == b'*' {
                self.pos += 2;
                let mut closed = false;
                while self.pos + 1 < len {
                    if self.bytes[self.pos] == b'*' && self.bytes[self.pos + 1] == b'/' {
                        self.pos += 2;
                        closed = true;
                        break;
                    }
                    self.pos += 1;
                }
                if !closed {
                    return Err("Unterminated block comment in JSONC".to_string());
                }
            } else {
                break;
            }
        }
        Ok(())
    }

    fn parse_root(&mut self) -> Result<Option<JsoncNode>, String> {
        self.skip_ws_and_comments()?;
        if self.pos >= self.bytes.len() {
            return Ok(None);
        }
        let node = self.parse_value()?;
        self.skip_ws_and_comments()?;
        if self.pos < self.bytes.len() {
            return Err(format!(
                "Unexpected trailing content in JSONC at byte {}",
                self.pos
            ));
        }
        Ok(Some(node))
    }

    fn parse_value(&mut self) -> Result<JsoncNode, String> {
        self.skip_ws_and_comments()?;
        if self.pos >= self.bytes.len() {
            return Err("Unexpected end of JSONC input".to_string());
        }
        match self.bytes[self.pos] {
            b'{' => self.parse_object(),
            b'[' => self.parse_array(),
            b'"' => {
                let start = self.pos;
                let _ = self.parse_string()?;
                Ok(JsoncNode {
                    start,
                    end: self.pos,
                    kind: JsoncKind::Primitive,
                })
            }
            _ => self.parse_primitive(),
        }
    }

    fn parse_string(&mut self) -> Result<String, String> {
        let start = self.pos;
        if self.bytes.get(self.pos) != Some(&b'"') {
            return Err(format!("Expected '\"' at byte {}", self.pos));
        }
        self.pos += 1;
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b == b'\\' {
                self.pos += 1;
                if self.pos >= self.bytes.len() {
                    return Err("Unterminated escape sequence in JSONC string".to_string());
                }
                let ch = self.src[self.pos..].chars().next().unwrap();
                self.pos += ch.len_utf8();
            } else if b == b'"' {
                self.pos += 1;
                let raw = &self.src[start..self.pos];
                return serde_json::from_str::<String>(raw)
                    .map_err(|e| format!("Invalid JSON string at byte {start}: {e}"));
            } else {
                let ch = self.src[self.pos..].chars().next().unwrap();
                self.pos += ch.len_utf8();
            }
        }
        Err(format!("Unterminated string starting at byte {start}"))
    }

    fn parse_primitive(&mut self) -> Result<JsoncNode, String> {
        let start = self.pos;
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b.is_ascii_whitespace()
                || matches!(b, b',' | b'}' | b']' | b':' | b'/')
            {
                break;
            }
            let ch = self.src[self.pos..].chars().next().unwrap();
            self.pos += ch.len_utf8();
        }
        if self.pos == start {
            return Err(format!("Unexpected token at byte {}", self.pos));
        }
        let raw = &self.src[start..self.pos];
        serde_json::from_str::<Value>(raw)
            .map_err(|e| format!("Invalid JSON literal '{raw}' at byte {start}: {e}"))?;
        Ok(JsoncNode {
            start,
            end: self.pos,
            kind: JsoncKind::Primitive,
        })
    }

    fn parse_object(&mut self) -> Result<JsoncNode, String> {
        let start = self.pos;
        self.pos += 1; // '{'
        let mut properties = Vec::new();
        loop {
            self.skip_ws_and_comments()?;
            if self.pos >= self.bytes.len() {
                return Err(format!("Unterminated object starting at byte {start}"));
            }
            if self.bytes[self.pos] == b'}' {
                self.pos += 1;
                return Ok(JsoncNode {
                    start,
                    end: self.pos,
                    kind: JsoncKind::Object { properties },
                });
            }
            let key_start = self.pos;
            let key = self.parse_string()?;
            self.skip_ws_and_comments()?;
            if self.bytes.get(self.pos) != Some(&b':') {
                return Err(format!("Expected ':' after key '{key}' at byte {}", self.pos));
            }
            self.pos += 1;
            let value = self.parse_value()?;
            self.skip_ws_and_comments()?;
            let comma_pos = if self.bytes.get(self.pos) == Some(&b',') {
                let cp = self.pos;
                self.pos += 1;
                Some(cp)
            } else {
                None
            };
            properties.push(JsoncProperty {
                key,
                key_start,
                value,
                comma_pos,
            });
            if comma_pos.is_none() {
                self.skip_ws_and_comments()?;
                if self.bytes.get(self.pos) != Some(&b'}') {
                    return Err(format!(
                        "Expected ',' or '}}' in object at byte {}",
                        self.pos
                    ));
                }
            }
        }
    }

    fn parse_array(&mut self) -> Result<JsoncNode, String> {
        let start = self.pos;
        self.pos += 1; // '['
        let mut elements = Vec::new();
        loop {
            self.skip_ws_and_comments()?;
            if self.pos >= self.bytes.len() {
                return Err(format!("Unterminated array starting at byte {start}"));
            }
            if self.bytes[self.pos] == b']' {
                self.pos += 1;
                return Ok(JsoncNode {
                    start,
                    end: self.pos,
                    kind: JsoncKind::Array { elements },
                });
            }
            let value = self.parse_value()?;
            self.skip_ws_and_comments()?;
            let comma_pos = if self.bytes.get(self.pos) == Some(&b',') {
                let cp = self.pos;
                self.pos += 1;
                Some(cp)
            } else {
                None
            };
            elements.push(JsoncElement { value, comma_pos });
            if comma_pos.is_none() {
                self.skip_ws_and_comments()?;
                if self.bytes.get(self.pos) != Some(&b']') {
                    return Err(format!(
                        "Expected ',' or ']' in array at byte {}",
                        self.pos
                    ));
                }
            }
        }
    }
}

// ── Formatting & span helpers ────────────────────────────────────────────────

fn format_json_value(value: &Value, options: &FormattingOptions, base_indent: &str) -> String {
    let unit = options.indent_unit();
    let mut out = String::new();
    format_json_value_into(value, &unit, &options.eol, base_indent, &mut out);
    out
}

fn format_json_value_into(
    value: &Value,
    unit: &str,
    eol: &str,
    indent: &str,
    out: &mut String,
) {
    match value {
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {
            out.push_str(&serde_json::to_string(value).unwrap_or_else(|_| "null".to_string()));
        }
        Value::Array(items) => {
            if items.is_empty() {
                out.push_str("[]");
                return;
            }
            let child_indent = format!("{indent}{unit}");
            out.push('[');
            out.push_str(eol);
            for (idx, item) in items.iter().enumerate() {
                out.push_str(&child_indent);
                format_json_value_into(item, unit, eol, &child_indent, out);
                if idx + 1 < items.len() {
                    out.push(',');
                }
                out.push_str(eol);
            }
            out.push_str(indent);
            out.push(']');
        }
        Value::Object(map) => {
            if map.is_empty() {
                out.push_str("{}");
                return;
            }
            let child_indent = format!("{indent}{unit}");
            out.push('{');
            out.push_str(eol);
            for (idx, (k, v)) in map.iter().enumerate() {
                out.push_str(&child_indent);
                out.push_str(&serde_json::to_string(k).unwrap_or_else(|_| "\"\"".to_string()));
                out.push_str(": ");
                format_json_value_into(v, unit, eol, &child_indent, out);
                if idx + 1 < map.len() {
                    out.push(',');
                }
                out.push_str(eol);
            }
            out.push_str(indent);
            out.push('}');
        }
    }
}

fn line_indent_at(text: &str, pos: usize) -> String {
    let prefix = &text[..pos.min(text.len())];
    let line_start = prefix
        .rfind(['\n', '\r'])
        .map_or(0, |idx| idx + 1);
    text[line_start..pos.min(text.len())]
        .chars()
        .take_while(|c| *c == ' ' || *c == '\t')
        .collect()
}

fn is_only_ws_before_on_line(text: &str, pos: usize) -> Option<usize> {
    let prefix = &text[..pos.min(text.len())];
    let line_start = prefix.rfind('\n').map_or(0, |idx| idx + 1);
    if text[line_start..pos]
        .bytes()
        .all(|b| b == b' ' || b == b'\t' || b == b'\r')
    {
        Some(line_start)
    } else {
        None
    }
}

/// Find the byte offset right after the line ending (or end-of-line comment) following `pos`,
/// stopping before the newline characters themselves so inserting `eol` keeps inline comments
/// attached to the line they belong to.
fn end_of_line_before_eol(text: &str, pos: usize) -> usize {
    let bytes = text.as_bytes();
    let mut i = pos.min(bytes.len());
    while i < bytes.len() && bytes[i] != b'\n' && bytes[i] != b'\r' {
        i += 1;
    }
    i
}

/// Advance past horizontal whitespace and a single line ending if the rest of the line is empty.
fn consume_trailing_blank_eol(text: &str, pos: usize) -> usize {
    let bytes = text.as_bytes();
    let mut i = pos.min(bytes.len());
    while i < bytes.len() && (bytes[i] == b' ' || bytes[i] == b'\t') {
        i += 1;
    }
    if i < bytes.len() && bytes[i] == b'\r' {
        i += 1;
        if i < bytes.len() && bytes[i] == b'\n' {
            i += 1;
        }
        i
    } else if i < bytes.len() && bytes[i] == b'\n' {
        i + 1
    } else {
        pos
    }
}

fn apply_text_edits(text: &str, mut edits: Vec<(usize, usize, String)>) -> String {
    edits.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    let mut out = text.to_string();
    for (start, end, replacement) in edits {
        out.replace_range(start..end, &replacement);
    }
    out
}

fn build_nested_value(path: &[JsonPathSegment], value: &Value) -> Value {
    let mut current = value.clone();
    for seg in path.iter().rev() {
        match seg {
            JsonPathSegment::Key(k) => {
                let mut map = serde_json::Map::new();
                map.insert(k.clone(), current);
                current = Value::Object(map);
            }
            JsonPathSegment::Index(_) => {
                current = Value::Array(vec![current]);
            }
        }
    }
    current
}

fn remove_item_span(
    text: &str,
    item_start: usize,
    item_end: usize,
    comma_pos: Option<usize>,
    prev_comma_pos: Option<usize>,
    is_last: bool,
) -> Vec<(usize, usize, String)> {
    let mut edits = Vec::new();
    let del_start = is_only_ws_before_on_line(text, item_start).unwrap_or(item_start);

    if let Some(cp) = comma_pos {
        let after_comma = cp + 1;
        let del_end = if del_start < item_start {
            consume_trailing_blank_eol(text, after_comma)
        } else {
            // Inline removal: consume one space after comma if present
            if text.as_bytes().get(after_comma) == Some(&b' ') {
                after_comma + 1
            } else {
                after_comma
            }
        };
        edits.push((del_start, del_end, String::new()));
    } else {
        // No trailing comma on this item; if there is a previous item with a comma, remove that comma.
        if is_last {
            if let Some(prev_cp) = prev_comma_pos {
                edits.push((prev_cp, prev_cp + 1, String::new()));
            }
        }
        let del_end = if del_start < item_start {
            consume_trailing_blank_eol(text, item_end)
        } else {
            item_end
        };
        edits.push((del_start, del_end, String::new()));
    }
    edits
}

/// Comment- and formatting-preserving JSONC modification.
/// `value = Some(v)` sets/updates (or appends to array when `Index(i) >= len`);
/// `value = None` deletes (no-op for missing object key).
pub fn modify_jsonc(
    text: &str,
    path: &[JsonPathSegment],
    value: Option<&Value>,
    options: &FormattingOptions,
) -> Result<String, String> {
    let mut parser = Parser::new(text);
    let root_opt = parser.parse_root()?;

    if path.is_empty() {
        return match value {
            Some(v) => Ok(format_json_value(v, options, "")),
            None => Ok(String::new()),
        };
    }

    let Some(root) = root_opt else {
        let Some(val) = value else {
            return Ok(text.to_string());
        };
        let built = build_nested_value(path, val);
        let formatted = format_json_value(&built, options, "");
        if text.trim().is_empty() {
            return Ok(formatted);
        }
        // Preserve leading comments in a comment-only file.
        let mut out = text.to_string();
        if !out.ends_with('\n') && !out.ends_with('\r') {
            out.push_str(&options.eol);
        }
        out.push_str(&formatted);
        return Ok(out);
    };

    modify_node(text, &root, path, value, options, false)
}

/// Insert into a JSONC array at `path` at `index` without overwriting (`index >= len` appends).
pub fn insert_jsonc_array_element(
    text: &str,
    path: &[JsonPathSegment],
    index: usize,
    value: &Value,
    options: &FormattingOptions,
) -> Result<String, String> {
    let mut full_path = path.to_vec();
    full_path.push(JsonPathSegment::Index(index));
    let mut parser = Parser::new(text);
    let root_opt = parser.parse_root()?;
    let Some(root) = root_opt else {
        let built = build_nested_value(&full_path, value);
        let formatted = format_json_value(&built, options, "");
        if text.trim().is_empty() {
            return Ok(formatted);
        }
        let mut out = text.to_string();
        if !out.ends_with('\n') && !out.ends_with('\r') {
            out.push_str(&options.eol);
        }
        out.push_str(&formatted);
        return Ok(out);
    };
    modify_node(text, &root, &full_path, Some(value), options, true)
}

fn modify_node(
    text: &str,
    node: &JsoncNode,
    path: &[JsonPathSegment],
    value: Option<&Value>,
    options: &FormattingOptions,
    insert_array: bool,
) -> Result<String, String> {
    let (head, tail) = path
        .split_first()
        .ok_or_else(|| "Empty path in modify_node".to_string())?;

    match (&node.kind, head) {
        (JsoncKind::Object { properties }, JsonPathSegment::Key(key)) => {
            let existing_idx = properties.iter().position(|p| p.key == *key);
            if tail.is_empty() {
                match (existing_idx, value) {
                    (Some(idx), Some(val)) => {
                        let prop = &properties[idx];
                        let prop_indent = line_indent_at(text, prop.key_start);
                        let formatted = format_json_value(val, options, &prop_indent);
                        Ok(apply_text_edits(
                            text,
                            vec![(prop.value.start, prop.value.end, formatted)],
                        ))
                    }
                    (Some(idx), None) => {
                        let prop = &properties[idx];
                        let prev_comma = idx.checked_sub(1).and_then(|pi| properties[pi].comma_pos);
                        let is_last = idx + 1 == properties.len();
                        let edits = remove_item_span(
                            text,
                            prop.key_start,
                            prop.value.end,
                            prop.comma_pos,
                            prev_comma,
                            is_last,
                        );
                        Ok(apply_text_edits(text, edits))
                    }
                    (None, None) => Ok(text.to_string()),
                    (None, Some(val)) => {
                        insert_object_property(text, node, properties, key, val, options)
                    }
                }
            } else {
                match (existing_idx, value) {
                    (Some(idx), _) => modify_node(
                        text,
                        &properties[idx].value,
                        tail,
                        value,
                        options,
                        insert_array,
                    ),
                    (None, None) => Ok(text.to_string()),
                    (None, Some(val)) => {
                        let nested = build_nested_value(tail, val);
                        insert_object_property(text, node, properties, key, &nested, options)
                    }
                }
            }
        }
        (JsoncKind::Array { elements }, JsonPathSegment::Index(idx)) => {
            if tail.is_empty() {
                match value {
                    Some(val) if !insert_array && *idx < elements.len() => {
                        let elem = &elements[*idx];
                        let elem_indent = line_indent_at(text, elem.value.start);
                        let formatted = format_json_value(val, options, &elem_indent);
                        Ok(apply_text_edits(
                            text,
                            vec![(elem.value.start, elem.value.end, formatted)],
                        ))
                    }
                    Some(val) => {
                        insert_array_element(text, node, elements, *idx, val, options)
                    }
                    None => {
                        if *idx >= elements.len() {
                            return Ok(text.to_string());
                        }
                        let elem = &elements[*idx];
                        let prev_comma = idx.checked_sub(1).and_then(|pi| elements[pi].comma_pos);
                        let is_last = *idx + 1 == elements.len();
                        let edits = remove_item_span(
                            text,
                            elem.value.start,
                            elem.value.end,
                            elem.comma_pos,
                            prev_comma,
                            is_last,
                        );
                        Ok(apply_text_edits(text, edits))
                    }
                }
            } else if *idx < elements.len() {
                modify_node(
                    text,
                    &elements[*idx].value,
                    tail,
                    value,
                    options,
                    insert_array,
                )
            } else {
                Err(format!("Array index {idx} out of bounds"))
            }
        }
        (JsoncKind::Object { .. }, JsonPathSegment::Index(_)) => {
            Err("Cannot index into a JSON object with an array index".to_string())
        }
        (JsoncKind::Array { .. }, JsonPathSegment::Key(_)) => {
            Err("Cannot access a property key on a JSON array".to_string())
        }
        (JsoncKind::Primitive, _) => {
            Err("Cannot traverse into a primitive JSON value".to_string())
        }
    }
}

fn insert_object_property(
    text: &str,
    obj_node: &JsoncNode,
    properties: &[JsoncProperty],
    key: &str,
    val: &Value,
    options: &FormattingOptions,
) -> Result<String, String> {
    let close_brace = obj_node.end - 1;
    let obj_indent = line_indent_at(text, obj_node.start);
    let prop_indent = properties
        .last()
        .map(|p| line_indent_at(text, p.key_start))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("{obj_indent}{}", options.indent_unit()));
    let key_json = serde_json::to_string(key).map_err(|e| e.to_string())?;
    let val_json = format_json_value(val, options, &prop_indent);

    if let Some(last) = properties.last() {
        let has_trailing_comma = last.comma_pos.is_some();
        let anchor_end = last.comma_pos.map_or(last.value.end, |cp| cp + 1);
        let line_end = end_of_line_before_eol(text, anchor_end).min(close_brace);
        let suffix = if has_trailing_comma { "," } else { "" };
        let snippet = if line_end == close_brace {
            // Single-line object like `{"a": 1}`
            format!(" {key_json}: {val_json}{suffix}")
        } else {
            format!("{}{prop_indent}{key_json}: {val_json}{suffix}", options.eol)
        };
        let edits = if !has_trailing_comma && line_end == last.value.end {
            vec![(line_end, line_end, format!(",{snippet}"))]
        } else if !has_trailing_comma {
            vec![
                (last.value.end, last.value.end, ",".to_string()),
                (line_end, line_end, snippet),
            ]
        } else {
            vec![(line_end, line_end, snippet)]
        };
        Ok(apply_text_edits(text, edits))
    } else {
        // Empty object `{}` or `{ /* comment */ }`
        let inner = &text[obj_node.start + 1..close_brace];
        let is_multiline = inner.contains('\n') || inner.contains('\r');
        let insertion = if is_multiline {
            // Preserve comments inside empty multiline object
            let insert_pos = is_only_ws_before_on_line(text, close_brace).unwrap_or(close_brace);
            let mut prefix = String::new();
            if insert_pos == close_brace && !inner.ends_with('\n') && !inner.ends_with('\r') {
                prefix.push_str(&options.eol);
            }
            let snippet = format!(
                "{prefix}{prop_indent}{key_json}: {val_json}{}{obj_indent}",
                options.eol
            );
            return Ok(apply_text_edits(text, vec![(insert_pos, close_brace, snippet)]));
        } else if inner.trim().is_empty() {
            format!(
                "{}{prop_indent}{key_json}: {val_json}{}{obj_indent}",
                options.eol, options.eol
            )
        } else {
            // Inline comment inside `{ /* comment */ }`
            format!(
                "{}{prop_indent}{key_json}: {val_json}{}{obj_indent}",
                options.eol, options.eol
            )
        };
        let replace_start = if inner.trim().is_empty() {
            obj_node.start + 1
        } else {
            close_brace
        };
        Ok(apply_text_edits(
            text,
            vec![(replace_start, close_brace, insertion)],
        ))
    }
}

fn insert_array_element(
    text: &str,
    arr_node: &JsoncNode,
    elements: &[JsoncElement],
    index: usize,
    val: &Value,
    options: &FormattingOptions,
) -> Result<String, String> {
    let close_bracket = arr_node.end - 1;
    let arr_indent = line_indent_at(text, arr_node.start);
    let elem_indent = elements
        .last()
        .map(|e| line_indent_at(text, e.value.start))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("{arr_indent}{}", options.indent_unit()));
    let val_json = format_json_value(val, options, &elem_indent);

    if elements.is_empty() {
        let inner = &text[arr_node.start + 1..close_bracket];
        let is_multiline = inner.contains('\n') || inner.contains('\r');
        if is_multiline {
            let insert_pos = is_only_ws_before_on_line(text, close_bracket).unwrap_or(close_bracket);
            let mut prefix = String::new();
            if insert_pos == close_bracket && !inner.ends_with('\n') && !inner.ends_with('\r') {
                prefix.push_str(&options.eol);
            }
            let snippet = format!("{prefix}{elem_indent}{val_json}{}{arr_indent}", options.eol);
            return Ok(apply_text_edits(
                text,
                vec![(insert_pos, close_bracket, snippet)],
            ));
        }
        let replace_start = if inner.trim().is_empty() {
            arr_node.start + 1
        } else {
            close_bracket
        };
        let snippet = format!(
            "{}{elem_indent}{val_json}{}{arr_indent}",
            options.eol, options.eol
        );
        return Ok(apply_text_edits(
            text,
            vec![(replace_start, close_bracket, snippet)],
        ));
    }

    if index < elements.len() {
        let target = &elements[index];
        let target_indent = line_indent_at(text, target.value.start);
        let formatted = format_json_value(val, options, &target_indent);
        let snippet = format!("{formatted},{}{target_indent}", options.eol);
        return Ok(apply_text_edits(
            text,
            vec![(target.value.start, target.value.start, snippet)],
        ));
    }

    // Append after the last element
    let last = elements.last().unwrap();
    let has_trailing_comma = last.comma_pos.is_some();
    let anchor_end = last.comma_pos.map_or(last.value.end, |cp| cp + 1);
    let line_end = end_of_line_before_eol(text, anchor_end).min(close_bracket);
    let suffix = if has_trailing_comma { "," } else { "" };
    let snippet = if line_end == close_bracket {
        format!(" {val_json}{suffix}")
    } else {
        format!("{}{elem_indent}{val_json}{suffix}", options.eol)
    };
    let edits = if !has_trailing_comma && line_end == last.value.end {
        vec![(line_end, line_end, format!(",{snippet}"))]
    } else if !has_trailing_comma {
        vec![
            (last.value.end, last.value.end, ",".to_string()),
            (line_end, line_end, snippet),
        ]
    } else {
        vec![(line_end, line_end, snippet)]
    };
    Ok(apply_text_edits(text, edits))
}

fn find_existing_property_path(node: &JsoncNode, parts: &[&str]) -> Option<Vec<JsonPathSegment>> {
    let JsoncKind::Object { properties } = &node.kind else {
        return None;
    };
    if parts.is_empty() {
        return None;
    }
    // Longest dotted prefix first (prefers flat dotted key `"editor.fontSize"` over nested)
    for i in (1..=parts.len()).rev() {
        let candidate = if i == 1 {
            parts[0].to_string()
        } else {
            parts[..i].join(".")
        };
        if let Some(prop) = properties.iter().find(|p| p.key == candidate) {
            if i == parts.len() {
                return Some(vec![JsonPathSegment::Key(candidate)]);
            }
            if let Some(mut rest) = find_existing_property_path(&prop.value, &parts[i..]) {
                let mut out = Vec::with_capacity(rest.len() + 1);
                out.push(JsonPathSegment::Key(candidate));
                out.append(&mut rest);
                return Some(out);
            }
        }
    }
    None
}

/// VS Code `settings.json` helper: detects formatting from `text`, updates/deletes an existing
/// flat dotted key OR existing nested key path in place, or inserts as a flat top-level key
/// (e.g. `"editor.fontSize"`). Deleting a missing key or empty file returns `Ok(text.to_string())`.
pub fn set_jsonc_property(
    text: &str,
    dotted_or_flat_key: &str,
    value: Option<&Value>,
) -> Result<String, String> {
    let options = FormattingOptions::detect(text);
    let mut parser = Parser::new(text);
    let root_opt = parser.parse_root()?;

    let Some(root) = root_opt else {
        return match value {
            Some(v) => modify_jsonc(
                text,
                &[JsonPathSegment::Key(dotted_or_flat_key.to_string())],
                Some(v),
                &options,
            ),
            None => Ok(text.to_string()),
        };
    };

    if !matches!(root.kind, JsoncKind::Object { .. }) {
        return Err("Settings root must be a JSON object".to_string());
    }

    let parts: Vec<&str> = dotted_or_flat_key.split('.').collect();
    if let Some(existing_path) = find_existing_property_path(&root, &parts) {
        return modify_jsonc(text, &existing_path, value, &options);
    }

    match value {
        Some(v) => modify_jsonc(
            text,
            &[JsonPathSegment::Key(dotted_or_flat_key.to_string())],
            Some(v),
            &options,
        ),
        None => Ok(text.to_string()),
    }
}

/// Comment-preserving update for VS Code's `keybindings.json` array.
/// When `chord` is empty, removes all entries targeting `command`.
/// When `chord` is non-empty, updates the first matching entry's `"key"` in place
/// (removing duplicates) or appends a new `{ "key": chord, "command": command }` entry.
pub fn update_keybindings_jsonc(
    text: &str,
    command: &str,
    chord: &str,
) -> Result<String, String> {
    let options = FormattingOptions::detect(text);
    let mut parser = Parser::new(text);
    let root_opt = parser.parse_root()?;

    let Some(root) = root_opt else {
        if chord.is_empty() {
            return Ok(if text.trim().is_empty() {
                "[]\n".to_string()
            } else {
                text.to_string()
            });
        }
        let entry = json!({ "key": chord, "command": command });
        let mut out = insert_jsonc_array_element(text, &[], 0, &entry, &options)?;
        if !out.ends_with('\n') && !out.ends_with('\r') {
            out.push_str(&options.eol);
        }
        return Ok(out);
    };

    let JsoncKind::Array { elements } = &root.kind else {
        return Err("keybindings.json root must be a JSON array".to_string());
    };

    let mut matching_indices = Vec::new();
    for (idx, elem) in elements.iter().enumerate() {
        let raw_slice = &text[elem.value.start..elem.value.end];
        let cleaned = super::strip_json_comments(raw_slice);
        if let Ok(val) = serde_json::from_str::<Value>(&cleaned) {
            if val.get("command").and_then(Value::as_str) == Some(command) {
                matching_indices.push(idx);
            }
        }
    }

    let mut current = text.to_string();
    if chord.is_empty() {
        for idx in matching_indices.into_iter().rev() {
            current = modify_jsonc(&current, &[JsonPathSegment::Index(idx)], None, &options)?;
        }
    } else if let Some(&first_idx) = matching_indices.first() {
        // Delete duplicate entries after the first in reverse order
        for idx in matching_indices.into_iter().skip(1).rev() {
            current = modify_jsonc(&current, &[JsonPathSegment::Index(idx)], None, &options)?;
        }
        // Update the first matching entry's `"key"` property in place to preserve any comments inside it
        current = modify_jsonc(
            &current,
            &[
                JsonPathSegment::Index(first_idx),
                JsonPathSegment::Key("key".to_string()),
            ],
            Some(&json!(chord)),
            &options,
        )?;
    } else {
        let entry = json!({ "key": chord, "command": command });
        current = insert_jsonc_array_element(&current, &[], usize::MAX, &entry, &options)?;
    }

    if !current.is_empty() && !current.ends_with('\n') && !current.ends_with('\r') {
        current.push_str(&options.eol);
    }
    Ok(current)
}

/// Atomically write UTF-8 text to `path`, creating parent directories as needed.
pub(crate) fn atomic_write_text(path: &Path, content: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|err| {
                format!(
                    "Failed to create directory '{}': {}",
                    parent.display(),
                    err
                )
            })?;
        }
    }

    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("config.json");
    let temp_path = path.with_file_name(format!(
        ".{}.tmp-{}",
        file_name,
        uuid::Uuid::new_v4()
    ));

    if let Err(err) = std::fs::write(&temp_path, content.as_bytes()) {
        let _ = std::fs::remove_file(&temp_path);
        return Err(format!(
            "Failed to write temporary file '{}': {}",
            temp_path.display(),
            err
        ));
    }

    if let Err(err) = std::fs::rename(&temp_path, path) {
        let _ = std::fs::remove_file(&temp_path);
        return Err(format!(
            "Failed to commit file '{}': {}",
            path.display(),
            err
        ));
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn test_set_jsonc_property_preserves_comments_and_formatting() {
        let src = "{\n  // Header comment\n  \"editor.fontSize\": 14, // inline note\n  /* block\n     comment */\n  \"workbench.colorTheme\": \"Default Dark Modern\"\n}\n";
        let updated = set_jsonc_property(src, "editor.fontSize", Some(&json!(18))).unwrap();
        assert!(updated.contains("// Header comment"));
        assert!(updated.contains("// inline note"));
        assert!(updated.contains("/* block\n     comment */"));
        assert!(updated.contains("\"editor.fontSize\": 18,"));

        // Add new property while preserving all comments and 2-space indent
        let added = set_jsonc_property(&updated, "editor.tabSize", Some(&json!(2))).unwrap();
        assert!(added.contains("// Header comment"));
        assert!(added.contains("// inline note"));
        assert!(added.contains("/* block\n     comment */"));
        assert!(added.contains("  \"editor.tabSize\": 2"));
        let parsed: Value = serde_json::from_str(&super::super::strip_json_comments(&added)).unwrap();
        assert_eq!(parsed["editor.fontSize"], json!(18));
        assert_eq!(parsed["editor.tabSize"], json!(2));

        // Delete existing property while preserving comments
        let deleted = set_jsonc_property(&added, "editor.fontSize", None).unwrap();
        assert!(deleted.contains("// Header comment"));
        assert!(deleted.contains("/* block\n     comment */"));
        let parsed2: Value = serde_json::from_str(&super::super::strip_json_comments(&deleted)).unwrap();
        assert!(parsed2.get("editor.fontSize").is_none());
        assert_eq!(parsed2["editor.tabSize"], json!(2));
    }

    #[test]
    fn test_set_jsonc_property_updates_nested_and_handles_crlf_and_strings_with_slashes() {
        let src = "{\r\n  // URL comment\r\n  \"update.feedUrl\": \"https://example.com/a/*b*/\",\r\n  \"editor\": {\r\n    \"tabSize\": 4\r\n  }\r\n}\r\n";
        let updated = set_jsonc_property(src, "editor.tabSize", Some(&json!(2))).unwrap();
        assert!(updated.contains("\r\n"));
        assert!(updated.contains("// URL comment"));
        assert!(updated.contains("\"https://example.com/a/*b*/\""));
        let parsed: Value = serde_json::from_str(&super::super::strip_json_comments(&updated)).unwrap();
        assert_eq!(parsed["editor"]["tabSize"], json!(2));
    }

    #[test]
    fn test_update_keybindings_jsonc_preserves_comments() {
        let src = "[\n  // User shortcuts\n  {\n    \"key\": \"ctrl+alt+1\", // keep me\n    \"command\": \"editor.action.deleteLines\"\n  }\n]\n";
        // Update existing command in place
        let updated = update_keybindings_jsonc(src, "editor.action.deleteLines", "ctrl+k ctrl+d").unwrap();
        assert!(updated.contains("// User shortcuts"));
        assert!(updated.contains("// keep me"));
        assert!(updated.contains("\"ctrl+k ctrl+d\""));

        // Append a new command
        let appended = update_keybindings_jsonc(&updated, "workbench.action.zoomReset", "ctrl+numpad0").unwrap();
        assert!(appended.contains("// User shortcuts"));
        assert!(appended.contains("// keep me"));
        let parsed: Vec<Value> =
            serde_json::from_str(&super::super::strip_json_comments(&appended)).unwrap();
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[1]["key"], json!("ctrl+numpad0"));

        // Remove the first command
        let removed = update_keybindings_jsonc(&appended, "editor.action.deleteLines", "").unwrap();
        assert!(removed.contains("// User shortcuts"));
        let parsed2: Vec<Value> =
            serde_json::from_str(&super::super::strip_json_comments(&removed)).unwrap();
        assert_eq!(parsed2.len(), 1);
        assert_eq!(parsed2[0]["command"], json!("workbench.action.zoomReset"));
    }

    #[test]
    fn test_strip_jsonc_comments_utf8_invalid_escape_does_not_panic() {
        let src = "{\"a\": \"\\é\", \"path\": \"C:\\Üser\\🚀\"} // hi\n";
        let stripped = strip_jsonc_comments(src);
        assert!(stripped.contains("\\é"));
        assert!(stripped.contains("C:\\Üser\\🚀"));
        assert!(!stripped.contains("// hi"));
    }
}
