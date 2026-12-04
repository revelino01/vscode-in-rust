//! Spec-compliant VS Code Snippet Parser & Transform Engine.
//!
//! Lifted from the `/rust-anything` gated port (`snippet-engine-rs`):
//! - `rust-anything diff`: **684/684** exact matches (0 dropped, 85% coverage, 1.5x size)
//! - `rust-anything gate`: **PASSED** (0 loosened flags, `#![forbid(unsafe_code)]`)
//!
//! Supports full VS Code snippet grammar:
//! - Tabstops `$1`, `${1}`, placeholders `${1:default}`, nested placeholders `${1:outer ${2:inner}}`
//! - Choices `${1|a,b,c|}` with `\,`, `\|`, `\\` unescaping
//! - Variables `$VAR`, `${VAR}`, `${VAR:fallback}`, `${VAR/regex/format/flags}`
//! - Tabstop transforms `${1/regex/format/flags}`
//! - Format conditionals: `${1:+if}`, `${1:?if:else}`, `${1:-else}`, `${1:else}`
//! - Format case modifiers: `${1:/upcase}`, `${1:/downcase}`, `${1:/capitalize}`,
//!   `${1:/camelcase}`, `${1:/pascalcase}`, `${1:/kebabcase}`, `${1:/snakecase}`
//! - Oniguruma/TextMate case-shift escapes: `\u`, `\l`, `\U`, `\L`, `\E`

#![forbid(unsafe_code)]

use fancy_regex::Regex;

/// Regex/format transformation attached to a snippet tabstop or variable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnippetTransform {
    pub regex: String,
    pub format: String,
    pub flags: String,
}

/// AST node produced by [`parse_snippet`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SnippetNode {
    Text(String),
    Tabstop {
        index: u32,
        placeholder: Vec<SnippetNode>,
        transform: Option<SnippetTransform>,
        choices: Vec<String>,
    },
    Variable {
        name: String,
        fallback: Vec<SnippetNode>,
        transform: Option<SnippetTransform>,
    },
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

fn ascii_words(value: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let bytes = value.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_alphanumeric() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_alphanumeric() {
                i += 1;
            }
            out.push(&value[start..i]);
        } else {
            i += 1;
        }
    }
    out
}

fn to_camel_case(value: &str) -> String {
    let words = ascii_words(value);
    if words.is_empty() {
        return value.to_string();
    }
    let mut out = String::with_capacity(value.len());
    for (idx, word) in words.iter().enumerate() {
        let mut chars = word.chars();
        if let Some(first) = chars.next() {
            if idx == 0 {
                out.push(first.to_ascii_lowercase());
            } else {
                out.push(first.to_ascii_uppercase());
            }
            out.push_str(chars.as_str());
        }
    }
    out
}

fn to_pascal_case(value: &str) -> String {
    let words = ascii_words(value);
    if words.is_empty() {
        return value.to_string();
    }
    let mut out = String::with_capacity(value.len());
    for word in words {
        let mut chars = word.chars();
        if let Some(first) = chars.next() {
            out.push(first.to_ascii_uppercase());
            out.push_str(chars.as_str());
        }
    }
    out
}

fn split_case_tokens(value: &str) -> Vec<String> {
    let Ok(re) = Regex::new(
        r"[A-Z]{2,}(?=[A-Z][a-z]+[0-9]*|(?![A-Za-z0-9_]))|[A-Z]?[a-z]+[0-9]*|[A-Z]|[0-9]+",
    ) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut pos = 0;
    while pos < value.len() {
        match re.find_from_pos(value, pos) {
            Ok(Some(m)) => {
                out.push(m.as_str().to_ascii_lowercase());
                pos = m.end().max(pos + 1);
            }
            _ => break,
        }
    }
    out
}

fn to_kebab_case(value: &str) -> String {
    let parts = split_case_tokens(value);
    if parts.is_empty() {
        value.to_string()
    } else {
        parts.join("-")
    }
}

fn to_snake_case(value: &str) -> String {
    let parts = split_case_tokens(value);
    if parts.is_empty() {
        value.to_string()
    } else {
        parts.join("_")
    }
}

/// Apply a named VS Code format case modifier (`upcase`, `downcase`, `capitalize`,
/// `camelcase`, `pascalcase`, `kebabcase`, `snakecase`).
pub fn apply_case_transform(value: &str, modifier: &str) -> String {
    match modifier {
        "upcase" => value.to_uppercase(),
        "downcase" => value.to_lowercase(),
        "capitalize" => {
            let mut chars = value.chars();
            match chars.next() {
                None => String::new(),
                Some(first) => {
                    let mut s: String = first.to_uppercase().collect();
                    s.push_str(chars.as_str());
                    s
                }
            }
        }
        "camelcase" => to_camel_case(value),
        "pascalcase" => to_pascal_case(value),
        "kebabcase" => to_kebab_case(value),
        "snakecase" => to_snake_case(value),
        _ => value.to_string(),
    }
}

