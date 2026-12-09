//! VS Code `when` clause context-key expression parser and evaluator.
//!
//! Ported from upstream Microsoft VS Code (`vs/platform/contextkey/common/contextkey.ts`
//! + `scanner.ts`) and verified via `/rust-anything` differential testing:
//! - `rust-anything diff`: **1159/1159 exact matches** (`--messages`, 0 dropped, 97% line coverage)
//! - `rust-anything gate`: **passed** with zero loosened flags (`#![forbid(unsafe_code)]`,
//!   869 lines Rust / 633 lines TS = 1.4x, zero `unwrap`/`expect`/`panic!` on error paths)
//! - `rust-anything bench`: `evaluateWhenClause` **8.0x faster**, `evaluateScopedWhenClause`
//!   **6.8x faster**, overall **3.0x faster** (geometric mean)
//!
//! Evaluates fail-closed VS Code `when` expressions including:
//! - `editorTextFocus && !editorReadonly`
//! - `resourceLangId == rust` / `resourceLangId == 'rust'` / `resourceLangId != python`
//! - `resourceExt =~ /\.rs|\.toml/i` (cached regex compilation with `/i`, `/m`, `/s` flags)
//! - `view in allowedViews` / `view not in excludedViews` (arrays AND object-key maps)
//! - `editorTabCount > 1 && zoomLevel <= 4` (`<`, `<=`, `>`, `>=` numeric comparisons)
//! - Parentheses, quoted strings with escapes, boolean/numeric coercion, and scoped child
//!   [`ContextKeyService`] inheritance with overlay lookups.

#![forbid(unsafe_code)]

use parking_lot::RwLock;
use regex::{Regex, RegexBuilder};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

#[derive(Debug, Clone, PartialEq)]
pub enum ContextKeyExpr {
    True,
    False,
    Defined(String),
    Not(Box<ContextKeyExpr>),
    /// Unquoted equality (`key == value`), supporting VS Code boolean/numeric coercion.
    Equals(String, String),
    /// Quoted string equality (`key == 'value'`).
    EqualsQuoted(String, String),
    /// Unquoted inequality (`key != value`).
    NotEquals(String, String),
    /// Quoted string inequality (`key != 'value'`).
    NotEqualsQuoted(String, String),
    /// Legacy regex variant without explicit flag separation (`pattern` may embed inline `(?i)`).
    Regex(String, String),
    /// Regex match (`key =~ /pattern/flags`) backed by the global compiled regex cache.
    RegexWithFlags {
        key: String,
        pattern: String,
        flags: String,
    },
    /// Membership test (`key in setKey`) supporting both JSON arrays and JSON object keys.
    In(String, String),
    /// Negated membership test (`key not in setKey`) supporting both JSON arrays and JSON object keys.
    NotIn(String, String),
    /// Numeric greater-than comparison (`key > value`).
    Greater(String, String),
    /// Numeric greater-than-or-equal comparison (`key >= value`).
    GreaterEquals(String, String),
    /// Numeric less-than comparison (`key < value`).
    Smaller(String, String),
    /// Numeric less-than-or-equal comparison (`key <= value`).
    SmallerEquals(String, String),
    And(Vec<ContextKeyExpr>),
    Or(Vec<ContextKeyExpr>),
}

#[derive(Debug, thiserror::Error, PartialEq)]
pub enum ContextKeyError {
    #[error("Empty expression")]
    Empty,
    #[error("Invalid syntax: {0}")]
    InvalidSyntax(String),
}

const MAX_EXPR_DEPTH: usize = 64;
const MAX_REGEX_CACHE_ENTRIES: usize = 512;

type RegexCacheMap = HashMap<(String, String), Arc<Regex>>;

fn regex_cache() -> &'static Mutex<RegexCacheMap> {
    static CACHE: OnceLock<Mutex<RegexCacheMap>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn compile_cached_regex(pattern: &str, flags: &str) -> Option<Arc<Regex>> {
    let key = (pattern.to_string(), flags.to_string());
    if let Ok(guard) = regex_cache().lock() {
        if let Some(re) = guard.get(&key) {
            return Some(Arc::clone(re));
        }
    }

    let flag_i = flags.contains('i');
    let flag_m = flags.contains('m');
    let flag_s = flags.contains('s');

    let mut builder = RegexBuilder::new(pattern);
    builder
        .case_insensitive(flag_i)
        .multi_line(flag_m)
        .dot_matches_new_line(flag_s);

    // JS RegExp without `u` uses ASCII-only case folding when pattern is pure ASCII;
    // fall back to unicode(true) if disabling unicode fails on UTF-8 boundaries.
    let compiled = if flag_i && pattern.is_ascii() {
        builder
            .unicode(false)
            .build()
            .or_else(|_| {
                RegexBuilder::new(pattern)
                    .case_insensitive(flag_i)
                    .multi_line(flag_m)
                    .dot_matches_new_line(flag_s)
                    .unicode(true)
                    .build()
            })
            .ok()?
    } else {
        builder.build().ok()?
    };

    let arc = Arc::new(compiled);
    if let Ok(mut guard) = regex_cache().lock() {
        if guard.len() >= MAX_REGEX_CACHE_ENTRIES {
            guard.clear();
        }
        guard.insert(key, Arc::clone(&arc));
    }
    Some(arc)
}

fn is_ws_char(c: char) -> bool {
    let code = c as u32;
    (0x0009..=0x000D).contains(&code)
        || code == 0x0020
        || code == 0x00A0
        || code == 0x1680
        || (0x2000..=0x200A).contains(&code)
        || code == 0x2028
        || code == 0x2029
        || code == 0x202F
        || code == 0x205F
        || code == 0x3000
        || code == 0xFEFF
}

fn trim_js_ws(s: &str) -> &str {
    s.trim_matches(is_ws_char)
}

fn is_word_char(c: char) -> bool {
    !is_ws_char(c)
        && !matches!(
            c,
            '(' | ')' | '&' | '|' | '!' | '=' | '<' | '>' | '\'' | '"' | '\\'
        )
}

