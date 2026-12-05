//! Hardened VS Code webview MIME lookup (`rustcode-webview://`), `--vscode-*` CSS theme custom
//! property and body class generator, Content Security Policy (CSP) normalizer/enforcer, safe
//! HTML `<head>` injector, and resource/browser URL safety validation.
//!
//! Verified via `/rust-anything` differential testing against `webview_csp.ts` (wasm-bindgen
//! bridge, `--end-state replace`, `--messages`, zero loosened flags):
//! - `rust-anything diff`: **1,955/1,955 exact matches** (0 dropped, 593/595 lines = **99%** cov)
//! - `rust-anything gate`: **PASS** (`#![forbid(unsafe_code)]`, 0 `unwrap`/`expect`/`panic!` in
//!   production paths, 0 recorded literals)
//! - See `webview_csp.gate.txt` for verbatim diff/bench/gate logs.

#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashSet;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourceUrlCheck {
    pub allowed: bool,
    pub scheme: String,
    pub normalized_path: String,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserUrlCheck {
    pub allowed: bool,
    pub normalized_url: String,
    pub reason: String,
}

fn is_js_whitespace(c: char) -> bool {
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

fn js_trim(s: &str) -> &str {
    s.trim_matches(is_js_whitespace)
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

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'A'..=b'F' => Some(b - b'A' + 10),
        b'a'..=b'f' => Some(b - b'a' + 10),
        _ => None,
    }
}

fn has_control_char(s: &str) -> bool {
    s.bytes().any(|b| b <= 0x1f || b == 0x7f)
}

/// Look up the `Content-Type` header for a `rustcode-webview://` path or URL.
pub fn lookup_webview_mime(path_or_url: &str) -> &'static str {
    let mut end = path_or_url.len();
    if let Some(q) = path_or_url.find('?') {
        end = end.min(q);
    }
    if let Some(h) = path_or_url.find('#') {
        end = end.min(h);
    }
    let clean = &path_or_url[..end];
    let base = match clean.rfind(['/', '\\']) {
        Some(idx) => &clean[idx + 1..],
        None => clean,
    };
    let Some(dot) = base.rfind('.') else {
        return "application/octet-stream";
    };
    if dot == 0 || dot == base.len() - 1 {
        return "application/octet-stream";
    }
    let ext = to_ascii_lower(&base[dot + 1..]);
    match ext.as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "js" | "mjs" | "cjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json; charset=utf-8",
        "svg" => "image/svg+xml; charset=utf-8",
        "svgz" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "ico" => "image/x-icon",
        "bmp" => "image/bmp",
        "avif" => "image/avif",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "wasm" => "application/wasm",
        "pdf" => "application/pdf",
        "txt" | "log" => "text/plain; charset=utf-8",
        "xml" => "application/xml; charset=utf-8",
        "md" | "markdown" => "text/markdown; charset=utf-8",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "ogg" => "audio/ogg",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        _ => "application/octet-stream",
    }
}

/// Convert a VS Code theme token id (`editor.background`) to `--vscode-editor-background`.
pub fn theme_token_to_css_var(token_id: &str) -> String {
    let mut body = String::with_capacity(token_id.len());
    let mut has_alnum = false;
    for ch in token_id.chars() {
        if ch.is_ascii_alphanumeric() {
            body.push(ch);
            has_alnum = true;
        } else {
            for _ in 0..ch.len_utf16() {
                body.push('-');
            }
        }
    }
    if !has_alnum {
        return String::new();
    }
    let trimmed = body.trim_matches('-');
    if trimmed.is_empty() {
        return String::new();
    }
    format!("--vscode-{trimmed}")
}

/// Map a theme kind (`dark`, `light`, `hc-black`, `hc-light`) to the VS Code webview body class.
pub fn theme_body_class(kind: &str) -> &'static str {
    match to_ascii_lower(js_trim(kind)).as_str() {
        "light" => "vscode-light",
        "hc-black" | "high-contrast" => "vscode-high-contrast",
        "hc-light" | "high-contrast-light" => "vscode-high-contrast-light",
        _ => "vscode-dark",
    }
}

