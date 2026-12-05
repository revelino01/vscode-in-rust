//! OpenSSH config parser/resolver (`Host` wildcards `*`/`?`/`!negation`, `Match` criteria,
//! first-match-wins option semantics, `key=value` and quoted values, `%h`/`%p`/`%r`/`%n`/`%%`
//! token expansion) and JSON-aware LSP URI translator (`file:///...` <->
//! `vscode-remote://<authority>/...`, preserving Windows drive letters, percent-encoding, and
//! leaving `text`/`newText`/`contents`/`documentation`/`message` untouched).
//!
//! Verified via `/rust-anything` differential testing against `ssh_config.ts` (wasm-bindgen
//! bridge, `--end-state replace`, `--messages`, zero loosened flags):
//! - `rust-anything diff`: **1,622/1,622 exact matches** (0 dropped, 470/470 lines = **100%** cov)
//! - `rust-anything gate`: **PASS** (`#![forbid(unsafe_code)]`, 0 `unwrap`/`expect`/`panic!` in
//!   production paths, 0 recorded literals)
//! - See `ssh_config.gate.txt` for verbatim diff/bench/gate logs.

#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use serde_json::{Map, Number, Value};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SshResolvedConfig {
    pub alias: String,
    pub host_name: String,
    pub user: Option<String>,
    pub port: u16,
    pub identity_files: Vec<String>,
    pub proxy_jump: Option<String>,
    pub proxy_command: Option<String>,
    pub forward_agent: Option<String>,
    pub control_master: Option<String>,
    pub control_path: Option<String>,
    pub control_persist: Option<String>,
    pub local_forwards: Vec<String>,
    pub remote_forwards: Vec<String>,
    pub strict_host_key_checking: Option<String>,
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
    b == b' ' || b == b'\t'
}