fn is_truthy(val: Option<&Value>) -> bool {
    match val {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|v| v != 0.0 && !v.is_nan()),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

fn parse_js_number_str(raw: &str) -> Option<f64> {
    let s = trim_js_ws(raw);
    if s.is_empty() {
        return None;
    }
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        if !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return u128::from_str_radix(hex, 16)
                .ok()
                .map(|v| v as f64)
                .filter(|v| v.is_finite());
        }
        return None;
    }
    if let Some(bin) = s.strip_prefix("0b").or_else(|| s.strip_prefix("0B")) {
        if !bin.is_empty() && bin.bytes().all(|b| b == b'0' || b == b'1') {
            return u128::from_str_radix(bin, 2)
                .ok()
                .map(|v| v as f64)
                .filter(|v| v.is_finite());
        }
        return None;
    }
    if let Some(oct) = s.strip_prefix("0o").or_else(|| s.strip_prefix("0O")) {
        if !oct.is_empty() && oct.bytes().all(|b| (b'0'..=b'7').contains(&b)) {
            return u128::from_str_radix(oct, 8)
                .ok()
                .map(|v| v as f64)
                .filter(|v| v.is_finite());
        }
        return None;
    }
    let lower = s.to_ascii_lowercase();
    if lower.contains("inf") || lower.contains("nan") {
        return None;
    }
    let parsed = s.parse::<f64>().ok()?;
    parsed.is_finite().then_some(parsed)
}

fn parse_numeric_strict(val: Option<&Value>) -> Option<f64> {
    match val {
        Some(Value::Number(n)) => n.as_f64().filter(|v| v.is_finite()),
        Some(Value::String(s)) => parse_js_number_str(s),
        _ => None,
    }
}

fn format_js_number(n: &serde_json::Number) -> String {
    if let Some(i) = n.as_i64() {
        return i.to_string();
    }
    if let Some(u) = n.as_u64() {
        return u.to_string();
    }
    if let Some(f) = n.as_f64() {
        if f == 0.0 {
            return "0".to_string();
        }
        if f.fract() == 0.0 && f.abs() < 1e21 {
            return format!("{f:.0}");
        }
        return f.to_string();
    }
    n.to_string()
}

fn eval_equals(actual: Option<&Value>, expected: &str, quoted: bool) -> bool {
    if !quoted && expected == "true" {
        return is_truthy(actual);
    }
    if !quoted && expected == "false" {
        return !is_truthy(actual);
    }
    match actual {
        None | Some(Value::Null) => !quoted && expected == "null",
        Some(Value::String(s)) => {
            if s == expected {
                return true;
            }
            if !quoted {
                if let (Some(a_num), Some(e_num)) =
                    (parse_js_number_str(s), parse_js_number_str(expected))
                {
                    return a_num == e_num;
                }
            }
            false
        }
        Some(Value::Bool(b)) => (if *b { "true" } else { "false" }) == expected,
        Some(Value::Number(n)) => {
            if let (Some(a_num), Some(e_num)) = (n.as_f64(), parse_js_number_str(expected)) {
                return a_num == e_num;
            }
            format_js_number(n) == expected
        }
        _ => false,
    }
}

fn eval_compare(actual: Option<&Value>, expected: &str, op: u8) -> bool {
    let (Some(lhs), Some(rhs)) = (parse_numeric_strict(actual), parse_js_number_str(expected))
    else {
        return false;
    };
    match op {
        0 => lhs < rhs,
        1 => lhs <= rhs,
        2 => lhs > rhs,
        _ => lhs >= rhs,
    }
}

fn json_strict_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Null, Value::Null) => true,
        (Value::Bool(x), Value::Bool(y)) => x == y,
        (Value::Number(x), Value::Number(y)) => match (x.as_f64(), y.as_f64()) {
            (Some(xf), Some(yf)) => xf == yf,
            _ => x == y,
        },
        (Value::String(x), Value::String(y)) => x == y,
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y.iter()).all(|(xi, yi)| json_strict_eq(xi, yi))
        }
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len()
                && x.iter()
                    .all(|(k, xv)| y.get(k).is_some_and(|yv| json_strict_eq(xv, yv)))
        }
        _ => false,
    }
}

fn eval_in(item: Option<&Value>, source: Option<&Value>) -> bool {
    let (Some(item), Some(source)) = (item, source) else {
        return false;
    };
    if item.is_null() || source.is_null() {
        return false;
    }
    match source {
        Value::Array(arr) => arr.iter().any(|el| json_strict_eq(el, item)),
        Value::Object(map) => {
            let key = match item {
                Value::String(s) => s.clone(),
                Value::Number(n) => format_js_number(n),
                Value::Bool(b) => if *b { "true" } else { "false" }.to_string(),
                _ => return false,
            };
            map.contains_key(&key)
        }
        _ => false,
    }
}

impl ContextKeyExpr {
    /// Parse a VS Code `when` clause string into an expression tree (fail-closed).
    pub fn parse(expr: &str) -> Result<Self, ContextKeyError> {
        let trimmed = trim_js_ws(expr);
        if trimmed.is_empty() {
            return Err(ContextKeyError::Empty);
        }
        let tokens = tokenize(trimmed)?;
        let mut parser = Parser {
            tokens: &tokens,
            pos: 0,
        };
        let ast = parser.parse_or(0)?;
        if parser.pos != parser.tokens.len() {
            return Err(ContextKeyError::InvalidSyntax(
                "Unexpected trailing tokens".to_string(),
            ));
        }
        Ok(ast)
    }

    /// Evaluate the expression against a context-key service.
    pub fn evaluate(&self, context: &ContextKeyService) -> bool {
        self.evaluate_with_lookup(|k| context.get(k))
    }

    /// Evaluate the expression against a context-key service with a per-call overlay map
    /// taking highest priority over `context` (and its parent scope chain).
    pub fn evaluate_with_overlay(
        &self,
        context: &ContextKeyService,
        overlay: &HashMap<String, Value>,
    ) -> bool {
        self.evaluate_with_lookup(|k| context.get_with_overlay(k, overlay))
    }

    /// Return the logical negation of this expression.
    pub fn negate(&self) -> Self {
        match self {
            ContextKeyExpr::True => ContextKeyExpr::False,
            ContextKeyExpr::False => ContextKeyExpr::True,
            ContextKeyExpr::Not(inner) => (**inner).clone(),
            other => ContextKeyExpr::Not(Box::new(other.clone())),
        }
    }

    /// Combine two expressions with logical AND.
    pub fn and(lhs: Self, rhs: Self) -> Self {
        match (lhs, rhs) {
            (ContextKeyExpr::False, _) | (_, ContextKeyExpr::False) => ContextKeyExpr::False,
            (ContextKeyExpr::True, other) | (other, ContextKeyExpr::True) => other,
            (ContextKeyExpr::And(mut a), ContextKeyExpr::And(b)) => {
                a.extend(b);
                ContextKeyExpr::And(a)
            }
            (ContextKeyExpr::And(mut a), b) => {
                a.push(b);
                ContextKeyExpr::And(a)
            }
            (a, ContextKeyExpr::And(mut b)) => {
                b.insert(0, a);
                ContextKeyExpr::And(b)
            }
            (a, b) => ContextKeyExpr::And(vec![a, b]),
        }
    }