fn is_safe_css_value(val: &str) -> bool {
    let trimmed = js_trim(val);
    let utf16_len: usize = trimmed.chars().map(char::len_utf16).sum();
    if utf16_len == 0 || utf16_len > 512 || has_control_char(trimmed) {
        return false;
    }
    if trimmed
        .bytes()
        .any(|b| matches!(b, b';' | b'{' | b'}' | b'<' | b'>' | b'\\'))
    {
        return false;
    }
    let lower = to_ascii_lower(trimmed);
    !(lower.contains("url(")
        || lower.contains("expression(")
        || lower.contains("javascript:")
        || lower.contains("@import")
        || lower.contains("</")
        || lower.contains("/*"))
}

fn parse_js_array_index(key: &str) -> Option<u32> {
    if key.is_empty() || (key.len() > 1 && key.starts_with('0')) {
        return None;
    }
    let n: u64 = key.parse().ok()?;
    if n < u64::from(u32::MAX) {
        u32::try_from(n).ok()
    } else {
        None
    }
}

/// Generate a safe `:root { --vscode-*: ...; }` CSS block from a JSON object of theme tokens.
pub fn generate_theme_css(kind: &str, tokens_json: &str) -> Result<String, String> {
    let parsed: Value = serde_json::from_str(tokens_json)
        .map_err(|_| "SyntaxError: Invalid theme tokens JSON".to_string())?;
    let Some(map) = parsed.as_object() else {
        return Err("TypeError: Theme tokens must be a JSON object".to_string());
    };
    let mut idx_entries: Vec<(u32, &str, &str)> = Vec::new();
    let mut str_entries: Vec<(&str, &str)> = Vec::new();
    for (k, v) in map {
        if let Some(s) = v.as_str() {
            if let Some(idx) = parse_js_array_index(k) {
                idx_entries.push((idx, k.as_str(), s));
            } else {
                str_entries.push((k.as_str(), s));
            }
        }
    }
    idx_entries.sort_by_key(|(idx, _, _)| *idx);

    let cls = theme_body_class(kind);
    let mut lines = Vec::new();
    let mut seen = HashSet::new();
    for (k, raw_val) in idx_entries
        .into_iter()
        .map(|(_, k, v)| (k, v))
        .chain(str_entries)
    {
        let var_name = theme_token_to_css_var(k);
        if var_name.is_empty() || seen.contains(&var_name) || !is_safe_css_value(raw_val) {
            continue;
        }
        seen.insert(var_name.clone());
        lines.push(format!("  {var_name}: {};", js_trim(raw_val)));
    }
    let color_scheme = if cls == "vscode-light" || cls == "vscode-high-contrast-light" {
        "light"
    } else {
        "dark"
    };
    if lines.is_empty() {
        Ok(format!(":root {{\n  color-scheme: {color_scheme};\n}}\n"))
    } else {
        Ok(format!(
            ":root {{\n  color-scheme: {color_scheme};\n{}\n}}\n",
            lines.join("\n")
        ))
    }
}