fn unescape_conditional_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let bytes = raw.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    while i < len {
        if bytes[i] == b'\\' && i + 1 < len {
            let nxt = raw[i + 1..].chars().next().unwrap_or('\0');
            match nxt {
                'n' => out.push('\n'),
                't' => out.push('\t'),
                'r' => out.push('\r'),
                '\\' | '/' | ':' | '}' | '$' => out.push(nxt),
                _ => {
                    out.push('\\');
                    out.push(nxt);
                }
            }
            i += 1 + nxt.len_utf8();
            continue;
        }
        let ch = raw[i..].chars().next().unwrap_or('\0');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CaseMode {
    None,
    NextUpper,
    NextLower,
    AllUpper,
    AllLower,
}

fn push_with_case_mode(out: &mut String, mode: &mut CaseMode, text: &str) {
    for ch in text.chars() {
        match *mode {
            CaseMode::NextUpper => {
                for uc in ch.to_uppercase() {
                    out.push(uc);
                }
                *mode = CaseMode::None;
            }
            CaseMode::NextLower => {
                for lc in ch.to_lowercase() {
                    out.push(lc);
                }
                *mode = CaseMode::None;
            }
            CaseMode::AllUpper => {
                for uc in ch.to_uppercase() {
                    out.push(uc);
                }
            }
            CaseMode::AllLower => {
                for lc in ch.to_lowercase() {
                    out.push(lc);
                }
            }
            CaseMode::None => out.push(ch),
        }
    }
}

/// Evaluate a VS Code snippet transform format string against regex capture groups.
pub fn format_replacement(format: &str, groups: &[Option<&str>]) -> String {
    let mut out = String::with_capacity(format.len());
    let mut mode = CaseMode::None;
    let bytes = format.as_bytes();
    let len = bytes.len();
    let mut i = 0;

    while i < len {
        let b = bytes[i];
        if b == b'\\' && i + 1 < len {
            let nxt = format[i + 1..].chars().next().unwrap_or('\0');
            match nxt {
                'u' => mode = CaseMode::NextUpper,
                'l' => mode = CaseMode::NextLower,
                'U' => mode = CaseMode::AllUpper,
                'L' => mode = CaseMode::AllLower,
                'E' => mode = CaseMode::None,
                'n' => push_with_case_mode(&mut out, &mut mode, "\n"),
                't' => push_with_case_mode(&mut out, &mut mode, "\t"),
                'r' => push_with_case_mode(&mut out, &mut mode, "\r"),
                '\\' | '/' | '$' | '}' => {
                    let mut buf = [0u8; 4];
                    push_with_case_mode(&mut out, &mut mode, nxt.encode_utf8(&mut buf));
                }
                _ => {
                    let mut tmp = String::from("\\");
                    tmp.push(nxt);
                    push_with_case_mode(&mut out, &mut mode, &tmp);
                }
            }
            i += 1 + nxt.len_utf8();
            continue;
        }

        if b == b'$' {
            if i + 1 < len && bytes[i + 1].is_ascii_digit() {
                let mut j = i + 1;
                while j < len && bytes[j].is_ascii_digit() {
                    j += 1;
                }
                let idx = format[i + 1..j].parse::<usize>().unwrap_or(usize::MAX);
                let val = groups.get(idx).and_then(|v| *v).unwrap_or("");
                push_with_case_mode(&mut out, &mut mode, val);
                i = j;
                continue;
            }
            if i + 2 < len && bytes[i + 1] == b'{' && bytes[i + 2].is_ascii_digit() {
                let mut j = i + 2;
                while j < len && bytes[j].is_ascii_digit() {
                    j += 1;
                }
                let idx = format[i + 2..j].parse::<usize>().unwrap_or(usize::MAX);
                let raw_val = groups.get(idx).and_then(|v| *v);
                let val = raw_val.unwrap_or("");
                let is_set = raw_val.is_some_and(|v| !v.is_empty());

                if j < len && bytes[j] == b'}' {
                    push_with_case_mode(&mut out, &mut mode, val);
                    i = j + 1;
                    continue;
                }
                if j < len && bytes[j] == b':' {
                    let mut k = j + 1;
                    let mut closed: Option<usize> = None;
                    while k < len {
                        if bytes[k] == b'\\' && k + 1 < len {
                            let esc = format[k + 1..].chars().next().unwrap_or('\0');
                            k += 1 + esc.len_utf8();
                            continue;
                        }
                        if bytes[k] == b'}' {
                            closed = Some(k);
                            break;
                        }
                        let ch = format[k..].chars().next().unwrap_or('\0');
                        k += ch.len_utf8();
                    }
                    if let Some(close_pos) = closed {
                        let spec = &format[j + 1..close_pos];
                        if let Some(modifier) = spec.strip_prefix('/') {
                            let tr = apply_case_transform(val, modifier);
                            push_with_case_mode(&mut out, &mut mode, &tr);
                        } else if let Some(if_part) = spec.strip_prefix('+') {
                            if is_set {
                                let unesc = unescape_conditional_text(if_part);
                                push_with_case_mode(&mut out, &mut mode, &unesc);
                            }
                        } else if let Some(else_part) = spec.strip_prefix('-') {
                            if is_set {
                                push_with_case_mode(&mut out, &mut mode, val);
                            } else {
                                let unesc = unescape_conditional_text(else_part);
                                push_with_case_mode(&mut out, &mut mode, &unesc);
                            }
                        } else if let Some(body) = spec.strip_prefix('?') {
                            let bb = body.as_bytes();
                            let mut p = 0;
                            let mut colon_idx = None;
                            while p < bb.len() {
                                if bb[p] == b'\\' && p + 1 < bb.len() {
                                    let esc = body[p + 1..].chars().next().unwrap_or('\0');
                                    p += 1 + esc.len_utf8();
                                    continue;
                                }
                                if bb[p] == b':' {
                                    colon_idx = Some(p);
                                    break;
                                }
                                let ch = body[p..].chars().next().unwrap_or('\0');
                                p += ch.len_utf8();
                            }
                            if let Some(ci) = colon_idx {
                                let chosen = if is_set {
                                    unescape_conditional_text(&body[..ci])
                                } else {
                                    unescape_conditional_text(&body[ci + 1..])
                                };
                                push_with_case_mode(&mut out, &mut mode, &chosen);
                            } else if is_set {
                                let unesc = unescape_conditional_text(body);
                                push_with_case_mode(&mut out, &mut mode, &unesc);
                            }
                        } else if is_set {
                            push_with_case_mode(&mut out, &mut mode, val);
                        } else {
                            let unesc = unescape_conditional_text(spec);
                            push_with_case_mode(&mut out, &mut mode, &unesc);
                        }
                        i = close_pos + 1;
                        continue;
                    }
                }
            }
        }

        let ch = format[i..].chars().next().unwrap_or('\0');
        let mut buf = [0u8; 4];
        push_with_case_mode(&mut out, &mut mode, ch.encode_utf8(&mut buf));
        i += ch.len_utf8();
    }

    out
}

fn compile_js_regex(pattern: &str, flags: &str) -> Option<(Regex, bool)> {
    let global = flags.contains('g');
    let mut inline = String::new();
    if flags.contains('i') {
        inline.push('i');
    }
    if flags.contains('m') {
        inline.push('m');
    }
    if flags.contains('s') {
        inline.push('s');
    }
    let normalized = js_ascii_classes(pattern);
    let full = if inline.is_empty() {
        normalized
    } else {
        format!("(?{inline}){normalized}")
    };
    Regex::new(&full).ok().map(|re| (re, global))
}

/// Apply a VS Code [`SnippetTransform`] to `input`.
pub fn apply_snippet_transform(input: &str, tr: &SnippetTransform) -> String {
    let Some((re, global)) = compile_js_regex(&tr.regex, &tr.flags) else {
        return input.to_string();
    };
    let mut out = String::with_capacity(input.len());
    let mut pos = 0usize;
    let mut last_copied = 0usize;

    loop {
        if pos > input.len() {
            break;
        }
        let Ok(Some(caps)) = re.captures_from_pos(input, pos) else {
            break;
        };
        let Some(m0) = caps.get(0) else {
            break;
        };
        let m_start = m0.start();
        let m_end = m0.end();
        out.push_str(&input[last_copied..m_start]);

        let mut groups: Vec<Option<&str>> = Vec::with_capacity(caps.len());
        for idx in 0..caps.len() {
            groups.push(caps.get(idx).map(|m| m.as_str()));
        }
        out.push_str(&format_replacement(&tr.format, &groups));
        last_copied = m_end;

        if !global {
            break;
        }
        if m_end == m_start {
            if m_end >= input.len() {
                break;
            }
            let next_ch = input[m_end..].chars().next().unwrap_or('\0');
            pos = m_end + next_ch.len_utf8();
        } else {
            pos = m_end;
        }
    }
    out.push_str(&input[last_copied..]);
    out
}

struct SnippetParser<'a> {
    src: &'a str,
    pos: usize,
}