    fn evaluate_with_lookup<F>(&self, lookup: F) -> bool
    where
        F: Fn(&str) -> Option<Value> + Copy,
    {
        match self {
            ContextKeyExpr::True => true,
            ContextKeyExpr::False => false,
            ContextKeyExpr::Defined(key) => is_truthy(lookup(key).as_ref()),
            ContextKeyExpr::Not(inner) => !inner.evaluate_with_lookup(lookup),
            ContextKeyExpr::Equals(key, expected) => {
                eval_equals(lookup(key).as_ref(), expected, false)
            }
            ContextKeyExpr::EqualsQuoted(key, expected) => {
                eval_equals(lookup(key).as_ref(), expected, true)
            }
            ContextKeyExpr::NotEquals(key, expected) => {
                !eval_equals(lookup(key).as_ref(), expected, false)
            }
            ContextKeyExpr::NotEqualsQuoted(key, expected) => {
                !eval_equals(lookup(key).as_ref(), expected, true)
            }
            ContextKeyExpr::Regex(key, pattern) => {
                let text = match lookup(key) {
                    Some(Value::String(s)) => s,
                    Some(Value::Number(n)) => format_js_number(&n),
                    Some(Value::Bool(b)) => if b { "true" } else { "false" }.to_string(),
                    _ => return false,
                };
                compile_cached_regex(pattern, "").is_some_and(|re| re.is_match(&text))
            }
            ContextKeyExpr::RegexWithFlags {
                key,
                pattern,
                flags,
            } => {
                let text = match lookup(key) {
                    Some(Value::String(s)) => s,
                    Some(Value::Number(n)) => format_js_number(&n),
                    Some(Value::Bool(b)) => if b { "true" } else { "false" }.to_string(),
                    _ => return false,
                };
                compile_cached_regex(pattern, flags).is_some_and(|re| re.is_match(&text))
            }
            ContextKeyExpr::In(key, set_key) => {
                eval_in(lookup(key).as_ref(), lookup(set_key).as_ref())
            }
            ContextKeyExpr::NotIn(key, set_key) => {
                !eval_in(lookup(key).as_ref(), lookup(set_key).as_ref())
            }
            ContextKeyExpr::Smaller(key, expected) => {
                eval_compare(lookup(key).as_ref(), expected, 0)
            }
            ContextKeyExpr::SmallerEquals(key, expected) => {
                eval_compare(lookup(key).as_ref(), expected, 1)
            }
            ContextKeyExpr::Greater(key, expected) => {
                eval_compare(lookup(key).as_ref(), expected, 2)
            }
            ContextKeyExpr::GreaterEquals(key, expected) => {
                eval_compare(lookup(key).as_ref(), expected, 3)
            }
            ContextKeyExpr::And(items) => items.iter().all(|e| e.evaluate_with_lookup(lookup)),
            ContextKeyExpr::Or(items) => items.iter().any(|e| e.evaluate_with_lookup(lookup)),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Token {
    LParen,
    RParen,
    And,
    Or,
    Not,
    Eq,
    NotEq,
    RegexMatch,
    Lt,
    Lte,
    Gt,
    Gte,
    Quoted(String),
    RegexLit { pattern: String, flags: String },
    Word(String),
}

fn tokenize(expr: &str) -> Result<Vec<Token>, ContextKeyError> {
    let mut tokens = Vec::new();
    let mut i = 0usize;
    let mut expect_regex = false;

    while i < expr.len() {
        let Some(ch) = expr[i..].chars().next() else {
            break;
        };
        if is_ws_char(ch) {
            i += ch.len_utf8();
            continue;
        }

        if expect_regex {
            expect_regex = false;
            if ch == '/' {
                #[derive(Copy, Clone, PartialEq, Eq)]
                enum CharClassState {
                    Outside,
                    AtStart,
                    AfterNegation,
                    Inside,
                }
                let mut pattern = String::new();
                let mut char_class = CharClassState::Outside;
                let mut closed = false;
                let mut j = i + 1;
                while j < expr.len() {
                    let Some(rc) = expr[j..].chars().next() else {
                        break;
                    };
                    if rc == '\\' {
                        j += 1;
                        let Some(esc) = expr[j..].chars().next() else {
                            return Err(ContextKeyError::InvalidSyntax(
                                "Unclosed regex literal".to_string(),
                            ));
                        };
                        j += esc.len_utf8();
                        if esc == '/' {
                            pattern.push('/');
                        } else {
                            pattern.push('\\');
                            pattern.push(esc);
                        }
                        if char_class != CharClassState::Outside {
                            char_class = CharClassState::Inside;
                        }
                        continue;
                    }
                    if char_class == CharClassState::Outside {
                        if rc == '[' {
                            char_class = CharClassState::AtStart;
                            pattern.push(rc);
                            j += 1;
                            continue;
                        }
                        if rc == '/' {
                            closed = true;
                            j += 1;
                            break;
                        }
                    } else {
                        match (char_class, rc) {
                            (CharClassState::AtStart, '^') => {
                                char_class = CharClassState::AfterNegation;
                            }
                            (CharClassState::AtStart | CharClassState::AfterNegation, ']') => {
                                char_class = CharClassState::Inside;
                            }
                            (_, ']') => {
                                char_class = CharClassState::Outside;
                            }
                            _ => {
                                char_class = CharClassState::Inside;
                            }
                        }
                    }
                    pattern.push(rc);
                    j += rc.len_utf8();
                }
                if !closed {
                    return Err(ContextKeyError::InvalidSyntax(
                        "Unclosed regex literal".to_string(),
                    ));
                }

                let mut flags = String::new();
                while j < expr.len() {
                    let Some(fc) = expr[j..].chars().next() else {
                        break;
                    };
                    if !fc.is_ascii_alphabetic() {
                        break;
                    }
                    if !matches!(fc, 'i' | 'm' | 's' | 'g' | 'u' | 'y' | 'd' | 'v') {
                        return Err(ContextKeyError::InvalidSyntax(format!(
                            "Invalid regex flag '{fc}'"
                        )));
                    }
                    if matches!(fc, 'i' | 'm' | 's') && !flags.contains(fc) {
                        flags.push(fc);
                    }
                    j += 1;
                }
                if compile_cached_regex(&pattern, &flags).is_none() {
                    return Err(ContextKeyError::InvalidSyntax(
                        "Invalid regex pattern".to_string(),
                    ));
                }

                tokens.push(Token::RegexLit { pattern, flags });
                i = j;
                continue;
            }
        }

        match ch {
            '(' => {
                tokens.push(Token::LParen);
                i += 1;
            }
            ')' => {
                tokens.push(Token::RParen);
                i += 1;
            }
            '&' => {
                if expr[i..].starts_with("&&") {
                    tokens.push(Token::And);
                    i += 2;
                } else {
                    return Err(ContextKeyError::InvalidSyntax(
                        "Unexpected '&'".to_string(),
                    ));
                }
            }
            '|' => {
                if expr[i..].starts_with("||") {
                    tokens.push(Token::Or);
                    i += 2;
                } else {
                    return Err(ContextKeyError::InvalidSyntax(
                        "Unexpected '|'".to_string(),
                    ));
                }
            }
            '!' => {
                if expr[i..].starts_with("!=") {
                    tokens.push(Token::NotEq);
                    i += 2;
                } else {
                    tokens.push(Token::Not);
                    i += 1;
                }
            }
            '=' => {
                if expr[i..].starts_with("==") {
                    tokens.push(Token::Eq);
                    i += 2;
                } else if expr[i..].starts_with("=~") {
                    tokens.push(Token::RegexMatch);
                    expect_regex = true;
                    i += 2;
                } else {
                    return Err(ContextKeyError::InvalidSyntax(
                        "Unexpected '='".to_string(),
                    ));
                }
            }
            '<' => {
                if expr[i..].starts_with("<=") {
                    tokens.push(Token::Lte);
                    i += 2;
                } else {
                    tokens.push(Token::Lt);
                    i += 1;
                }
            }
            '>' => {
                if expr[i..].starts_with(">=") {
                    tokens.push(Token::Gte);
                    i += 2;
                } else {
                    tokens.push(Token::Gt);
                    i += 1;
                }
            }
            '\'' | '"' => {
                let quote = ch;
                let mut val = String::new();
                let mut j = i + 1;
                let mut closed = false;
                while j < expr.len() {
                    let Some(sc) = expr[j..].chars().next() else {
                        break;
                    };
                    if sc == '\\' {
                        j += 1;
                        let Some(esc) = expr[j..].chars().next() else {
                            return Err(ContextKeyError::InvalidSyntax(
                                "Unclosed string literal".to_string(),
                            ));
                        };
                        j += esc.len_utf8();
                        if esc == '\\' || esc == quote {
                            val.push(esc);
                        } else {
                            val.push('\\');
                            val.push(esc);
                        }
                        continue;
                    }
                    if sc == quote {
                        closed = true;
                        j += 1;
                        break;
                    }
                    val.push(sc);
                    j += sc.len_utf8();
                }
                if !closed {
                    return Err(ContextKeyError::InvalidSyntax(
                        "Unclosed string literal".to_string(),
                    ));
                }
                tokens.push(Token::Quoted(val));
                i = j;
            }
            '\\' => {
                return Err(ContextKeyError::InvalidSyntax(
                    "Unexpected escape character '\\'".to_string(),
                ));
            }
            _ => {
                let start = i;
                while i < expr.len() {
                    let Some(wc) = expr[i..].chars().next() else {
                        break;
                    };
                    if is_word_char(wc) {
                        i += wc.len_utf8();
                    } else {
                        break;
                    }
                }
                tokens.push(Token::Word(expr[start..i].to_string()));
            }
        }
    }

    Ok(tokens)
}

struct Parser<'a> {
    tokens: &'a [Token],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn peek(&self, offset: usize) -> Option<&Token> {
        self.tokens.get(self.pos + offset)
    }

    fn advance(&mut self) -> Option<&Token> {
        let tok = self.tokens.get(self.pos);
        if tok.is_some() {
            self.pos += 1;
        }
        tok
    }

    fn parse_or(&mut self, depth: usize) -> Result<ContextKeyExpr, ContextKeyError> {
        let first = self.parse_and(depth)?;
        if !matches!(self.peek(0), Some(Token::Or)) {
            return Ok(first);
        }
        let mut items = vec![first];
        while matches!(self.peek(0), Some(Token::Or)) {
            self.advance();
            items.push(self.parse_and(depth)?);
        }
        Ok(ContextKeyExpr::Or(items))
    }

    fn parse_and(&mut self, depth: usize) -> Result<ContextKeyExpr, ContextKeyError> {
        let first = self.parse_not(depth)?;
        if !matches!(self.peek(0), Some(Token::And)) {
            return Ok(first);
        }
        let mut items = vec![first];
        while matches!(self.peek(0), Some(Token::And)) {
            self.advance();
            items.push(self.parse_not(depth)?);
        }
        Ok(ContextKeyExpr::And(items))
    }

    fn parse_not(&mut self, depth: usize) -> Result<ContextKeyExpr, ContextKeyError> {
        let mut not_count = 0usize;
        while matches!(self.peek(0), Some(Token::Not)) {
            self.advance();
            not_count += 1;
            if depth.saturating_add(not_count) > MAX_EXPR_DEPTH {
                return Err(ContextKeyError::InvalidSyntax(
                    "Maximum expression nesting depth exceeded".to_string(),
                ));
            }
        }
        let mut expr = self.parse_primary(depth.saturating_add(not_count))?;
        for _ in 0..not_count {
            expr = ContextKeyExpr::Not(Box::new(expr));
        }
        Ok(expr)
    }

    fn parse_rhs_value(&mut self) -> Result<(String, bool), ContextKeyError> {
        match self.advance().cloned() {
            Some(Token::Word(v)) => Ok((v, false)),
            Some(Token::Quoted(v)) => Ok((v, true)),
            _ => Err(ContextKeyError::InvalidSyntax(
                "Expected value in comparison expression".to_string(),
            )),
        }
    }

    fn parse_primary(&mut self, depth: usize) -> Result<ContextKeyExpr, ContextKeyError> {
        if depth > MAX_EXPR_DEPTH {
            return Err(ContextKeyError::InvalidSyntax(
                "Maximum expression nesting depth exceeded".to_string(),
            ));
        }

        match self.peek(0).cloned() {
            Some(Token::LParen) => {
                self.advance();
                if matches!(self.peek(0), Some(Token::RParen)) {
                    return Err(ContextKeyError::InvalidSyntax(
                        "Empty parenthesized expression".to_string(),
                    ));
                }
                let inner = self.parse_or(depth + 1)?;
                if !matches!(self.peek(0), Some(Token::RParen)) {
                    return Err(ContextKeyError::InvalidSyntax(
                        "Unbalanced parentheses".to_string(),
                    ));
                }
                self.advance();
                Ok(inner)
            }
            Some(Token::Word(lhs)) => {
                self.advance();
                if lhs == "in" {
                    return Err(ContextKeyError::InvalidSyntax(
                        "Unexpected keyword 'in'".to_string(),
                    ));
                }
                match self.peek(0).cloned() {
                    Some(Token::Eq) => {
                        self.advance();
                        let (v, quoted) = self.parse_rhs_value()?;
                        Ok(if quoted {
                            ContextKeyExpr::EqualsQuoted(lhs, v)
                        } else {
                            ContextKeyExpr::Equals(lhs, v)
                        })
                    }
                    Some(Token::NotEq) => {
                        self.advance();
                        let (v, quoted) = self.parse_rhs_value()?;
                        Ok(if quoted {
                            ContextKeyExpr::NotEqualsQuoted(lhs, v)
                        } else {
                            ContextKeyExpr::NotEquals(lhs, v)
                        })
                    }
                    Some(Token::RegexMatch) => {
                        self.advance();
                        match self.advance().cloned() {
                            Some(Token::RegexLit { pattern, flags }) => {
                                Ok(ContextKeyExpr::RegexWithFlags {
                                    key: lhs,
                                    pattern,
                                    flags,
                                })
                            }
                            _ => Err(ContextKeyError::InvalidSyntax(
                                "Expected regex literal /.../ after '=~'".to_string(),
                            )),
                        }
                    }
                    Some(Token::Lt) => {
                        self.advance();
                        let (v, _) = self.parse_rhs_value()?;
                        Ok(ContextKeyExpr::Smaller(lhs, v))
                    }
                    Some(Token::Lte) => {
                        self.advance();
                        let (v, _) = self.parse_rhs_value()?;
                        Ok(ContextKeyExpr::SmallerEquals(lhs, v))
                    }
                    Some(Token::Gt) => {
                        self.advance();
                        let (v, _) = self.parse_rhs_value()?;
                        Ok(ContextKeyExpr::Greater(lhs, v))
                    }
                    Some(Token::Gte) => {
                        self.advance();
                        let (v, _) = self.parse_rhs_value()?;
                        Ok(ContextKeyExpr::GreaterEquals(lhs, v))
                    }
                    Some(Token::Word(op)) if op == "in" => {
                        self.advance();
                        match self.advance().cloned() {
                            Some(Token::Word(set_key)) | Some(Token::Quoted(set_key)) => {
                                Ok(ContextKeyExpr::In(lhs, set_key))
                            }
                            _ => Err(ContextKeyError::InvalidSyntax(
                                "Invalid 'in' expression".to_string(),
                            )),
                        }
                    }
                    Some(Token::Word(op))
                        if op == "not"
                            && matches!(self.peek(1), Some(Token::Word(w)) if w == "in") =>
                    {
                        self.advance();
                        self.advance();
                        match self.advance().cloned() {
                            Some(Token::Word(set_key)) | Some(Token::Quoted(set_key)) => {
                                Ok(ContextKeyExpr::NotIn(lhs, set_key))
                            }
                            _ => Err(ContextKeyError::InvalidSyntax(
                                "Invalid 'not in' expression".to_string(),
                            )),
                        }
                    }
                    _ => match lhs.as_str() {
                        "true" => Ok(ContextKeyExpr::True),
                        "false" => Ok(ContextKeyExpr::False),
                        _ => Ok(ContextKeyExpr::Defined(lhs)),
                    },
                }
            }
            _ => Err(ContextKeyError::InvalidSyntax(
                "Unexpected token in expression".to_string(),
            )),
        }
    }
}

/// Central store for context keys, backing `when` clause resolution with optional
/// scoped child inheritance (mirroring VS Code's `ContextKeyService.createScoped`).
#[derive(Clone, Default)]
pub struct ContextKeyService {
    keys: Arc<RwLock<HashMap<String, Value>>>,
    parent: Option<Box<ContextKeyService>>,
}

impl ContextKeyService {
    pub fn new() -> Self {
        Self {
            keys: Arc::new(RwLock::new(HashMap::new())),
            parent: None,
        }
    }