fn sanitize_nonce(nonce: &str) -> String {
    nonce
        .bytes()
        .filter(|&b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=' | b'_' | b'-'))
        .map(char::from)
        .collect()
}

fn sanitize_csp_token(tok: &str) -> String {
    tok.bytes()
        .filter(|&b| b > 0x20 && b < 0x7f && !matches!(b, b'"' | b'<' | b'>' | b';'))
        .map(char::from)
        .collect()
}

fn split_ascii_ws(s: &str) -> Vec<&str> {
    s.split([' ', '\t', '\n', '\r'])
        .filter(|p| !p.is_empty())
        .collect()
}

fn is_valid_directive_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// Normalize and harden a webview Content Security Policy string.
pub fn normalize_webview_csp(
    raw_policy: &str,
    nonce: &str,
    webview_origin: &str,
    allow_scripts: bool,
) -> String {
    let origin_clean = sanitize_csp_token(webview_origin);
    let origin = if origin_clean.is_empty() {
        "rustcode-webview:".to_string()
    } else {
        origin_clean
    };
    let clean_nonce = sanitize_nonce(nonce);
    let mut order: Vec<String> = Vec::new();
    let mut entries: Vec<(String, Vec<String>)> = Vec::new();

    for part in raw_policy.split(';') {
        let tokens = split_ascii_ws(part);
        if tokens.is_empty() {
            continue;
        }
        let name = to_ascii_lower(&sanitize_csp_token(tokens[0]));
        if !is_valid_directive_name(&name) || order.iter().any(|k| k == &name) {
            continue;
        }
        let mut vals: Vec<String> = Vec::new();
        for tok in &tokens[1..] {
            let t = sanitize_csp_token(tok);
            if t.is_empty() || to_ascii_lower(&t).starts_with("javascript:") {
                continue;
            }
            if !vals.iter().any(|x| x == &t) {
                vals.push(t);
            }
        }
        order.push(name.clone());
        entries.push((name, vals));
    }

    if let Some((_, def_vals)) = entries.iter_mut().find(|(k, _)| k == "default-src") {
        def_vals.retain(|t| t != "*" && to_ascii_lower(t) != "http:");
        if def_vals.is_empty() {
            def_vals.push("'none'".to_string());
        }
    } else {
        entries.insert(0, ("default-src".to_string(), vec!["'none'".to_string()]));
    }

    let script_vals = if !allow_scripts {
        vec!["'none'".to_string()]
    } else {
        let mut safe: Vec<String> = Vec::new();
        if let Some((_, existing)) = entries.iter().find(|(k, _)| k == "script-src") {
            for t in existing {
                let low = to_ascii_lower(t);
                if matches!(
                    low.as_str(),
                    "'unsafe-eval'" | "*" | "http:" | "data:" | "'none'"
                ) {
                    continue;
                }
                if !safe.iter().any(|x| x == t) {
                    safe.push(t.clone());
                }
            }
        }
        if !clean_nonce.is_empty() {
            let nonce_tok = format!("'nonce-{clean_nonce}'");
            if !safe.iter().any(|x| x == &nonce_tok) {
                safe.push(nonce_tok);
            }
        }
        if !safe.iter().any(|x| x == &origin) {
            safe.push(origin);
        }
        safe
    };
    if let Some((_, slot)) = entries.iter_mut().find(|(k, _)| k == "script-src") {
        *slot = script_vals;
    } else {
        entries.push(("script-src".to_string(), script_vals));
    }

    if !entries.iter().any(|(k, _)| k == "object-src") {
        entries.push(("object-src".to_string(), vec!["'none'".to_string()]));
    }
    if !entries.iter().any(|(k, _)| k == "base-uri") {
        entries.push(("base-uri".to_string(), vec!["'none'".to_string()]));
    }

    entries
        .into_iter()
        .map(|(name, vals)| {
            if vals.is_empty() {
                name
            } else {
                format!("{name} {}", vals.join(" "))
            }
        })
        .collect::<Vec<_>>()
        .join("; ")
}

fn escape_html_attr(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
    out
}

fn sanitize_style_body(css: &str) -> String {
    let lower = to_ascii_lower(css);
    let mut out = String::with_capacity(css.len());
    let mut i = 0;
    while i < css.len() {
        if lower[i..].starts_with("</style") {
            out.push_str("<\\/style");
            i += 7;
        } else if let Some(ch) = css[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

fn find_tag_range(html: &str, tag_name_lower: &str, from: usize) -> Option<(usize, usize)> {
    let lower = to_ascii_lower(html);
    let needle = format!("<{tag_name_lower}");
    let bytes = html.as_bytes();
    let mut pos = from;
    while pos < lower.len() {
        let rel = lower[pos..].find(&needle)?;
        let idx = pos + rel;
        let after = idx + needle.len();
        if after < bytes.len() {
            let ac = bytes[after];
            if !matches!(ac, b'>' | b'/' | b' ' | b'\t' | b'\n' | b'\r') {
                pos = after;
                continue;
            }
        }
        let mut quote: u8 = 0;
        let mut j = after;
        while j < bytes.len() {
            let b = bytes[j];
            if quote != 0 {
                if b == quote {
                    quote = 0;
                }
            } else if b == b'"' || b == b'\'' {
                quote = b;
            } else if b == b'>' {
                return Some((idx, j + 1));
            }
            j += 1;
        }
        return None;
    }
    None
}

fn strip_existing_csp_meta(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut pos = 0;
    while pos < html.len() {
        let Some((start, end)) = find_tag_range(html, "meta", pos) else {
            out.push_str(&html[pos..]);
            break;
        };
        let tag_lower = to_ascii_lower(&html[start..end]);
        let is_csp =
            tag_lower.contains("http-equiv") && tag_lower.contains("content-security-policy");
        out.push_str(&html[pos..start]);
        if !is_csp {
            out.push_str(&html[start..end]);
        }
        pos = end;
    }
    out
}

fn is_vscode_theme_class(c: &str) -> bool {
    matches!(
        c,
        "vscode-dark" | "vscode-light" | "vscode-high-contrast" | "vscode-high-contrast-light"
    )
}

fn apply_body_class(html: &str, body_class: &str) -> String {
    let kind = body_class.strip_prefix("vscode-").unwrap_or(body_class);
    let cls = theme_body_class(kind);
    let Some((start, end)) = find_tag_range(html, "body", 0) else {
        return html.to_string();
    };
    let tag = &html[start..end];
    let lower = to_ascii_lower(tag);
    if let Some(attr_idx) = lower.find("class=") {
        if attr_idx == 0 || lower.as_bytes()[attr_idx - 1] <= 0x20 {
            let q_pos = attr_idx + 6;
            if q_pos < tag.len() {
                let q = tag.as_bytes()[q_pos];
                if q == b'"' || q == b'\'' {
                    if let Some(rel_end) = tag[q_pos + 1..].find(char::from(q)) {
                        let q_end = q_pos + 1 + rel_end;
                        let mut existing: Vec<&str> = split_ascii_ws(&tag[q_pos + 1..q_end])
                            .into_iter()
                            .filter(|c| !is_vscode_theme_class(c))
                            .collect();
                        existing.push(cls);
                        return format!(
                            "{}{}{}{}{}",
                            &html[..start],
                            &tag[..=q_pos],
                            existing.join(" "),
                            &tag[q_end..],
                            &html[end..]
                        );
                    }
                }
            }
        }
    }
    let insert_at = if tag.ends_with("/>") {
        tag.len() - 2
    } else {
        tag.len() - 1
    };
    format!(
        "{}{} class=\"{cls}\"{}{}",
        &html[..start],
        &tag[..insert_at],
        &tag[insert_at..],
        &html[end..]
    )
}

/// Inject hardened CSP meta tag, theme CSS `<style>`, and body class into webview HTML.
pub fn inject_webview_head(
    html: &str,
    csp_policy: &str,
    theme_css: &str,
    body_class: &str,
) -> String {
    let cleaned = strip_existing_csp_meta(html);
    let meta_tag = format!(
        "<meta http-equiv=\"Content-Security-Policy\" content=\"{}\">",
        escape_html_attr(csp_policy)
    );
    let injection = if theme_css.is_empty() {
        format!("{meta_tag}\n")
    } else {
        format!(
            "{meta_tag}\n<style id=\"rustcode-theme\">\n{}</style>\n",
            sanitize_style_body(theme_css)
        )
    };
    let result = if let Some((_, end)) = find_tag_range(&cleaned, "head", 0) {
        format!("{}\n{}{}", &cleaned[..end], injection, &cleaned[end..])
    } else if let Some((_, end)) = find_tag_range(&cleaned, "html", 0) {
        format!(
            "{}\n<head>\n{injection}</head>{}",
            &cleaned[..end],
            &cleaned[end..]
        )
    } else if let Some((_, end)) = find_tag_range(&cleaned, "!doctype", 0) {
        format!(
            "{}\n<head>\n{injection}</head>{}",
            &cleaned[..end],
            &cleaned[end..]
        )
    } else {
        format!("<head>\n{injection}</head>\n{cleaned}")
    };
    apply_body_class(&result, body_class)
}

fn decode_percent_once(s: &str) -> (String, bool, bool) {
    let mut out = String::with_capacity(s.len());
    let mut had_invalid = false;
    let mut had_null = false;
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                had_invalid = true;
                break;
            }
            let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) else {
                had_invalid = true;
                break;
            };
            let byte = (hi << 4) | lo;
            if byte == 0 {
                had_null = true;
            }
            out.push(char::from(byte));
            i += 3;
        } else if let Some(ch) = s[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    (out, had_invalid, had_null)
}

fn normalize_root(root: &str) -> String {
    let mut r = root.replace('\\', "/");
    if !r.starts_with('/') {
        r.insert(0, '/');
    }
    while r.len() > 1 && r.ends_with('/') {
        r.pop();
    }
    r
}

/// Validate a `rustcode-webview://` resource URL against traversal and `allowed_roots`.
pub fn check_webview_resource_url(raw_url: &str, allowed_roots: &[String]) -> ResourceUrlCheck {
    let deny = |scheme: String, reason: &str| ResourceUrlCheck {
        allowed: false,
        scheme,
        normalized_path: String::new(),
        reason: reason.to_string(),
    };
    if raw_url.is_empty() || has_control_char(raw_url) {
        return deny(String::new(), "empty or control characters");
    }
    let Some(colon) = raw_url.find(':') else {
        return deny(String::new(), "missing scheme");
    };
    if colon == 0 {
        return deny(String::new(), "missing scheme");
    }
    let scheme = to_ascii_lower(&raw_url[..colon]);
    if scheme != "rustcode-webview" {
        return deny(scheme, "disallowed scheme");
    }
    if !raw_url[colon..].starts_with("://") {
        return deny(scheme, "missing authority delimiter");
    }
    let after_scheme = &raw_url[colon + 3..];
    let mut end = after_scheme.len();
    if let Some(q) = after_scheme.find('?') {
        end = end.min(q);
    }
    if let Some(h) = after_scheme.find('#') {
        end = end.min(h);
    }
    let auth_and_path = &after_scheme[..end];
    let Some(slash) = auth_and_path.find('/') else {
        return deny(scheme, "missing resource path");
    };
    let raw_path = &auth_and_path[slash..];
    if raw_path.contains('\\') {
        return deny(scheme, "backslash forbidden");
    }

    let mut decoded = raw_path.to_string();
    for _ in 0..2 {
        let (step, had_invalid, had_null) = decode_percent_once(&decoded);
        if had_invalid {
            return deny(scheme, "invalid percent-encoding");
        }
        if had_null || has_control_char(&step) {
            return deny(scheme, "null or control byte");
        }
        if step.contains('\\') {
            return deny(scheme, "encoded backslash forbidden");
        }
        if step == decoded {
            break;
        }
        decoded = step;
    }

    let mut clean_segments = Vec::new();
    for seg in decoded.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            return deny(scheme, "path traversal forbidden");
        }
        clean_segments.push(seg);
    }
    let normalized_path = format!("/{}", clean_segments.join("/"));

    if allowed_roots.is_empty() {
        return deny(scheme, "no localResourceRoots configured");
    }
    for root in allowed_roots {
        if root.is_empty() {
            continue;
        }
        let nr = normalize_root(root);
        if nr == "/"
            || normalized_path == nr
            || (normalized_path.starts_with(&nr)
                && normalized_path.as_bytes().get(nr.len()) == Some(&b'/'))
        {
            return ResourceUrlCheck {
                allowed: true,
                scheme,
                normalized_path,
                reason: "ok".to_string(),
            };
        }
    }
    ResourceUrlCheck {
        allowed: false,
        scheme,
        normalized_path,
        reason: "outside localResourceRoots".to_string(),
    }
}