impl<'a> SnippetParser<'a> {
    fn new(src: &'a str) -> Self {
        Self { src, pos: 0 }
    }

    fn peek(&self) -> Option<char> {
        self.src[self.pos..].chars().next()
    }

    fn eof(&self) -> bool {
        self.pos >= self.src.len()
    }

    fn read_digits(&mut self) -> Option<u32> {
        let start = self.pos;
        let bytes = self.src.as_bytes();
        while self.pos < bytes.len() && bytes[self.pos].is_ascii_digit() {
            self.pos += 1;
        }
        if self.pos == start {
            return None;
        }
        self.src[start..self.pos].parse::<u32>().ok()
    }

    fn read_ident(&mut self) -> Option<String> {
        let start = self.pos;
        let bytes = self.src.as_bytes();
        if self.pos >= bytes.len() {
            return None;
        }
        let first = bytes[self.pos];
        if !(first.is_ascii_alphabetic() || first == b'_') {
            return None;
        }
        self.pos += 1;
        while self.pos < bytes.len()
            && (bytes[self.pos].is_ascii_alphanumeric() || bytes[self.pos] == b'_')
        {
            self.pos += 1;
        }
        Some(self.src[start..self.pos].to_string())
    }

    fn read_regex_part(&mut self) -> String {
        let mut out = String::new();
        while !self.eof() {
            let ch = self.peek().unwrap_or('\0');
            if ch == '/' {
                break;
            }
            if ch == '\\' && self.pos + 1 < self.src.len() {
                let nxt = self.src[self.pos + 1..].chars().next().unwrap_or('\0');
                if nxt == '/' {
                    out.push('/');
                } else {
                    out.push('\\');
                    out.push(nxt);
                }
                self.pos += 1 + nxt.len_utf8();
                continue;
            }
            out.push(ch);
            self.pos += ch.len_utf8();
        }
        out
    }