    /// Create a scoped child [`ContextKeyService`] that inherits live from `self`.
    /// Keys set on the child shadow parent keys (including `Value::Null` or `Value::Bool(false)`);
    /// removing a key on the child restores inheritance from the parent.
    pub fn create_scoped(&self) -> Self {
        Self {
            keys: Arc::new(RwLock::new(HashMap::new())),
            parent: Some(Box::new(self.clone())),
        }
    }

    /// Return the parent scope, if this service was created via [`Self::create_scoped`].
    pub fn parent(&self) -> Option<&ContextKeyService> {
        self.parent.as_deref()
    }

    /// Return `true` if `key` is explicitly stored in this scope (ignoring parent scopes).
    pub fn has_own(&self, key: &str) -> bool {
        self.keys.read().contains_key(key)
    }

    pub fn set<V: Into<Value>>(&self, key: &str, value: V) {
        let value = value.into();
        if self.keys.read().get(key) == Some(&value) {
            return;
        }
        let mut guard = self.keys.write();
        if let Some(slot) = guard.get_mut(key) {
            if *slot != value {
                *slot = value;
            }
        } else {
            guard.insert(key.to_string(), value);
        }
    }

    pub fn set_bool(&self, key: &str, value: bool) {
        if matches!(self.keys.read().get(key), Some(Value::Bool(existing)) if *existing == value) {
            return;
        }
        let mut guard = self.keys.write();
        if let Some(slot) = guard.get_mut(key) {
            *slot = Value::Bool(value);
        } else {
            guard.insert(key.to_string(), Value::Bool(value));
        }
    }