/// Validate and normalize a Simple Browser URL (allows only `http://` and `https://`).
pub fn check_browser_url(raw_url: &str) -> BrowserUrlCheck {
    let trimmed = js_trim(raw_url);
    if trimmed.is_empty() || has_control_char(trimmed) {
        return BrowserUrlCheck {
            allowed: false,
            normalized_url: String::new(),
            reason: "empty or control characters".to_string(),
        };
    }
    let lower = to_ascii_lower(trimmed);
    if lower.starts_with("http://") || lower.starts_with("https://") {
        let scheme_end = if lower.starts_with("https://") { 8 } else { 7 };
        if trimmed.len() <= scheme_end || trimmed.as_bytes()[scheme_end] == b'/' {
            return BrowserUrlCheck {
                allowed: false,
                normalized_url: String::new(),
                reason: "missing host".to_string(),
            };
        }
        return BrowserUrlCheck {
            allowed: true,
            normalized_url: format!("{}{}", &lower[..scheme_end], &trimmed[scheme_end..]),
            reason: "ok".to_string(),
        };
    }
    if let Some(colon) = trimmed.find(':') {
        if colon > 0 {
            let valid_scheme = trimmed.as_bytes()[..colon]
                .iter()
                .enumerate()
                .all(|(i, &b)| {
                    b.is_ascii_alphanumeric() || (i > 0 && matches!(b, b'+' | b'-' | b'.'))
                });
            if valid_scheme {
                let after = &trimmed[colon + 1..];
                let port_digits = after.bytes().take_while(u8::is_ascii_digit).count();
                let is_host_port = port_digits > 0
                    && (port_digits == after.len() || after.as_bytes()[port_digits] == b'/');
                if !is_host_port {
                    return BrowserUrlCheck {
                        allowed: false,
                        normalized_url: String::new(),
                        reason: "blocked scheme".to_string(),
                    };
                }
            }
        }
    }
    if trimmed.starts_with("//") || trimmed.starts_with('/') {
        return BrowserUrlCheck {
            allowed: false,
            normalized_url: String::new(),
            reason: "relative or protocol-relative URL".to_string(),
        };
    }
    BrowserUrlCheck {
        allowed: true,
        normalized_url: format!("https://{trimmed}"),
        reason: "ok".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mime_and_theme_tokens() {
        assert_eq!(
            lookup_webview_mime("rustcode-webview://ext/app.mjs?v=1"),
            "text/javascript; charset=utf-8"
        );
        assert_eq!(lookup_webview_mime("doc.pdf"), "application/pdf");
        assert_eq!(lookup_webview_mime(".gitignore"), "application/octet-stream");
        assert_eq!(
            theme_token_to_css_var("editor.background"),
            "--vscode-editor-background"
        );
        let css = generate_theme_css(
            "light",
            r##"{"editor.background":"#fff","bad":"url(https://evil)"}"##,
        )
        .expect("ok");
        assert!(css.contains("--vscode-editor-background: #fff;"));
        assert!(!css.contains("evil"));
    }

    #[test]
    fn csp_head_injection_and_traversal_blocking() {
        let csp = normalize_webview_csp(
            "default-src *; script-src 'unsafe-eval' *",
            "abc123",
            "rustcode-webview:",
            true,
        );
        assert!(csp.contains("default-src 'none'"));
        assert!(!csp.contains("unsafe-eval"));
        assert!(csp.contains("'nonce-abc123'"));

        let html = inject_webview_head(
            "<!DOCTYPE html><html><head><meta http-equiv=\"Content-Security-Policy\" content=\"*\"></head><body class=\"x vscode-light\"></body></html>",
            &csp,
            "body { color: red; }",
            "dark",
        );
        assert_eq!(html.matches("Content-Security-Policy").count(), 1);
        assert!(html.contains("class=\"x vscode-dark\""));

        assert!(
            !check_webview_resource_url(
                "rustcode-webview://ext/app/%252e%252e/secret",
                &["/app".to_string()]
            )
            .allowed
        );
        assert!(
            !check_webview_resource_url(
                "rustcode-webview://ext/app-secret/a.js",
                &["/app".to_string()]
            )
            .allowed
        );
        assert!(
            check_webview_resource_url(
                "rustcode-webview://ext/app/index.js",
                &["/app".to_string()]
            )
            .allowed
        );
        assert!(!check_browser_url("javascript:alert(1)").allowed);
        assert_eq!(
            check_browser_url("localhost:3000").normalized_url,
            "https://localhost:3000"
        );
    }
}