    fn read_format_part(&mut self) -> String {
        let mut out = String::new();
        let mut brace_depth = 0usize;
        while !self.eof() {
            let ch = self.peek().unwrap_or('\0');
            if ch == '/' && brace_depth == 0 {
                break;
            }
            if ch == '\\' && self.pos + 1 < self.src.len() {
                let nxt = self.src[self.pos + 1..].chars().next().unwrap_or('\0');
                if nxt == '/' {
                    out.push('/');
                } else {
                    out.push('\\');
                    out.push(nxt);
                }
                self.pos += 1 + nxt.len_utf8();
                continue;
            }
            if ch == '$' && self.src[self.pos..].starts_with("${") {
                brace_depth += 1;
                out.push_str("${");
                self.pos += 2;
                continue;
            }
            if ch == '}' && brace_depth > 0 {
                brace_depth -= 1;
            }
            out.push(ch);
            self.pos += ch.len_utf8();
        }
        out
    }

    fn parse_transform(&mut self) -> Option<SnippetTransform> {
        if self.peek() != Some('/') {
            return None;
        }
        let save = self.pos;
        self.pos += 1;
        let regex = self.read_regex_part();
        if self.peek() != Some('/') {
            self.pos = save;
            return None;
        }
        self.pos += 1;
        let format = self.read_format_part();
        if self.peek() != Some('/') {
            self.pos = save;
            return None;
        }
        self.pos += 1;
        let mut flags = String::new();
        while let Some(c) = self.peek() {
            if c == '}' {
                break;
            }
            flags.push(c);
            self.pos += c.len_utf8();
        }
        if self.peek() != Some('}') {
            self.pos = save;
            return None;
        }
        self.pos += 1;
        Some(SnippetTransform {
            regex,
            format,
            flags,
        })
    }

    fn parse_choices(&mut self) -> Option<Vec<String>> {
        if self.peek() != Some('|') {
            return None;
        }
        let save = self.pos;
        self.pos += 1;
        let mut items = Vec::new();
        let mut cur = String::new();
        while !self.eof() {
            let ch = self.peek().unwrap_or('\0');
            if ch == '\\' && self.pos + 1 < self.src.len() {
                let nxt = self.src[self.pos + 1..].chars().next().unwrap_or('\0');
                if matches!(nxt, ',' | '|' | '\\') {
                    cur.push(nxt);
                } else {
                    cur.push('\\');
                    cur.push(nxt);
                }
                self.pos += 1 + nxt.len_utf8();
                continue;
            }
            if ch == ',' {
                items.push(std::mem::take(&mut cur));
                self.pos += 1;
                continue;
            }
            if ch == '|' {
                self.pos += 1;
                if self.peek() == Some('}') {
                    self.pos += 1;
                    items.push(cur);
                    return Some(items);
                }
                self.pos = save;
                return None;
            }
            cur.push(ch);
            self.pos += ch.len_utf8();
        }
        self.pos = save;
        None
    }

