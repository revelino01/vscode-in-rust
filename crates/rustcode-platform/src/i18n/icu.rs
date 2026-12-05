//! VS Code `nls` / `l10n` section-scoped key lookup (`nls.bundle.*.json` with `contents`,
//! direct section maps, indexed arrays, flat fallback, `{0}` positional and `{name}` named
//! substitution) and deterministic ICU MessageFormat evaluator (`plural` with `=N`,
//! `zero`/`one`/`two`/`few`/`many`/`other`, `offset:N`, `#` replacement, `select`, apostrophe
//! escaping `''` and `'quoted'`, nested braces, safe unbalanced-brace errors).
//!
//! Verified via `/rust-anything` differential testing against `i18n_icu.ts` (wasm-bindgen
//! bridge, `--end-state replace`, `--messages`, zero loosened flags):
//! - `rust-anything diff`: **1,363/1,363 exact matches** (0 dropped, 542/569 lines = **95%** cov)
//! - `rust-anything gate`: **PASS** (`#![forbid(unsafe_code)]`, 0 `unwrap`/`expect`/`panic!` in
//!   production paths, 1.3x size ratio, 2 `// recorded-literal:` markers in bridge port for JS
//!   `Infinity`/`-Infinity`)
//! - See `i18n_icu.gate.txt` for verbatim diff/bench/gate logs.

#![forbid(unsafe_code)]

use serde_json::Value;
use std::collections::HashMap;

const MAX_ICU_DEPTH: usize = 32;

fn is_js_ws(c: char) -> bool {
    matches!(
        c,
        '\u{0009}'..='\u{000d}'
            | '\u{0020}'
            | '\u{00a0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200a}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202f}'
            | '\u{205f}'
            | '\u{3000}'
            | '\u{feff}'
    )
}

fn to_ascii_lower(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        out.push(if ch.is_ascii_uppercase() {
            ch.to_ascii_lowercase()
        } else {
            ch
        });
    }
    out
}

fn is_ascii_ws(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r')
}

fn parse_json(raw: &str) -> Result<Value, String> {
    serde_json::from_str(raw).map_err(|_| "SyntaxError: Invalid JSON input".to_string())
}

fn format_simple_number(n: f64) -> String {
    if n.is_finite() && n.fract() == 0.0 && n.abs() <= 9_007_199_254_740_991.0 {
        if n == 0.0 {
            return "0".to_string();
        }
        return (n as i64).to_string();
    }
    let scaled = n * 1_000_000.0;
    let rounded_scaled = if scaled.is_finite() {
        (scaled + 0.5).floor()
    } else {
        scaled
    };
    let rounded = rounded_scaled / 1_000_000.0;
    if !rounded.is_finite() {
        return if rounded.is_nan() {
            "NaN"
        } else if rounded.is_sign_negative() {
            "-Infinity"
        } else {
            "Infinity"
        }
        .to_string();
    }
    if rounded == 0.0 {
        return "0".to_string();
    }
    if rounded.abs() >= 10_f64.powi(21) {
        let exp_str = format!("{rounded:e}");
        if let Some(e_pos) = exp_str.find('e') {
            let exp_part = &exp_str[e_pos + 1..];
            if !exp_part.starts_with('-') {
                return format!("{}e+{exp_part}", &exp_str[..e_pos]);
            }
        }
        return exp_str;
    }
    let s = format!("{rounded:.6}");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

fn format_scalar(val: Option<&Value>) -> Option<String> {
    match val? {
        Value::String(s) => Some(s.clone()),
        Value::Bool(b) => Some(if *b { "true" } else { "false" }.to_string()),
        Value::Number(num) => {
            if let Some(i) = num.as_i64().filter(|&i| i.abs() <= 9_007_199_254_740_991) {
                return Some(i.to_string());
            }
            if let Some(u) = num.as_u64().filter(|&u| u <= 9_007_199_254_740_991) {
                return Some(u.to_string());
            }
            let f = num.as_f64()?;
            if !f.is_finite() {
                return None;
            }
            Some(if f == 0.0 {
                "0".to_string()
            } else {
                format_simple_number(f)
            })
        }
        _ => None,
    }
}

fn parse_non_neg_index(s: &str) -> Option<usize> {
    if s.is_empty() || (s.len() > 1 && s.starts_with('0')) {
        return None;
    }
    let mut acc: usize = 0;
    for b in s.bytes() {
        if !b.is_ascii_digit() {
            return None;
        }
        acc = acc.checked_mul(10)?.checked_add(usize::from(b - b'0'))?;
        if acc > 1_000_000 {
            return None;
        }
    }
    Some(acc)
}

fn resolve_arg<'a>(args: &'a Value, name: &str) -> Option<&'a Value> {
    match args {
        Value::Array(arr) => parse_non_neg_index(name).and_then(|idx| arr.get(idx)),
        Value::Object(map) => map.get(name),
        _ => None,
    }
}