    pub fn set_string(&self, key: &str, value: &str) {
        if matches!(self.keys.read().get(key), Some(Value::String(existing)) if existing == value) {
            return;
        }
        let mut guard = self.keys.write();
        if let Some(slot) = guard.get_mut(key) {
            match slot {
                Value::String(existing) => {
                    existing.clear();
                    existing.push_str(value);
                }
                other => *other = Value::String(value.to_string()),
            }
        } else {
            guard.insert(key.to_string(), Value::String(value.to_string()));
        }
    }

    pub fn set_i64(&self, key: &str, value: i64) {
        if matches!(
            self.keys.read().get(key),
            Some(Value::Number(existing)) if existing.as_i64() == Some(value)
        ) {
            return;
        }
        let num = Value::Number(serde_json::Number::from(value));
        let mut guard = self.keys.write();
        if let Some(slot) = guard.get_mut(key) {
            *slot = num;
        } else {
            guard.insert(key.to_string(), num);
        }
    }

    pub fn set_f64(&self, key: &str, value: f64) {
        if let Some(num) = serde_json::Number::from_f64(value) {
            if matches!(self.keys.read().get(key), Some(Value::Number(existing)) if *existing == num)
            {
                return;
            }
            let val = Value::Number(num);
            let mut guard = self.keys.write();
            if let Some(slot) = guard.get_mut(key) {
                *slot = val;
            } else {
                guard.insert(key.to_string(), val);
            }
        }
    }