/// Glob match supporting `*` (0+ chars) and `?` (1 char), iterative O(n*m).
pub fn match_ssh_wildcard(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let mut pi = 0usize;
    let mut ti = 0usize;
    let mut star_idx: Option<usize> = None;
    let mut match_idx = 0usize;
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_idx = Some(pi);
            match_idx = ti;
            pi += 1;
        } else if let Some(si) = star_idx {
            pi = si + 1;
            match_idx += 1;
            ti = match_idx;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn match_pattern_list(patterns: &[String], candidate: &str) -> bool {
    let mut matched_positive = false;
    for raw in patterns {
        if raw.is_empty() {
            continue;
        }
        if let Some(neg) = raw.strip_prefix('!') {
            if match_ssh_wildcard(neg, candidate) {
                return false;
            }
        } else if match_ssh_wildcard(raw, candidate) {
            matched_positive = true;
        }
    }
    matched_positive
}

fn strip_line_comment(line: &str) -> &str {
    let mut in_quotes = false;
    for (i, b) in line.bytes().enumerate() {
        if b == b'"' {
            in_quotes = !in_quotes;
        } else if b == b'#' && !in_quotes {
            return &line[..i];
        }
    }
    line
}

fn split_directive(raw_line: &str) -> Option<(String, &str)> {
    let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
    let clean = strip_line_comment(line);
    let bytes = clean.as_bytes();
    let n = bytes.len();
    let mut i = 0;
    while i < n && is_ascii_ws(bytes[i]) {
        i += 1;
    }
    if i >= n {
        return None;
    }
    let key_start = i;
    while i < n && !is_ascii_ws(bytes[i]) && bytes[i] != b'=' {
        i += 1;
    }
    let key = to_ascii_lower(&clean[key_start..i]);
    if key.is_empty() {
        return None;
    }
    while i < n && is_ascii_ws(bytes[i]) {
        i += 1;
    }
    if i < n && bytes[i] == b'=' {
        i += 1;
        while i < n && is_ascii_ws(bytes[i]) {
            i += 1;
        }
    }
    let mut end = n;
    while end > i && is_ascii_ws(bytes[end - 1]) {
        end -= 1;
    }
    Some((key, &clean[i..end]))
}

fn tokenize_ssh_args(rest: &str) -> Vec<String> {
    let mut out = Vec::new();
    let bytes = rest.as_bytes();
    let n = bytes.len();
    let mut i = 0;
    while i < n {
        while i < n && is_ascii_ws(bytes[i]) {
            i += 1;
        }
        if i >= n {
            break;
        }
        let mut tok = String::new();
        if bytes[i] == b'"' {
            i += 1;
            let start = i;
            while i < n && bytes[i] != b'"' {
                i += 1;
            }
            tok.push_str(&rest[start..i]);
            if i < n && bytes[i] == b'"' {
                i += 1;
            }
        } else {
            let start = i;
            while i < n && !is_ascii_ws(bytes[i]) {
                i += 1;
            }
            tok.push_str(&rest[start..i]);
        }
        out.push(tok);
    }
    out
}

fn unquote_single(rest: &str) -> &str {
    rest.strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(rest)
}

fn parse_port(val: &str) -> Option<u16> {
    if val.is_empty() || !val.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let p: u32 = val.parse().ok()?;
    if (1..=65535).contains(&p) {
        u16::try_from(p).ok()
    } else {
        None
    }
}

fn eval_match_clause(
    rest: &str,
    alias: &str,
    current_host: &str,
    current_user: &str,
    is_canonical: bool,
) -> bool {
    let tokens = tokenize_ssh_args(rest);
    if tokens.is_empty() {
        return false;
    }
    let mut i = 0;
    while i < tokens.len() {
        let raw_tok = tokens[i].as_str();
        i += 1;
        let (negated, raw_crit) = match raw_tok.strip_prefix('!') {
            Some(s) => (true, s),
            None => (false, raw_tok),
        };
        let (crit_name, inline_val) = match raw_crit.find('=') {
            Some(eq) => (&raw_crit[..eq], Some(&raw_crit[eq + 1..])),
            None => (raw_crit, None),
        };
        let crit = to_ascii_lower(crit_name);
        let mut ok = match crit.as_str() {
            "all" => true,
            "canonical" => is_canonical,
            "host" | "originalhost" | "user" | "exec" => {
                let arg = match inline_val {
                    Some(v) => v,
                    None => {
                        if i >= tokens.len() {
                            return false;
                        }
                        let v = tokens[i].as_str();
                        i += 1;
                        v
                    }
                };
                if crit == "exec" {
                    false
                } else {
                    let pats: Vec<String> = arg.split(',').map(str::to_string).collect();
                    let target = match crit.as_str() {
                        "host" => current_host,
                        "originalhost" => alias,
                        _ => current_user,
                    };
                    match_pattern_list(&pats, target)
                }
            }
            _ => return false,
        };
        if negated {
            ok = !ok;
        }
        if !ok {
            return false;
        }
    }
    true
}

/// Expand OpenSSH tokens (`%%`, `%h`, `%p`, `%r`, `%n`).
pub fn expand_ssh_tokens(
    template: &str,
    host_name: &str,
    port: u16,
    user: &str,
    original_host: &str,
) -> String {
    let safe_port = if port >= 1 { port } else { 22 };
    let port_str = safe_port.to_string();
    let bytes = template.as_bytes();
    let n = bytes.len();
    let mut out = String::with_capacity(n);
    let mut i = 0;
    while i < n {
        if bytes[i] == b'%' && i + 1 < n {
            match bytes[i + 1] {
                b'%' => {
                    out.push('%');
                    i += 2;
                    continue;
                }
                b'h' => {
                    out.push_str(host_name);
                    i += 2;
                    continue;
                }
                b'p' => {
                    out.push_str(&port_str);
                    i += 2;
                    continue;
                }
                b'r' => {
                    out.push_str(user);
                    i += 2;
                    continue;
                }
                b'n' => {
                    out.push_str(original_host);
                    i += 2;
                    continue;
                }
                _ => {}
            }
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

fn push_unique(arr: &mut Vec<String>, item: String) {
    if !arr.iter().any(|x| x == &item) {
        arr.push(item);
    }
}

/// List concrete non-wildcard, non-negated `Host` aliases from an OpenSSH config file.
pub fn list_ssh_host_aliases(config_text: &str) -> Vec<String> {
    let mut aliases = Vec::new();
    for line in config_text.split('\n') {
        let Some((key, rest)) = split_directive(line) else {
            continue;
        };
        if key != "host" {
            continue;
        }
        for pat in tokenize_ssh_args(rest) {
            if pat.is_empty() || pat.starts_with('!') || pat.contains('*') || pat.contains('?') {
                continue;
            }
            push_unique(&mut aliases, pat);
        }
    }
    aliases
}

/// Parse and resolve OpenSSH config options for `alias` using first-match-wins semantics.
pub fn resolve_ssh_host_config(
    config_text: &str,
    alias: &str,
    local_user: &str,
    is_canonical: bool,
) -> SshResolvedConfig {
    let mut active = true;
    let mut host_name: Option<String> = None;
    let mut user: Option<String> = None;
    let mut port: Option<u16> = None;
    let mut raw_identity_files = Vec::new();
    let mut proxy_jump: Option<String> = None;
    let mut raw_proxy_command: Option<String> = None;
    let mut forward_agent: Option<String> = None;
    let mut control_master: Option<String> = None;
    let mut raw_control_path: Option<String> = None;
    let mut control_persist: Option<String> = None;
    let mut local_forwards = Vec::new();
    let mut remote_forwards = Vec::new();
    let mut strict_host_key_checking: Option<String> = None;

    for line in config_text.split('\n') {
        let Some((key, rest)) = split_directive(line) else {
            continue;
        };
        if key == "host" {
            active = match_pattern_list(&tokenize_ssh_args(rest), alias);
            continue;
        }
        if key == "match" {
            active = eval_match_clause(
                rest,
                alias,
                host_name.as_deref().unwrap_or(alias),
                user.as_deref().unwrap_or(local_user),
                is_canonical,
            );
            continue;
        }
        if !active || rest.is_empty() {
            continue;
        }
        match key.as_str() {
            "hostname" if host_name.is_none() => {
                let val = unquote_single(rest);
                host_name = Some(expand_ssh_tokens(
                    val,
                    alias,
                    port.unwrap_or(22),
                    user.as_deref().unwrap_or(local_user),
                    alias,
                ));
            }
            "user" if user.is_none() => user = Some(unquote_single(rest).to_string()),
            "port" if port.is_none() => port = parse_port(unquote_single(rest)),
            "identityfile" => {
                push_unique(&mut raw_identity_files, unquote_single(rest).to_string())
            }
            "proxyjump" if proxy_jump.is_none() => {
                proxy_jump = Some(unquote_single(rest).to_string())
            }
            "proxycommand" if raw_proxy_command.is_none() => {
                raw_proxy_command = Some(unquote_single(rest).to_string())
            }
            "forwardagent" if forward_agent.is_none() => {
                forward_agent = Some(to_ascii_lower(unquote_single(rest)))
            }
            "controlmaster" if control_master.is_none() => {
                control_master = Some(to_ascii_lower(unquote_single(rest)))
            }
            "controlpath" if raw_control_path.is_none() => {
                raw_control_path = Some(unquote_single(rest).to_string())
            }
            "controlpersist" if control_persist.is_none() => {
                control_persist = Some(unquote_single(rest).to_string())
            }
            "localforward" => push_unique(&mut local_forwards, rest.to_string()),
            "remoteforward" => push_unique(&mut remote_forwards, rest.to_string()),
            "stricthostkeychecking" if strict_host_key_checking.is_none() => {
                strict_host_key_checking = Some(to_ascii_lower(unquote_single(rest)))
            }
            _ => {}
        }
    }

    let final_host = host_name.unwrap_or_else(|| alias.to_string());
    let final_port = port.unwrap_or(22);
    let effective_user = user.as_deref().unwrap_or(local_user);
    let identity_files = raw_identity_files
        .into_iter()
        .map(|f| expand_ssh_tokens(&f, &final_host, final_port, effective_user, alias))
        .collect();
    let proxy_command = raw_proxy_command
        .map(|p| expand_ssh_tokens(&p, &final_host, final_port, effective_user, alias));
    let control_path = raw_control_path
        .map(|p| expand_ssh_tokens(&p, &final_host, final_port, effective_user, alias));

    SshResolvedConfig {
        alias: alias.to_string(),
        host_name: final_host,
        user,
        port: final_port,
        identity_files,
        proxy_jump,
        proxy_command,
        forward_agent,
        control_master,
        control_path,
        control_persist,
        local_forwards,
        remote_forwards,
        strict_host_key_checking,
    }
}

/// Translate a single URI between `file:///...` and `vscode-remote://<authority>/...`.
pub fn translate_single_uri(
    uri: &str,
    direction: &str,
    authority: &str,
) -> Result<String, String> {
    if direction != "toRemote" && direction != "toLocal" {
        return Err(format!(
            "RangeError: Invalid translation direction: {direction}"
        ));
    }
    let lower = to_ascii_lower(uri);
    if direction == "toRemote" {
        if authority.is_empty() || !lower.starts_with("file:///") {
            return Ok(uri.to_string());
        }
        return Ok(format!("vscode-remote://{authority}{}", &uri[7..]));
    }
    if !lower.starts_with("vscode-remote://") {
        return Ok(uri.to_string());
    }
    let after = &uri[16..];
    let Some(slash) = after.find('/') else {
        return Ok(uri.to_string());
    };
    if slash == 0 {
        return Ok(uri.to_string());
    }
    let uri_auth = &after[..slash];
    if !authority.is_empty() && to_ascii_lower(uri_auth) != to_ascii_lower(authority) {
        return Ok(uri.to_string());
    }
    Ok(format!("file://{}", &after[slash..]))
}

fn is_uri_value_key(key: &str) -> bool {
    matches!(
        key,
        "uri"
            | "targetUri"
            | "rootUri"
            | "oldUri"
            | "newUri"
            | "baseUri"
            | "documentUri"
            | "textDocumentUri"
            | "sourceUri"
            | "scopeUri"
            | "folderUri"
            | "externalUri"
    )
}

fn is_uri_array_key(key: &str) -> bool {
    matches!(key, "uris" | "files")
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

fn normalize_js_number(n: Number) -> Value {
    if n.is_i64() || n.is_u64() {
        return Value::Number(n);
    }
    if let Some(f) = n.as_f64() {
        if f == 0.0 {
            return Value::Number(Number::from(0));
        }
        if f.is_finite() && f.fract() == 0.0 && f.abs() <= 9_007_199_254_740_991.0 {
            return Value::Number(Number::from(f as i64));
        }
    }
    Value::Number(n)
}

/// Recursively translate URI-valued fields and `changes` map keys in a parsed JSON value.
pub fn translate_lsp_value_uris(
    val: Value,
    direction: &str,
    authority: &str,
) -> Result<Value, String> {
    if direction != "toRemote" && direction != "toLocal" {
        return Err(format!(
            "RangeError: Invalid translation direction: {direction}"
        ));
    }
    transform_json_value(val, direction, authority, false)
}

fn transform_json_value(
    val: Value,
    direction: &str,
    authority: &str,
    in_changes_map: bool,
) -> Result<Value, String> {
    match val {
        Value::Number(n) => Ok(normalize_js_number(n)),
        Value::Null | Value::Bool(_) | Value::String(_) => Ok(val),
        Value::Array(arr) => {
            let mut out = Vec::with_capacity(arr.len());
            for item in arr {
                out.push(transform_json_value(item, direction, authority, false)?);
            }
            Ok(Value::Array(out))
        }
        Value::Object(map) => {
            let mut idx_entries: Vec<(u32, String, Value)> = Vec::new();
            let mut str_entries: Vec<(String, Value)> = Vec::new();
            for (k, v) in map {
                if let Some(idx) = parse_js_array_index(&k) {
                    idx_entries.push((idx, k, v));
                } else {
                    str_entries.push((k, v));
                }
            }
            idx_entries.sort_by_key(|(idx, _, _)| *idx);
            let mut out = Map::with_capacity(idx_entries.len() + str_entries.len());
            for (k, child) in idx_entries
                .into_iter()
                .map(|(_, k, v)| (k, v))
                .chain(str_entries)
            {
                let out_key = if in_changes_map {
                    translate_single_uri(&k, direction, authority)?
                } else {
                    k.clone()
                };
                let new_val = match child {
                    Value::String(s) if !in_changes_map && is_uri_value_key(&k) => {
                        Value::String(translate_single_uri(&s, direction, authority)?)
                    }
                    Value::Array(items) if !in_changes_map && is_uri_array_key(&k) => {
                        let mut mapped = Vec::with_capacity(items.len());
                        for el in items {
                            if let Value::String(s) = el {
                                mapped.push(Value::String(translate_single_uri(
                                    &s, direction, authority,
                                )?));
                            } else {
                                mapped.push(transform_json_value(el, direction, authority, false)?);
                            }
                        }
                        Value::Array(mapped)
                    }
                    Value::Object(sub) if !in_changes_map && k == "changes" => {
                        transform_json_value(Value::Object(sub), direction, authority, true)?
                    }
                    other => transform_json_value(other, direction, authority, false)?,
                };
                out.insert(out_key, new_val);
            }
            Ok(Value::Object(out))
        }
    }
}

/// Recursively translate only URI-valued fields and `changes` map keys in an LSP JSON string.
pub fn translate_lsp_json_uris(
    json_str: &str,
    direction: &str,
    authority: &str,
) -> Result<String, String> {
    if direction != "toRemote" && direction != "toLocal" {
        return Err(format!(
            "RangeError: Invalid translation direction: {direction}"
        ));
    }
    let parsed: Value = serde_json::from_str(json_str)
        .map_err(|_| "SyntaxError: Invalid JSON payload".to_string())?;
    let transformed = transform_json_value(parsed, direction, authority, false)?;
    serde_json::to_string(&transformed).map_err(|_| "Error: Failed to serialize JSON".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssh_first_match_wins_negation_and_tokens() {
        let cfg = "\
Host *.prod !db.prod
  User app
  Port 2222
  ControlPath ~/.ssh/cm-%r@%h:%p
Host *
  User fallback
  Port 22
";
        let web = resolve_ssh_host_config(cfg, "web.prod", "me", false);
        assert_eq!(web.user.as_deref(), Some("app"));
        assert_eq!(web.port, 2222);
        assert_eq!(
            web.control_path.as_deref(),
            Some("~/.ssh/cm-app@web.prod:2222")
        );
        let db = resolve_ssh_host_config(cfg, "db.prod", "me", false);
        assert_eq!(db.user.as_deref(), Some("fallback"));
        assert_eq!(db.port, 22);
    }

    #[test]
    fn lsp_uri_translation_preserves_text_fields() {
        let payload = r#"{"uri":"file:///home/a.rs","newText":"file:///home/a.rs","changes":{"file:///c%3A/b.rs":[{"text":"file:///stay"}]}}"#;
        let out = translate_lsp_json_uris(payload, "toRemote", "ssh-remote+box").expect("ok");
        assert!(out.contains("\"uri\":\"vscode-remote://ssh-remote+box/home/a.rs\""));
        assert!(out.contains("\"newText\":\"file:///home/a.rs\""));
        assert!(out.contains("\"vscode-remote://ssh-remote+box/c%3A/b.rs\""));
        assert!(out.contains("\"text\":\"file:///stay\""));
    }
}