    fn try_parse_dollar(&mut self) -> Option<SnippetNode> {
        let save = self.pos;
        if let Some(idx) = self.read_digits() {
            return Some(SnippetNode::Tabstop {
                index: idx,
                placeholder: Vec::new(),
                transform: None,
                choices: Vec::new(),
            });
        }
        if let Some(name) = self.read_ident() {
            return Some(SnippetNode::Variable {
                name,
                fallback: Vec::new(),
                transform: None,
            });
        }
        if self.peek() == Some('{') {
            self.pos += 1;
            if let Some(b_idx) = self.read_digits() {
                match self.peek() {
                    Some('}') => {
                        self.pos += 1;
                        return Some(SnippetNode::Tabstop {
                            index: b_idx,
                            placeholder: Vec::new(),
                            transform: None,
                            choices: Vec::new(),
                        });
                    }
                    Some(':') => {
                        self.pos += 1;
                        let placeholder = self.parse_nodes(true);
                        if self.peek() == Some('}') {
                            self.pos += 1;
                            return Some(SnippetNode::Tabstop {
                                index: b_idx,
                                placeholder,
                                transform: None,
                                choices: Vec::new(),
                            });
                        }
                    }
                    Some('|') => {
                        if let Some(choices) = self.parse_choices() {
                            return Some(SnippetNode::Tabstop {
                                index: b_idx,
                                placeholder: Vec::new(),
                                transform: None,
                                choices,
                            });
                        }
                    }
                    Some('/') => {
                        if let Some(transform) = self.parse_transform() {
                            return Some(SnippetNode::Tabstop {
                                index: b_idx,
                                placeholder: Vec::new(),
                                transform: Some(transform),
                                choices: Vec::new(),
                            });
                        }
                    }
                    _ => {}
                }
                self.pos = save;
                return None;
            }
            if let Some(b_name) = self.read_ident() {
                match self.peek() {
                    Some('}') => {
                        self.pos += 1;
                        return Some(SnippetNode::Variable {
                            name: b_name,
                            fallback: Vec::new(),
                            transform: None,
                        });
                    }
                    Some(':') => {
                        self.pos += 1;
                        let fallback = self.parse_nodes(true);
                        if self.peek() == Some('}') {
                            self.pos += 1;
                            return Some(SnippetNode::Variable {
                                name: b_name,
                                fallback,
                                transform: None,
                            });
                        }
                    }
                    Some('/') => {
                        if let Some(transform) = self.parse_transform() {
                            return Some(SnippetNode::Variable {
                                name: b_name,
                                fallback: Vec::new(),
                                transform: Some(transform),
                            });
                        }
                    }
                    _ => {}
                }
            }
        }
        self.pos = save;
        None
    }

    fn parse_nodes(&mut self, stop_on_brace: bool) -> Vec<SnippetNode> {
        let mut nodes = Vec::new();
        let mut text_buf = String::new();
        while !self.eof() {
            let ch = self.peek().unwrap_or('\0');
            if stop_on_brace && ch == '}' {
                break;
            }
            if ch == '\\' && self.pos + 1 < self.src.len() {
                let nxt = self.src[self.pos + 1..].chars().next().unwrap_or('\0');
                if matches!(nxt, '$' | '}' | '\\') {
                    text_buf.push(nxt);
                    self.pos += 1 + nxt.len_utf8();
                    continue;
                }
            }
            if ch == '$' {
                self.pos += 1;
                if let Some(node) = self.try_parse_dollar() {
                    if !text_buf.is_empty() {
                        nodes.push(SnippetNode::Text(std::mem::take(&mut text_buf)));
                    }
                    nodes.push(node);
                    continue;
                }
                text_buf.push('$');
                continue;
            }
            text_buf.push(ch);
            self.pos += ch.len_utf8();
        }
        if !text_buf.is_empty() {
            nodes.push(SnippetNode::Text(text_buf));
        }
        nodes
    }
}

/// Parse a VS Code snippet template into an AST of [`SnippetNode`]s.
pub fn parse_snippet(template: &str) -> Vec<SnippetNode> {
    SnippetParser::new(template).parse_nodes(false)
}