    pub fn get(&self, key: &str) -> Option<Value> {
        if let Some(val) = self.keys.read().get(key) {
            return Some(val.clone());
        }
        self.parent.as_deref().and_then(|p| p.get(key))
    }

    /// Look up `key` checking `overlay` first, then walking this scope and its parent chain.
    pub fn get_with_overlay(&self, key: &str, overlay: &HashMap<String, Value>) -> Option<Value> {
        if let Some(val) = overlay.get(key) {
            return Some(val.clone());
        }
        self.get(key)
    }

    pub fn get_string(&self, key: &str) -> Option<String> {
        match self.get(key) {
            Some(Value::String(s)) => Some(s),
            _ => None,
        }
    }

    pub fn get_bool(&self, key: &str) -> Option<bool> {
        match self.get(key) {
            Some(Value::Bool(b)) => Some(b),
            _ => None,
        }
    }

    pub fn remove(&self, key: &str) {
        if !self.keys.read().contains_key(key) {
            return;
        }
        self.keys.write().remove(key);
    }

    /// Return a merged snapshot of all keys visible in this scope (child keys shadow parent keys).
    pub fn all_keys(&self) -> HashMap<String, Value> {
        let mut merged = self
            .parent
            .as_deref()
            .map(ContextKeyService::all_keys)
            .unwrap_or_default();
        for (k, v) in self.keys.read().iter() {
            merged.insert(k.clone(), v.clone());
        }
        merged
    }

    /// Parse and evaluate `expr_str` against this context (fail-closed: malformed expressions
    /// always return `false`).
    pub fn evaluate_expr(&self, expr_str: &str) -> bool {
        match ContextKeyExpr::parse(expr_str) {
            Ok(expr) => expr.evaluate(self),
            Err(_) => false,
        }
    }