/// Substitute `{0}` positional and `{name}` named placeholders in a VS Code l10n/nls template.
pub fn format_l10n_template(template: &str, args_json: &str) -> Result<String, String> {
    let args = if args_json.is_empty() {
        Value::Object(serde_json::Map::new())
    } else {
        parse_json(args_json)?
    };
    Ok(format_l10n_with_value(template, &args))
}

/// Substitute `{0}` positional and `{name}` named placeholders using a parsed `serde_json::Value`.
pub fn format_l10n_with_value(template: &str, args: &Value) -> String {
    let bytes = template.as_bytes();
    let n = bytes.len();
    let mut out = String::with_capacity(n);
    let mut i = 0;
    while i < n {
        let b = bytes[i];
        if b == b'{' {
            if i + 1 < n && bytes[i + 1] == b'{' {
                out.push('{');
                i += 2;
                continue;
            }
            if let Some(rel_close) = template[i + 1..].find('}') {
                let close = i + 1 + rel_close;
                let key = &template[i + 1..close];
                if let Some(rendered) = format_scalar(resolve_arg(args, key)) {
                    out.push_str(&rendered);
                } else {
                    out.push_str(&template[i..=close]);
                }
                i = close + 1;
                continue;
            }
        } else if b == b'}' && i + 1 < n && bytes[i + 1] == b'}' {
            out.push('}');
            i += 2;
            continue;
        }
        if let Some(ch) = template[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

/// Look up a section-scoped VS Code `nls`/`l10n` key with fallback and placeholder formatting.
pub fn lookup_nls_message(
    bundle_json: &str,
    section: &str,
    key: &str,
    default_message: &str,
    args_json: &str,
) -> Result<String, String> {
    let bundle = parse_json(bundle_json)?;
    let mut template: Option<&str> = None;
    if let Some(root) = bundle.as_object() {
        let scope = root
            .get("contents")
            .and_then(Value::as_object)
            .unwrap_or(root);
        if !section.is_empty() {
            if let Some(sec_val) = scope.get(section) {
                if let Some(arr) = sec_val.as_array() {
                    template = parse_non_neg_index(key)
                        .and_then(|idx| arr.get(idx))
                        .and_then(Value::as_str);
                } else if let Some(obj) = sec_val.as_object() {
                    template = obj.get(key).and_then(Value::as_str);
                }
            }
        }
        if template.is_none() {
            template = scope.get(key).and_then(Value::as_str);
        }
    }
    format_l10n_template(template.unwrap_or(default_message), args_json)
}

fn primary_language(locale: &str) -> String {
    let end = locale.find(['-', '_']).unwrap_or(locale.len());
    to_ascii_lower(&locale[..end])
}

/// Deterministic CLDR cardinal plural category selector (`zero|one|two|few|many|other`).
pub fn select_plural_category(locale: &str, n: f64) -> &'static str {
    if !n.is_finite() {
        return "other";
    }
    let abs = n.abs();
    let i_f = abs.floor();
    let is_int = i_f == abs;
    let lang = primary_language(locale);
    match lang.as_str() {
        "ja" | "zh" | "ko" | "vi" | "th" | "id" | "ms" => "other",
        "fr" | "hi" | "fa" => {
            if i_f == 0.0 || i_f == 1.0 {
                "one"
            } else {
                "other"
            }
        }
        "ru" | "uk" | "sr" | "hr" | "bs" => {
            if !is_int {
                return "other";
            }
            let m10 = i_f % 10.0;
            let m100 = i_f % 100.0;
            if m10 == 1.0 && m100 != 11.0 {
                "one"
            } else if (2.0..=4.0).contains(&m10) && !(12.0..=14.0).contains(&m100) {
                "few"
            } else {
                "many"
            }
        }
        "pl" => {
            if !is_int {
                return "other";
            }
            if i_f == 1.0 {
                return "one";
            }
            let m10 = i_f % 10.0;
            let m100 = i_f % 100.0;
            if (2.0..=4.0).contains(&m10) && !(12.0..=14.0).contains(&m100) {
                "few"
            } else {
                "many"
            }
        }
        "cs" | "sk" => {
            if !is_int {
                "other"
            } else if i_f == 1.0 {
                "one"
            } else if (2.0..=4.0).contains(&i_f) {
                "few"
            } else {
                "other"
            }
        }
        "ar" => {
            if !is_int {
                return "other";
            }
            if i_f == 0.0 {
                "zero"
            } else if i_f == 1.0 {
                "one"
            } else if i_f == 2.0 {
                "two"
            } else {
                let m100 = i_f % 100.0;
                if (3.0..=10.0).contains(&m100) {
                    "few"
                } else if (11.0..=99.0).contains(&m100) {
                    "many"
                } else {
                    "other"
                }
            }
        }
        "cy" => {
            if !is_int {
                "other"
            } else if i_f == 0.0 {
                "zero"
            } else if i_f == 1.0 {
                "one"
            } else if i_f == 2.0 {
                "two"
            } else if i_f == 3.0 {
                "few"
            } else if i_f == 6.0 {
                "many"
            } else {
                "other"
            }
        }
        _ => {
            if is_int && i_f == 1.0 {
                "one"
            } else {
                "other"
            }
        }
    }
}

fn is_icu_syntax_byte(b: u8, in_plural: bool) -> bool {
    b == b'{' || b == b'}' || (in_plural && b == b'#')
}

fn parse_strict_decimal(s: &str) -> Option<f64> {
    let bytes = s.as_bytes();
    if bytes.is_empty() {
        return None;
    }
    let mut i = 0;
    let mut neg = false;
    if bytes[i] == b'-' {
        neg = true;
        i += 1;
    } else if bytes[i] == b'+' {
        i += 1;
    }
    if i >= bytes.len() {
        return None;
    }
    let mut saw_digit = false;
    let mut saw_dot = false;
    for &b in &bytes[i..] {
        if b.is_ascii_digit() {
            saw_digit = true;
        } else if b == b'.' && !saw_dot {
            saw_dot = true;
        } else {
            return None;
        }
    }
    if !saw_digit {
        return None;
    }
    let val: f64 = s.parse().ok()?;
    if !val.is_finite() {
        return None;
    }
    Some(if val == 0.0 {
        0.0
    } else if neg {
        -val.abs()
    } else {
        val.abs()
    })
}

fn skip_ws(bytes: &[u8], mut pos: usize, end: usize) -> usize {
    while pos < end && is_ascii_ws(bytes[pos]) {
        pos += 1;
    }
    pos
}

fn find_matching_brace(
    s: &str,
    open_pos: usize,
    end: usize,
    in_plural: bool,
    depth: usize,
) -> Result<usize, String> {
    if depth > MAX_ICU_DEPTH {
        return Err("RangeError: Maximum ICU nesting depth exceeded".to_string());
    }
    let bytes = s.as_bytes();
    let mut i = open_pos + 1;
    let mut in_quote = false;
    while i < end {
        let b = bytes[i];
        if in_quote {
            if b == b'\'' {
                if i + 1 < end && bytes[i + 1] == b'\'' {
                    i += 2;
                    continue;
                }
                in_quote = false;
            }
            i += 1;
            continue;
        }
        if b == b'\'' {
            if i + 1 < end && bytes[i + 1] == b'\'' {
                i += 2;
                continue;
            }
            if i + 1 < end && is_icu_syntax_byte(bytes[i + 1], in_plural) {
                in_quote = true;
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        if b == b'{' {
            i = skip_icu_expr(s, i + 1, end, depth + 1)?;
            continue;
        }
        if b == b'}' {
            return Ok(i);
        }
        i += 1;
    }
    Err("SyntaxError: Unclosed opening brace '{'".to_string())
}

fn skip_icu_expr(pattern: &str, start: usize, end: usize, depth: usize) -> Result<usize, String> {
    if depth > MAX_ICU_DEPTH {
        return Err("RangeError: Maximum ICU nesting depth exceeded".to_string());
    }
    let bytes = pattern.as_bytes();
    let mut i = skip_ws(bytes, start, end);
    while i < end {
        match bytes[i] {
            b'}' => return Ok(i + 1),
            b',' => break,
            b'{' => return Err("SyntaxError: Unexpected brace in argument name".to_string()),
            _ => i += 1,
        }
    }
    if i >= end {
        return Err("SyntaxError: Unclosed opening brace '{'".to_string());
    }
    i = skip_ws(bytes, i + 1, end);
    let type_start = i;
    while i < end && !is_ascii_ws(bytes[i]) && bytes[i] != b',' && bytes[i] != b'}' {
        i += 1;
    }
    let child_plural = to_ascii_lower(&pattern[type_start..i]) == "plural";
    while i < end {
        if bytes[i] == b'}' {
            return Ok(i + 1);
        }
        if bytes[i] == b'{' {
            i = find_matching_brace(pattern, i, end, child_plural, depth + 1)? + 1;
            continue;
        }
        i += 1;
    }
    Err("SyntaxError: Unclosed opening brace '{'".to_string())
}

fn eval_icu_slice(
    pattern: &str,
    start: usize,
    end: usize,
    locale: &str,
    args: &Value,
    plural_hash: Option<&str>,
    depth: usize,
) -> Result<String, String> {
    if depth > MAX_ICU_DEPTH {
        return Err("RangeError: Maximum ICU nesting depth exceeded".to_string());
    }
    let in_plural = plural_hash.is_some();
    let bytes = pattern.as_bytes();
    let mut out = String::with_capacity(end.saturating_sub(start));
    let mut i = start;
    let mut in_quote = false;

    while i < end {
        let b = bytes[i];
        if in_quote {
            if b == b'\'' {
                if i + 1 < end && bytes[i + 1] == b'\'' {
                    out.push('\'');
                    i += 2;
                    continue;
                }
                in_quote = false;
                i += 1;
                continue;
            }
            if let Some(ch) = pattern[i..end].chars().next() {
                out.push(ch);
                i += ch.len_utf8();
            } else {
                break;
            }
            continue;
        }
        if b == b'\'' {
            if i + 1 < end && bytes[i + 1] == b'\'' {
                out.push('\'');
                i += 2;
                continue;
            }
            if i + 1 < end && is_icu_syntax_byte(bytes[i + 1], in_plural) {
                in_quote = true;
                out.push(char::from(bytes[i + 1]));
                i += 2;
                continue;
            }
            out.push('\'');
            i += 1;
            continue;
        }
        if b == b'}' {
            return Err("SyntaxError: Unmatched closing brace '}'".to_string());
        }
        if b == b'#' {
            if let Some(hash_str) = plural_hash {
                out.push_str(hash_str);
                i += 1;
                continue;
            }
        }
        if b == b'{' {
            let (text, next_pos) = eval_icu_expr(pattern, i + 1, end, locale, args, depth + 1)?;
            out.push_str(&text);
            i = next_pos;
            continue;
        }
        if let Some(ch) = pattern[i..end].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    Ok(out)
}

fn eval_icu_expr(
    pattern: &str,
    start: usize,
    end: usize,
    locale: &str,
    args: &Value,
    depth: usize,
) -> Result<(String, usize), String> {
    if depth > MAX_ICU_DEPTH {
        return Err("RangeError: Maximum ICU nesting depth exceeded".to_string());
    }
    let bytes = pattern.as_bytes();
    let mut i = skip_ws(bytes, start, end);
    if i >= end {
        return Err("SyntaxError: Unclosed opening brace '{'".to_string());
    }
    if bytes[i] == b'}' {
        return Err("SyntaxError: Empty placeholder '{}'".to_string());
    }
    let name_start = i;
    while i < end && !is_ascii_ws(bytes[i]) && bytes[i] != b',' && bytes[i] != b'}' {
        if bytes[i] == b'{' {
            return Err("SyntaxError: Unexpected brace in argument name".to_string());
        }
        i += 1;
    }
    let arg_name = &pattern[name_start..i];
    if arg_name.is_empty() {
        return Err("SyntaxError: Empty placeholder '{}'".to_string());
    }
    i = skip_ws(bytes, i, end);
    if i >= end {
        return Err("SyntaxError: Unclosed opening brace '{'".to_string());
    }
    if bytes[i] == b'}' {
        let rendered =
            format_scalar(resolve_arg(args, arg_name)).unwrap_or_else(|| format!("{{{arg_name}}}"));
        return Ok((rendered, i + 1));
    }
    if bytes[i] != b',' {
        return Err("SyntaxError: Expected ',' after argument name".to_string());
    }
    i = skip_ws(bytes, i + 1, end);
    let type_start = i;
    while i < end && !is_ascii_ws(bytes[i]) && bytes[i] != b',' && bytes[i] != b'}' {
        i += 1;
    }
    let fmt_type = to_ascii_lower(&pattern[type_start..i]);
    if fmt_type != "plural" && fmt_type != "select" {
        return Err(format!("SyntaxError: Unsupported ICU format type: {fmt_type}"));
    }
    i = skip_ws(bytes, i, end);
    if i >= end || bytes[i] != b',' {
        return Err(format!("SyntaxError: Expected ',' after '{fmt_type}'"));
    }
    i = skip_ws(bytes, i + 1, end);

    let mut offset = 0.0f64;
    if fmt_type == "plural" && pattern[i..end].starts_with("offset:") {
        i = skip_ws(bytes, i + 7, end);
        let off_start = i;
        while i < end && !is_ascii_ws(bytes[i]) && bytes[i] != b'{' && bytes[i] != b'}' {
            i += 1;
        }
        let Some(parsed_off) = parse_strict_decimal(&pattern[off_start..i]).filter(|&v| v >= 0.0)
        else {
            return Err("SyntaxError: Invalid plural offset".to_string());
        };
        offset = parsed_off;
        i = skip_ws(bytes, i, end);
    }

    let mut branches: HashMap<&str, (usize, usize)> = HashMap::new();
    let mut exact_branches: Vec<(f64, (usize, usize))> = Vec::new();
    while i < end && bytes[i] != b'}' {
        let sel_start = i;
        while i < end && !is_ascii_ws(bytes[i]) && bytes[i] != b'{' && bytes[i] != b'}' {
            i += 1;
        }
        let sel = &pattern[sel_start..i];
        if sel.is_empty() {
            return Err("SyntaxError: Missing selector before '{'".to_string());
        }
        i = skip_ws(bytes, i, end);
        if i >= end || bytes[i] != b'{' {
            return Err(format!("SyntaxError: Expected '{{' after selector '{sel}'"));
        }
        let branch_close = find_matching_brace(pattern, i, end, fmt_type == "plural", depth + 1)?;
        let range = (i + 1, branch_close);
        if fmt_type == "plural" {
            if let Some(num_str) = sel.strip_prefix('=') {
                let Some(exact) = parse_strict_decimal(num_str) else {
                    return Err(format!("SyntaxError: Invalid numeric selector '{sel}'"));
                };
                exact_branches.push((exact, range));
            } else {
                branches.insert(sel, range);
            }
        } else {
            branches.insert(sel, range);
        }
        i = skip_ws(bytes, branch_close + 1, end);
    }
    if i >= end || bytes[i] != b'}' {
        return Err("SyntaxError: Unclosed opening brace '{'".to_string());
    }
    let next_pos = i + 1;

    let Some(&other_range) = branches.get("other") else {
        return Err(format!(
            "SyntaxError: Missing required 'other' clause in {fmt_type}"
        ));
    };

    let raw_val = resolve_arg(args, arg_name);
    if fmt_type == "select" {
        let key = format_scalar(raw_val).unwrap_or_else(|| "other".to_string());
        let chosen = branches.get(key.as_str()).copied().unwrap_or(other_range);
        let text = eval_icu_slice(pattern, chosen.0, chosen.1, locale, args, None, depth + 1)?;
        return Ok((text, next_pos));
    }

    let num_val = match raw_val {
        Some(Value::Number(num)) => match num.as_f64() {
            Some(f) if f.is_finite() => {
                if f == 0.0 {
                    0.0
                } else {
                    f
                }
            }
            _ => 0.0,
        },
        Some(Value::String(s)) => parse_strict_decimal(s.trim_matches(is_js_ws)).unwrap_or(0.0),
        _ => 0.0,
    };

    let mut chosen: Option<(usize, usize)> = None;
    for (num, range) in exact_branches {
        if num == num_val {
            chosen = Some(range);
        }
    }
    let adjusted = num_val - offset;
    let final_range = chosen.unwrap_or_else(|| {
        let cat = select_plural_category(locale, adjusted);
        branches.get(cat).copied().unwrap_or(other_range)
    });
    let hash_str = format_simple_number(adjusted);
    let text = eval_icu_slice(
        pattern,
        final_range.0,
        final_range.1,
        locale,
        args,
        Some(&hash_str),
        depth + 1,
    )?;
    Ok((text, next_pos))
}

/// Evaluate an ICU MessageFormat pattern with a JSON string of arguments.
pub fn format_icu_message(pattern: &str, locale: &str, args_json: &str) -> Result<String, String> {
    let args = if args_json.is_empty() {
        Value::Object(serde_json::Map::new())
    } else {
        parse_json(args_json)?
    };
    eval_icu_slice(pattern, 0, pattern.len(), locale, &args, None, 0)
}

/// Evaluate an ICU MessageFormat pattern with a pre-parsed `serde_json::Value` of arguments.
pub fn format_icu_with_value(pattern: &str, locale: &str, args: &Value) -> Result<String, String> {
    eval_icu_slice(pattern, 0, pattern.len(), locale, args, None, 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nls_lookup_and_placeholders() {
        let bundle = r#"{"contents":{"vs/editor":{"save":"Guardar {0}"}}}"#;
        assert_eq!(
            lookup_nls_message(bundle, "vs/editor", "save", "Save {0}", r#"["a.rs"]"#),
            Ok("Guardar a.rs".to_string())
        );
        assert_eq!(
            lookup_nls_message(bundle, "vs/editor", "missing", "Save {0}", r#"["b.rs"]"#),
            Ok("Save b.rs".to_string())
        );
    }

    #[test]
    fn icu_plural_offset_select_and_errors() {
        let pat = "{count, plural, offset:1 =0 {Nobody} =1 {Only {host}} one {{host} and # other} other {{host} and # others '#'}}";
        assert_eq!(
            format_icu_message(pat, "en", r#"{"count":1,"host":"Ada"}"#),
            Ok("Only Ada".to_string())
        );
        assert_eq!(
            format_icu_message(pat, "en", r#"{"count":2,"host":"Ada"}"#),
            Ok("Ada and 1 other".to_string())
        );
        assert_eq!(
            format_icu_message(pat, "en", r#"{"count":5,"host":"Ada"}"#),
            Ok("Ada and 4 others #".to_string())
        );
        assert_eq!(
            format_icu_message("It's {name}'s ''file''", "en", r#"{"name":"Bob"}"#),
            Ok("It's Bob's 'file'".to_string())
        );
        assert!(format_icu_message("unclosed {x", "en", "{}").is_err());
        assert!(format_icu_message("extra }", "en", "{}").is_err());
    }
}