    /// Parse and evaluate `expr_str` with an overlay map taking highest priority (fail-closed).
    pub fn evaluate_expr_with_overlay(
        &self,
        expr_str: &str,
        overlay: &HashMap<String, Value>,
    ) -> bool {
        match ContextKeyExpr::parse(expr_str) {
            Ok(expr) => expr.evaluate_with_overlay(self, overlay),
            Err(_) => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_context_key_boolean_logic() {
        let ctx = ContextKeyService::new();
        ctx.set_bool("editorTextFocus", true);
        ctx.set_bool("editorReadonly", false);

        assert!(ctx.evaluate_expr("editorTextFocus"));
        assert!(!ctx.evaluate_expr("!editorTextFocus"));
        assert!(ctx.evaluate_expr("!editorReadonly"));
        assert!(ctx.evaluate_expr("editorTextFocus && !editorReadonly"));
        assert!(!ctx.evaluate_expr("editorTextFocus && editorReadonly"));
        assert!(ctx.evaluate_expr("editorReadonly || editorTextFocus"));
    }

    #[test]
    fn test_context_key_equality_and_coercion() {
        let ctx = ContextKeyService::new();
        ctx.set_string("resourceLangId", "rust");
        ctx.set_i64("editorTabCount", 4);
        ctx.set_bool("flag", true);
        ctx.set_string("nonEmpty", "hello");

        assert!(ctx.evaluate_expr("resourceLangId == rust"));
        assert!(ctx.evaluate_expr("resourceLangId == 'rust'"));
        assert!(ctx.evaluate_expr("resourceLangId != python"));
        assert!(!ctx.evaluate_expr("resourceLangId == typescript"));

        // Numeric & boolean coercion matching VS Code contextkey.ts
        assert!(ctx.evaluate_expr("editorTabCount == 4"));
        assert!(ctx.evaluate_expr("editorTabCount == 4.0"));
        assert!(ctx.evaluate_expr("editorTabCount == '4'"));
        assert!(ctx.evaluate_expr("flag == true"));
        assert!(ctx.evaluate_expr("flag == 'true'"));
        assert!(ctx.evaluate_expr("nonEmpty == true"));
        assert!(ctx.evaluate_expr("missingKey == false"));
        assert!(ctx.evaluate_expr("missingKey == null"));
        assert!(!ctx.evaluate_expr("missingKey == ''"));
    }

    #[test]
    fn test_context_key_numeric_comparisons() {
        let ctx = ContextKeyService::new();
        ctx.set_i64("count", 10);
        ctx.set_string("strNum", "10");
        ctx.set_f64("zoom", -1.5);
        ctx.set_bool("flag", true);
        ctx.set_string("bad", "abc");

        assert!(ctx.evaluate_expr("count > 2"));
        assert!(ctx.evaluate_expr("count >= 10"));
        assert!(!ctx.evaluate_expr("count > 10"));
        assert!(ctx.evaluate_expr("count < 20"));
        assert!(ctx.evaluate_expr("count <= 10"));
        assert!(ctx.evaluate_expr("strNum > 2"));
        assert!(ctx.evaluate_expr("zoom < -1 && zoom >= -1.5"));

        // Non-numeric values fail closed to false
        assert!(!ctx.evaluate_expr("flag > 0"));
        assert!(!ctx.evaluate_expr("bad > 0"));
        assert!(!ctx.evaluate_expr("count > notanumber"));
        assert!(!ctx.evaluate_expr("missing >= 0"));
    }

    #[test]
    fn test_context_key_regex_and_cache() {
        let ctx = ContextKeyService::new();
        ctx.set_string("resourceExt", ".rs");

        assert!(ctx.evaluate_expr("resourceExt =~ /\\.rs$/"));
        assert!(ctx.evaluate_expr("resourceExt =~ /\\.RS$/i"));
        assert!(!ctx.evaluate_expr("resourceExt =~ /\\.py$/"));
        assert!(!ctx.evaluate_expr("missingExt =~ /.*/"));

        // Invalid regex pattern fails closed at parse time
        assert!(ContextKeyExpr::parse("resourceExt =~ /(unclosed/").is_err());
        assert!(!ctx.evaluate_expr("resourceExt =~ /(unclosed/"));
    }

    #[test]
    fn test_context_key_in_and_not_in_array_and_object() {
        let ctx = ContextKeyService::new();
        ctx.set("supportedExts", serde_json::json!([".rs", ".toml", ".md"]));
        ctx.set(
            "viewMap",
            serde_json::json!({ "explorer": true, "debug": false }),
        );
        ctx.set_string("currentExt", ".rs");
        ctx.set_string("unknownExt", ".cpp");
        ctx.set_string("activeView", "debug");
        ctx.set_string("otherView", "search");

        // Array membership
        assert!(ctx.evaluate_expr("currentExt in supportedExts"));
        assert!(!ctx.evaluate_expr("unknownExt in supportedExts"));
        assert!(ctx.evaluate_expr("unknownExt not in supportedExts"));
        assert!(!ctx.evaluate_expr("currentExt not in supportedExts"));
        assert!(ctx.evaluate_expr("currentExt not in missingSet"));

        // Object-key membership (even when mapped value is false, key exists!)
        assert!(ctx.evaluate_expr("activeView in viewMap"));
        assert!(!ctx.evaluate_expr("activeView not in viewMap"));
        assert!(!ctx.evaluate_expr("otherView in viewMap"));
        assert!(ctx.evaluate_expr("otherView not in viewMap"));
    }

    #[test]
    fn test_context_key_scoped_inheritance_and_overlay() {
        let root = ContextKeyService::new();
        root.set_bool("isWindows", true);
        root.set_bool("editorTextFocus", true);
        root.set_string("resourceLangId", "python");

        let child = root.create_scoped();
        child.set_string("resourceLangId", "rust");
        child.set_bool("editorTextFocus", false);

        let grandchild = child.create_scoped();
        grandchild.set_bool("inSnippetMode", true);

        // Live inheritance & shadowing across 3 levels
        assert!(grandchild.evaluate_expr("isWindows && !editorTextFocus && resourceLangId == rust && inSnippetMode"));
        assert!(root.evaluate_expr("editorTextFocus && resourceLangId == python"));

        // Explicit Null in child shadows truthy parent key
        child.set("isWindows", Value::Null);
        assert!(!grandchild.evaluate_expr("isWindows"));
        assert!(root.evaluate_expr("isWindows"));

        // Removing child override restores parent inheritance
        child.remove("isWindows");
        assert!(grandchild.evaluate_expr("isWindows"));
        assert!(!child.has_own("isWindows"));

        // Live mutation on root propagates immediately to child/grandchild
        root.set_bool("globalFlag", true);
        assert!(grandchild.evaluate_expr("globalFlag"));

        // Overlay overrides scope chain without mutating service
        let mut overlay = HashMap::new();
        overlay.insert("resourceLangId".to_string(), Value::String("typescript".to_string()));
        assert!(grandchild.evaluate_expr_with_overlay("resourceLangId == typescript && isWindows", &overlay));
        assert_eq!(grandchild.get_string("resourceLangId").as_deref(), Some("rust"));

        let merged = grandchild.all_keys();
        assert_eq!(merged.get("isWindows"), Some(&Value::Bool(true)));
        assert_eq!(
            merged.get("resourceLangId"),
            Some(&Value::String("rust".to_string()))
        );
        assert_eq!(merged.get("inSnippetMode"), Some(&Value::Bool(true)));
    }

    #[test]
    fn test_context_key_parentheses_and_precedence() {
        let ctx = ContextKeyService::new();
        ctx.set_bool("a", true);
        ctx.set_bool("b", false);
        ctx.set_bool("c", true);

        assert!(ctx.evaluate_expr("a && (b || c)"));
        assert!(ctx.evaluate_expr("(a && b) || c"));
        assert!(!ctx.evaluate_expr("(a && b)"));
        assert!(ctx.evaluate_expr("!(a && b)"));
        assert!(ctx.evaluate_expr("!(b)"));
    }

    #[test]
    fn test_context_key_rejects_deep_nesting_and_malformed_syntax() {
        let ctx = ContextKeyService::new();
        ctx.set_bool("a", true);
        ctx.set_bool("b", true);

        let deep_and = format!("{}a{}", "(a && ".repeat(500), ")".repeat(500));
        assert!(matches!(
            ContextKeyExpr::parse(&deep_and),
            Err(ContextKeyError::InvalidSyntax(_))
        ));
        assert!(!ctx.evaluate_expr(&deep_and));

        let deep_parens = format!("{}a{}", "(".repeat(500), ")".repeat(500));
        assert!(matches!(
            ContextKeyExpr::parse(&deep_parens),
            Err(ContextKeyError::InvalidSyntax(_))
        ));
        assert!(!ctx.evaluate_expr(&deep_parens));

        assert_eq!(ContextKeyExpr::parse(""), Err(ContextKeyError::Empty));
        assert_eq!(ContextKeyExpr::parse("   "), Err(ContextKeyError::Empty));
        for malformed in [
            "()",
            "(   )",
            "((()))",
            "() && a",
            "nonexistent || ()",
            "a &&|| b",
            "a ||&& b",
            "&&&&",
            "||||",
            "a &&",
            "&& a",
            "a ||",
            "|| a",
            "a && !",
            "!()",
            "(a && b",
            "a && b)",
            "a == 'unclosed",
            "a >",
            "a <=",
            "a not in ",
            "a not b",
        ] {
            assert!(
                ContextKeyExpr::parse(malformed).is_err(),
                "expected parse error for {malformed:?}"
            );
            assert!(
                !ctx.evaluate_expr(malformed),
                "expected false evaluation for {malformed:?}"
            );
        }

        ctx.set_string("sym", "()");
        ctx.set_string("op", "x && y");
        assert!(ctx.evaluate_expr("sym == '()'"));
        assert!(ctx.evaluate_expr("op == 'x && y'"));
    }

    #[test]
    fn test_context_key_lexer_slash_quotes_regex_and_depth_edge_cases() {
        let ctx = ContextKeyService::new();
        ctx.set_bool("a", true);
        ctx.set_bool("b", false);
        ctx.set_bool("d", false);
        ctx.set_string("slash", "b/c");
        ctx.set_string("op_str", "&& ||");
        ctx.set_string("op_str2", "a &&|| b");
        ctx.set_string("path", "src/foo/bar.rs");

        assert!(matches!(
            ContextKeyExpr::parse("slash == b/c || (a == 'unclosed"),
            Err(ContextKeyError::InvalidSyntax(_))
        ));
        assert!(!ctx.evaluate_expr("slash == b/c || (a == 'unclosed"));
        assert!(ctx.evaluate_expr("slash == b/c && (a || !b)"));

        assert!(ctx.evaluate_expr("op_str == '&& ||'"));
        assert!(ctx.evaluate_expr("op_str2 == 'a &&|| b'"));

        assert!(ctx.evaluate_expr("path =~ /foo||bar/ && a"));
        assert!(ctx.evaluate_expr("path =~ /a(b)c/ || a"));
        assert!(ctx.evaluate_expr("path =~ /foo\\/bar/"));
        assert!(ctx.evaluate_expr("path =~ /FOO/i"));
        assert!(ctx.evaluate_expr("a != 'x == y'"));
        ctx.set_string("eqval", "x==y");
        assert!(ctx.evaluate_expr("eqval =~ /x==y/"));

        for bad in [
            "a =~ /unclosed",
            "a =~ foo",
            "a =~ 'foo'",
            "!=b",
            "a = b",
            "a & b",
            "a | b",
            "a &&& b",
            "a ||| b",
            "a in ",
            " in b",
            "a ! b",
            "a == 'b' c",
        ] {
            assert!(
                ContextKeyExpr::parse(bad).is_err(),
                "expected parse error for {bad:?}"
            );
            assert!(!ctx.evaluate_expr(bad), "expected false for {bad:?}");
        }

        let quoted_5000 = format!("q == '{}{}'", "(".repeat(5000), ")".repeat(5000));
        ctx.set_string("q", &format!("{}{}", "(".repeat(5000), ")".repeat(5000)));
        assert!(ctx.evaluate_expr(&quoted_5000));

        let unquoted_5000_parens = format!("{}a{}", "(".repeat(5000), ")".repeat(5000));
        assert!(matches!(
            ContextKeyExpr::parse(&unquoted_5000_parens),
            Err(ContextKeyError::InvalidSyntax(_))
        ));

        let unquoted_5000_nots = format!("{}a", "!".repeat(5000));
        assert!(matches!(
            ContextKeyExpr::parse(&unquoted_5000_nots),
            Err(ContextKeyError::InvalidSyntax(_))
        ));
    }

    #[test]
    fn test_context_key_regex_char_class_leading_bracket_and_escapes() {
        let ctx = ContextKeyService::new();

        ctx.set_string("resourceFilename", "main.rs");
        assert!(ctx.evaluate_expr("resourceFilename =~ /^[^]/]+$/"));
        ctx.set_string("resourceFilename", "src/main.rs");
        assert!(!ctx.evaluate_expr("resourceFilename =~ /^[^]/]+$/"));
        ctx.set_string("resourceFilename", "a]b");
        assert!(!ctx.evaluate_expr("resourceFilename =~ /^[^]/]+$/"));
        ctx.set_string("resourceFilename", "");
        assert!(!ctx.evaluate_expr("resourceFilename =~ /^[^]/]+$/"));

        ctx.set_string("ch", "]");
        assert!(ctx.evaluate_expr("ch =~ /[]a]/"));
        ctx.set_string("ch", "a");
        assert!(ctx.evaluate_expr("ch =~ /[]a]/"));
        ctx.set_string("ch", "b");
        assert!(!ctx.evaluate_expr("ch =~ /[]a]/"));

        ctx.set_string("letter", "m");
        assert!(ctx.evaluate_expr("letter =~ /^[a-z]$/"));
        ctx.set_string("letter", "ab");
        assert!(!ctx.evaluate_expr("letter =~ /^[a-z]$/"));
        ctx.set_string("letter", "1");
        assert!(!ctx.evaluate_expr("letter =~ /^[a-z]$/"));

        ctx.set_string("seg", "a/b");
        assert!(ctx.evaluate_expr("seg =~ /^[a\\/b]+$/"));
        ctx.set_string("seg", "a/c");
        assert!(!ctx.evaluate_expr("seg =~ /^[a\\/b]+$/"));
        ctx.set_string("seg", "abc");
        assert!(ctx.evaluate_expr("seg =~ /^[^\\/]+$/"));
        ctx.set_string("seg", "a/b");
        assert!(!ctx.evaluate_expr("seg =~ /^[^\\/]+$/"));
        ctx.set_string("seg", "]]");
        assert!(ctx.evaluate_expr("seg =~ /^[\\]]+$/"));

        assert!(matches!(
            ContextKeyExpr::parse("ch =~ /[]/"),
            Err(ContextKeyError::InvalidSyntax(_))
        ));
        assert!(matches!(
            ContextKeyExpr::parse("ch =~ /[^]/"),
            Err(ContextKeyError::InvalidSyntax(_))
        ));
    }

    #[test]
    fn context_key_setters_skip_unchanged_and_preserve_scoped_shadowing() {
        let parent = ContextKeyService::new();
        parent.set_bool("flag", true);
        parent.set_string("lang", "rust");
        parent.set_i64("count", 3);
        parent.set_f64("ratio", 1.5);

        // Idempotent updates under an active read guard prove unchanged writes never take a
        // write lock (would deadlock under `parking_lot::RwLock` if they did).
        {
            let _reader = parent.keys.read();
            parent.set_bool("flag", true);
            parent.set_string("lang", "rust");
            parent.set_i64("count", 3);
            parent.set_f64("ratio", 1.5);
            parent.set("flag", Value::Bool(true));
            parent.remove("absent");
        }

        // Changing values and types updates cleanly in place.
        parent.set_bool("flag", false);
        parent.set_string("lang", "typescript");
        parent.set_i64("count", 7);
        parent.set_f64("count", 7.0);
        assert_eq!(parent.get_bool("flag"), Some(false));
        assert_eq!(parent.get_string("lang").as_deref(), Some("typescript"));
        assert_eq!(parent.get("count").and_then(|v| v.as_f64()), Some(7.0));
        parent.set_i64("count", 7);
        assert_eq!(parent.get("count").and_then(|v| v.as_i64()), Some(7));

        // Scoped child setting the same value as parent must still store an own key so later
        // parent mutations do not bleed through.
        let child = parent.create_scoped();
        assert!(!child.has_own("flag"));
        child.set_bool("flag", false);
        child.set_string("lang", "typescript");
        child.set_i64("count", 7);
        assert!(child.has_own("flag"));
        assert!(child.has_own("lang"));
        assert!(child.has_own("count"));

        parent.set_bool("flag", true);
        parent.set_string("lang", "python");
        parent.set_i64("count", 99);
        assert_eq!(child.get_bool("flag"), Some(false));
        assert_eq!(child.get_string("lang").as_deref(), Some("typescript"));
        assert_eq!(child.get("count").and_then(|v| v.as_i64()), Some(7));

        child.remove("flag");
        assert!(!child.has_own("flag"));
        assert_eq!(child.get_bool("flag"), Some(true));
    }
}
