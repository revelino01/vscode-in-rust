//! Pure-Rust symbol extractor for workspace-wide and document-level symbol indexing.

use crate::search::engine::{parse_nucleo_pattern, score_nucleo_match};
use crate::workspace::WorkspaceFolder;
use ignore::WalkBuilder;
use nucleo_matcher::{Config, Matcher as NucleoMatcher};
use regex::Regex;
use rustcode_protocols::lsp::types::{LspLocation, LspPosition, LspRange, SymbolInformation, SymbolKind};
use serde_json::Value;
use std::cmp::Reverse;
use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::sync::OnceLock;

fn cached_regex<'a>(cell: &'a OnceLock<Regex>, pattern: &str) -> &'a Regex {
    cell.get_or_init(|| Regex::new(pattern).expect("static symbol regex must compile"))
}

/// Extract symbols from source document content based on file extension and token patterns.
pub fn search_document_symbols(content: &str, file_path: &Path) -> Vec<SymbolInformation> {
    let ext = file_path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    let uri = rustcode_platform::path_to_file_uri(file_path);

    match ext.as_str() {
        "rs" => extract_rust_symbols(content, &uri),
        "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" => extract_js_ts_symbols(content, &uri),
        "py" => extract_python_symbols(content, &uri),
        "go" => extract_go_symbols(content, &uri),
        _ => Vec::new(),
    }
}

/// Search for symbols matching `query` across all workspace folders, ranked by `nucleo`.
pub fn search_workspace_symbols(
    folders: &[WorkspaceFolder],
    query: &str,
) -> Vec<SymbolInformation> {
    let trimmed = query.trim();
    let mut extracted = Vec::new();
    let collect_limit = if trimmed.is_empty() { 500 } else { 5000 };

    for folder in folders {
        if extracted.len() >= collect_limit {
            break;
        }
        walk_and_extract_symbols(&folder.path, collect_limit, &mut extracted);
    }

    if trimmed.is_empty() {
        extracted.truncate(500);
        return extracted;
    }

    let mut ranked = rank_symbols(extracted, trimmed);
    ranked.truncate(500);
    ranked
}

/// Parse a raw LSP `workspace/symbol` JSON result into [`SymbolInformation`] entries.
///
/// Supports both LSP 3.17 `SymbolInformation[]` (full `location.range`) and
/// `WorkspaceSymbol[]` (location with `uri` only, defaulting range to `0:0..0:0`).
pub fn parse_lsp_workspace_symbols(response: &Value) -> Vec<SymbolInformation> {
    let Some(items) = response.as_array() else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        if let Ok(sym) = serde_json::from_value::<SymbolInformation>(item.clone()) {
            out.push(sym);
            continue;
        }
        // Fallback for LSP 3.17 WorkspaceSymbol where `location` only contains `uri`.
        let Some(name) = item.get("name").and_then(Value::as_str).filter(|s| !s.is_empty()) else {
            continue;
        };
        let Some(uri) = item
            .get("location")
            .and_then(|loc| loc.get("uri"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let kind: SymbolKind = item
            .get("kind")
            .cloned()
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or(SymbolKind::Function);
        let range = item
            .get("location")
            .and_then(|loc| loc.get("range"))
            .cloned()
            .and_then(|v| serde_json::from_value::<LspRange>(v).ok())
            .unwrap_or_else(|| LspRange::new(LspPosition::new(0, 0), LspPosition::new(0, 0)));
        let container_name = item
            .get("containerName")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let deprecated = item.get("deprecated").and_then(Value::as_bool);
        let tags = item
            .get("tags")
            .cloned()
            .and_then(|v| serde_json::from_value(v).ok());
        out.push(SymbolInformation {
            name: name.to_string(),
            kind,
            tags,
            deprecated,
            location: LspLocation {
                uri: uri.to_string(),
                range,
            },
            container_name,
        });
    }
    out
}

fn symbol_dedup_key(sym: &SymbolInformation) -> (String, String, u32) {
    let norm_uri = if rustcode_platform::is_file_uri(&sym.location.uri) {
        rustcode_platform::file_uri_to_path(&sym.location.uri)
            .to_string_lossy()
            .replace('\\', "/")
            .to_ascii_lowercase()
    } else {
        sym.location.uri.to_ascii_lowercase()
    };
    (norm_uri, sym.name.clone(), sym.location.range.start.line)
}

/// Merge live LSP `workspace/symbol` responses with locally extracted workspace symbols,
/// deduplicating overlapping definitions (preferring LSP metadata) and ranking via `nucleo`.
pub fn merge_and_rank_workspace_symbols(
    lsp_symbols: Vec<SymbolInformation>,
    local_symbols: Vec<SymbolInformation>,
    query: &str,
    max_results: usize,
) -> Vec<SymbolInformation> {
    if max_results == 0 {
        return Vec::new();
    }

    let mut seen: HashSet<(String, String, u32)> = HashSet::new();
    // Track (is_lsp, symbol) so LSP symbols receive a deterministic quality bonus.
    let mut merged: Vec<(bool, SymbolInformation)> =
        Vec::with_capacity(lsp_symbols.len() + local_symbols.len());

    for sym in lsp_symbols {
        if seen.insert(symbol_dedup_key(&sym)) {
            merged.push((true, sym));
        }
    }
    for sym in local_symbols {
        if seen.insert(symbol_dedup_key(&sym)) {
            merged.push((false, sym));
        }
    }

    let trimmed = query.trim();
    if trimmed.is_empty() {
        return merged
            .into_iter()
            .take(max_results)
            .map(|(_, s)| s)
            .collect();
    }

    let mut matcher = NucleoMatcher::new(Config::DEFAULT);
    let pattern = parse_nucleo_pattern(trimmed);
    let mut buf = Vec::new();
    let mut indices = Vec::new();
    let mut scored: Vec<(u32, bool, usize, SymbolInformation)> = Vec::new();

    for (idx, (is_lsp, sym)) in merged.into_iter().enumerate() {
        let name_score = score_nucleo_match(
            &pattern,
            trimmed,
            &sym.name,
            &mut matcher,
            &mut buf,
            &mut indices,
        );
        let full_score = sym.container_name.as_ref().and_then(|c| {
            let qualified = format!("{c}::{}", sym.name);
            score_nucleo_match(
                &pattern,
                trimmed,
                &qualified,
                &mut matcher,
                &mut buf,
                &mut indices,
            )
        });
        let combined = match (name_score, full_score) {
            (Some(ns), Some(fs)) => Some(ns.saturating_add(16).max(fs)),
            (Some(ns), None) => Some(ns.saturating_add(16)),
            (None, Some(fs)) => Some(fs),
            (None, None) => None,
        };
        if let Some(score) = combined {
            // Slight preference for live LSP semantic symbols on ties/close scores
            let boosted = if is_lsp { score.saturating_add(8) } else { score };
            scored.push((boosted, is_lsp, idx, sym));
        }
    }

    scored.sort_by(|a, b| {
        Reverse(a.0)
            .cmp(&Reverse(b.0))
            .then_with(|| Reverse(a.1).cmp(&Reverse(b.1)))
            .then_with(|| a.3.name.len().cmp(&b.3.name.len()))
            .then_with(|| a.2.cmp(&b.2))
    });
    scored
        .into_iter()
        .take(max_results)
        .map(|(_, _, _, sym)| sym)
        .collect()
}

/// Search workspace symbols combining live LSP `workspace/symbol` responses with local extraction.
pub fn search_workspace_symbols_with_lsp(
    folders: &[WorkspaceFolder],
    query: &str,
    lsp_symbols: &[SymbolInformation],
) -> Vec<SymbolInformation> {
    let trimmed = query.trim();
    let collect_limit = if trimmed.is_empty() { 500 } else { 5000 };
    let mut local = Vec::new();
    for folder in folders {
        if local.len() >= collect_limit {
            break;
        }
        walk_and_extract_symbols(&folder.path, collect_limit, &mut local);
    }
    merge_and_rank_workspace_symbols(lsp_symbols.to_vec(), local, query, 500)
}

/// Filter and rank symbols using `nucleo-matcher`. Empty queries preserve original order.
pub fn rank_symbols(symbols: Vec<SymbolInformation>, query: &str) -> Vec<SymbolInformation> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return symbols;
    }

    let mut matcher = NucleoMatcher::new(Config::DEFAULT);
    let pattern = parse_nucleo_pattern(trimmed);
    let mut buf = Vec::new();
    let mut indices = Vec::new();
    let mut scored: Vec<(u32, usize, SymbolInformation)> = Vec::new();

    for (idx, sym) in symbols.into_iter().enumerate() {
        let name_score = score_nucleo_match(
            &pattern,
            trimmed,
            &sym.name,
            &mut matcher,
            &mut buf,
            &mut indices,
        );
        let full_score = sym.container_name.as_ref().and_then(|c| {
            let qualified = format!("{c}::{}", sym.name);
            score_nucleo_match(
                &pattern,
                trimmed,
                &qualified,
                &mut matcher,
                &mut buf,
                &mut indices,
            )
        });
        let combined = match (name_score, full_score) {
            (Some(ns), Some(fs)) => Some(ns.saturating_add(16).max(fs)),
            (Some(ns), None) => Some(ns.saturating_add(16)),
            (None, Some(fs)) => Some(fs),
            (None, None) => None,
        };
        if let Some(score) = combined {
            scored.push((score, idx, sym));
        }
    }

    scored.sort_by(|a, b| {
        Reverse(a.0)
            .cmp(&Reverse(b.0))
            .then_with(|| a.2.name.len().cmp(&b.2.name.len()))
            .then_with(|| a.1.cmp(&b.1))
    });
    scored.into_iter().map(|(_, _, sym)| sym).collect()
}

fn walk_and_extract_symbols(
    dir: &Path,
    limit: usize,
    symbols: &mut Vec<SymbolInformation>,
) {
    let walker = WalkBuilder::new(dir)
        .hidden(true)
        .git_ignore(true)
        .git_global(false)
        .git_exclude(true)
        .require_git(false)
        .parents(false)
        .build();

    for entry in walker.flatten() {
        if symbols.len() >= limit {
            break;
        }
        if !entry.file_type().is_some_and(|ft| ft.is_file()) {
            continue;
        }
        let path = entry.path();
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if matches!(
            ext.as_str(),
            "rs" | "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" | "py" | "go"
        ) {
            if let Ok(content) = fs::read_to_string(path) {
                for s in search_document_symbols(&content, path) {
                    symbols.push(s);
                    if symbols.len() >= limit {
                        break;
                    }
                }
            }
        }
    }
}

#[inline]
fn strip_keyword_ws<'a>(s: &'a str, kw: &str) -> Option<&'a str> {
    let rest = s.strip_prefix(kw)?;
    let trimmed = rest.trim_start();
    (trimmed.len() < rest.len()).then_some(trimmed)
}

#[inline]
fn take_word_ident(s: &str) -> Option<&str> {
    let end = s
        .char_indices()
        .find(|&(_, ch)| !(ch.is_alphanumeric() || ch == '_'))
        .map_or(s.len(), |(idx, _)| idx);
    (end > 0).then_some(&s[..end])
}

#[inline]
fn strip_rust_visibility(s: &str) -> &str {
    let Some(after_pub) = s.strip_prefix("pub") else {
        return s;
    };
    let ws = after_pub.trim_start();
    if let Some(after_lparen) = ws.strip_prefix('(') {
        if let Some(close) = after_lparen.find(')') {
            let after_vis = &after_lparen[close + 1..];
            let trimmed = after_vis.trim_start();
            if trimmed.len() < after_vis.len() {
                return trimmed;
            }
        }
        return s;
    }
    if ws.len() < after_pub.len() {
        ws
    } else {
        s
    }
}

fn extract_rust_symbols(content: &str, uri: &str) -> Vec<SymbolInformation> {
    static IMPL_RE: OnceLock<Regex> = OnceLock::new();

    let mut symbols = Vec::new();
    let mut current_container: Option<String> = None;

    for (line_idx, line) in content.lines().enumerate() {
        let trimmed = line.trim_start();
        let line_num = line_idx as u32;

        if trimmed.starts_with("impl") {
            let impl_re = cached_regex(
                &IMPL_RE,
                r"^\s*impl(?:<[^>]*>)?\s+(?:[\w:]+\s+for\s+)?(\w+)",
            );
            if let Some(caps) = impl_re.captures(trimmed) {
                current_container = Some(caps[1].to_string());
            }
        }

        let first_byte = trimmed.as_bytes().first().copied();
        if matches!(
            first_byte,
            Some(b'p' | b'a' | b'c' | b'u' | b'f' | b's' | b'e' | b't' | b'm')
        ) {
            let after_vis = strip_rust_visibility(trimmed);
            let mut fn_head = after_vis;
            if let Some(r) = strip_keyword_ws(fn_head, "async") {
                fn_head = r;
            }
            if let Some(r) = strip_keyword_ws(fn_head, "const") {
                fn_head = r;
            }
            if let Some(r) = strip_keyword_ws(fn_head, "unsafe") {
                fn_head = r;
            }
            if let Some(name) = strip_keyword_ws(fn_head, "fn").and_then(take_word_ident) {
                let kind = if current_container.is_some() {
                    SymbolKind::Method
                } else {
                    SymbolKind::Function
                };
                symbols.push(make_symbol(
                    name,
                    kind,
                    uri,
                    line_num,
                    line,
                    current_container.clone(),
                ));
            } else if let Some(name) = strip_keyword_ws(after_vis, "struct").and_then(take_word_ident)
            {
                current_container = Some(name.to_string());
                symbols.push(make_symbol(name, SymbolKind::Struct, uri, line_num, line, None));
            } else if let Some(name) = strip_keyword_ws(after_vis, "enum").and_then(take_word_ident)
            {
                symbols.push(make_symbol(name, SymbolKind::Enum, uri, line_num, line, None));
            } else if let Some(name) = strip_keyword_ws(after_vis, "trait").and_then(take_word_ident)
            {
                symbols.push(make_symbol(
                    name,
                    SymbolKind::Interface,
                    uri,
                    line_num,
                    line,
                    None,
                ));
            } else if let Some(name) = strip_keyword_ws(after_vis, "type").and_then(take_word_ident)
            {
                symbols.push(make_symbol(
                    name,
                    SymbolKind::TypeParameter,
                    uri,
                    line_num,
                    line,
                    None,
                ));
            } else if let Some(name) = strip_keyword_ws(after_vis, "const").and_then(take_word_ident)
            {
                symbols.push(make_symbol(
                    name,
                    SymbolKind::Constant,
                    uri,
                    line_num,
                    line,
                    None,
                ));
            } else if let Some(name) = strip_keyword_ws(after_vis, "mod").and_then(take_word_ident)
            {
                symbols.push(make_symbol(name, SymbolKind::Module, uri, line_num, line, None));
            }
        }

        if current_container.is_some() && line.contains('}') && !line.contains('{') {
            current_container = None;
        }
    }

    symbols
}

fn extract_js_ts_symbols(content: &str, uri: &str) -> Vec<SymbolInformation> {
    static FN_RE: OnceLock<Regex> = OnceLock::new();
    static CLASS_RE: OnceLock<Regex> = OnceLock::new();
    static INTERFACE_RE: OnceLock<Regex> = OnceLock::new();
    static TYPE_RE: OnceLock<Regex> = OnceLock::new();
    static ENUM_RE: OnceLock<Regex> = OnceLock::new();
    static CONST_FN_RE: OnceLock<Regex> = OnceLock::new();

    let mut symbols = Vec::new();
    let fn_re = cached_regex(
        &FN_RE,
        r"^\s*(?:export\s+)?(?:async\s+)?function\s+([\w$]+)",
    );
    let class_re = cached_regex(
        &CLASS_RE,
        r"^\s*(?:export\s+)?(?:default\s+)?class\s+([\w$]+)",
    );
    let interface_re = cached_regex(&INTERFACE_RE, r"^\s*(?:export\s+)?interface\s+([\w$]+)");
    let type_re = cached_regex(&TYPE_RE, r"^\s*(?:export\s+)?type\s+([\w$]+)");
    let enum_re = cached_regex(&ENUM_RE, r"^\s*(?:export\s+)?enum\s+([\w$]+)");
    let const_fn_re = cached_regex(
        &CONST_FN_RE,
        r"^\s*(?:export\s+)?(?:const|let|var)\s+([\w$]+)\s*=\s*(?:async\s*)?(?:\([^)]*\)|[\w$]+)\s*=>",
    );

    let mut current_class: Option<String> = None;

    for (line_idx, line) in content.lines().enumerate() {
        let line_num = line_idx as u32;

        if let Some(caps) = class_re.captures(line) {
            let name = &caps[1];
            current_class = Some(name.to_string());
            symbols.push(make_symbol(name, SymbolKind::Class, uri, line_num, line, None));
        } else if let Some(caps) = interface_re.captures(line) {
            let name = &caps[1];
            symbols.push(make_symbol(name, SymbolKind::Interface, uri, line_num, line, None));
        } else if let Some(caps) = type_re.captures(line) {
            let name = &caps[1];
            symbols.push(make_symbol(name, SymbolKind::TypeParameter, uri, line_num, line, None));
        } else if let Some(caps) = enum_re.captures(line) {
            let name = &caps[1];
            symbols.push(make_symbol(name, SymbolKind::Enum, uri, line_num, line, None));
        } else if let Some(caps) = fn_re.captures(line) {
            let name = &caps[1];
            symbols.push(make_symbol(name, SymbolKind::Function, uri, line_num, line, current_class.clone()));
        } else if let Some(caps) = const_fn_re.captures(line) {
            let name = &caps[1];
            symbols.push(make_symbol(name, SymbolKind::Function, uri, line_num, line, current_class.clone()));
        }

        if line.contains('}') && current_class.is_some() && !line.contains('{') {
            current_class = None;
        }
    }

    symbols
}

fn extract_python_symbols(content: &str, uri: &str) -> Vec<SymbolInformation> {
    static DEF_RE: OnceLock<Regex> = OnceLock::new();
    static CLASS_RE: OnceLock<Regex> = OnceLock::new();

    let mut symbols = Vec::new();
    let def_re = cached_regex(&DEF_RE, r"^\s*(?:async\s+)?def\s+(\w+)");
    let class_re = cached_regex(&CLASS_RE, r"^\s*class\s+(\w+)");

    let mut current_class: Option<String> = None;

    for (line_idx, line) in content.lines().enumerate() {
        let line_num = line_idx as u32;

        if let Some(caps) = class_re.captures(line) {
            let name = &caps[1];
            current_class = Some(name.to_string());
            symbols.push(make_symbol(name, SymbolKind::Class, uri, line_num, line, None));
        } else if let Some(caps) = def_re.captures(line) {
            let name = &caps[1];
            let kind = if line.starts_with("    ") && current_class.is_some() {
                SymbolKind::Method
            } else {
                SymbolKind::Function
            };
            symbols.push(make_symbol(name, kind, uri, line_num, line, current_class.clone()));
        }

        if !line.starts_with(' ') && !line.is_empty() && !line.starts_with("class ") {
            current_class = None;
        }
    }

    symbols
}

fn extract_go_symbols(content: &str, uri: &str) -> Vec<SymbolInformation> {
    static FN_RE: OnceLock<Regex> = OnceLock::new();
    static TYPE_RE: OnceLock<Regex> = OnceLock::new();

    let mut symbols = Vec::new();
    let fn_re = cached_regex(&FN_RE, r"^\s*func\s+(?:\([^)]*\)\s+)?(\w+)");
    let type_re = cached_regex(&TYPE_RE, r"^\s*type\s+(\w+)\s+(struct|interface)");

    for (line_idx, line) in content.lines().enumerate() {
        let line_num = line_idx as u32;
        if let Some(caps) = fn_re.captures(line) {
            let name = &caps[1];
            symbols.push(make_symbol(name, SymbolKind::Function, uri, line_num, line, None));
        } else if let Some(caps) = type_re.captures(line) {
            let name = &caps[1];
            let kind = if &caps[2] == "struct" {
                SymbolKind::Struct
            } else {
                SymbolKind::Interface
            };
            symbols.push(make_symbol(name, kind, uri, line_num, line, None));
        }
    }

    symbols
}

fn make_symbol(
    name: &str,
    kind: SymbolKind,
    uri: &str,
    line_num: u32,
    line: &str,
    container_name: Option<String>,
) -> SymbolInformation {
    let start_char = line.find(name).unwrap_or(0) as u32;
    let end_char = start_char + name.len() as u32;

    SymbolInformation {
        name: name.to_string(),
        kind,
        tags: None,
        deprecated: None,
        location: LspLocation {
            uri: uri.to_string(),
            range: LspRange::new(
                LspPosition::new(line_num, start_char),
                LspPosition::new(line_num, end_char),
            ),
        },
        container_name,
    }
}

/// The last line (inclusive) of each symbol's body, in the order of `symbols`.
///
/// The extractors above only know the line a symbol is declared on. Breadcrumbs need the
/// whole range, as VS Code's document symbols give it, so that a line after a class or
/// function is not shown as inside it. Python bodies end where indentation returns to the
/// symbol's level; other languages end at the brace that closes the first block.
pub fn document_symbol_end_lines(
    content: &str,
    file_path: &Path,
    symbols: &[SymbolInformation],
) -> Vec<usize> {
    let lines: Vec<&str> = content.lines().collect();
    let is_python = file_path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("py"));
    symbols
        .iter()
        .map(|sym| {
            let start = sym.location.range.start.line as usize;
            if start >= lines.len() {
                start
            } else if is_python {
                indented_block_end(&lines, start)
            } else {
                braced_block_end(&lines, start)
            }
        })
        .collect()
}

fn indent_width(line: &str) -> usize {
    line.chars()
        .take_while(|c| c.is_whitespace())
        .map(|c| if c == '\t' { 4 } else { 1 })
        .sum()
}

fn indented_block_end(lines: &[&str], start: usize) -> usize {
    let base = indent_width(lines[start]);
    let mut end = start;
    for (idx, line) in lines.iter().enumerate().skip(start + 1) {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        // A closing bracket at the def's level still belongs to a multi-line signature.
        if indent_width(line) <= base && !trimmed.starts_with([')', ']', '}']) {
            break;
        }
        end = idx;
    }
    end
}

fn braced_block_end(lines: &[&str], start: usize) -> usize {
    let mut depth = 0usize;
    let mut opened = false;
    for (idx, line) in lines.iter().enumerate().skip(start) {
        let mut chars = line.chars().peekable();
        let mut in_string: Option<char> = None;
        while let Some(c) = chars.next() {
            if let Some(quote) = in_string {
                if c == '\\' {
                    chars.next();
                } else if c == quote {
                    in_string = None;
                }
                continue;
            }
            match c {
                '/' if chars.peek() == Some(&'/') => break,
                '"' | '`' => in_string = Some(c),
                // Character literals such as '{'; a Rust lifetime like 'a is left alone.
                '\'' => {
                    let rest: Vec<char> = chars.clone().take(12).collect();
                    let literal_len = match rest.as_slice() {
                        // '\u{7b}'
                        ['\\', 'u', '{', tail @ ..] => tail
                            .iter()
                            .position(|&c| c == '}')
                            .filter(|&p| tail.get(p + 1) == Some(&'\''))
                            .map(|p| p + 5),
                        // '\'' or '\n'
                        ['\\', _, '\'', ..] => Some(3),
                        // '{'
                        [_, '\'', ..] => Some(2),
                        _ => None,
                    };
                    for _ in 0..literal_len.unwrap_or(0) {
                        chars.next();
                    }
                }
                '{' => {
                    depth += 1;
                    opened = true;
                }
                '}' => {
                    depth = depth.saturating_sub(1);
                    if opened && depth == 0 {
                        return idx;
                    }
                }
                ';' if !opened && depth == 0 => return idx,
                _ => {}
            }
        }
    }
    if opened {
        lines.len().saturating_sub(1)
    } else {
        start
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_document_symbol_end_lines_follow_indentation_and_braces() {
        let py = "class Counter:\n    def bump(self):\n        self.n += 1\n\n    def reset(self):\n        self.n = 0\n\n\ndef main():\n    c = Counter()\n\nprint(1)\n";
        let path = Path::new("/w/app.py");
        let syms = search_document_symbols(py, path);
        let ends = document_symbol_end_lines(py, path, &syms);
        let by_name: Vec<(&str, usize)> =
            syms.iter().map(|s| s.name.as_str()).zip(ends).collect();
        assert_eq!(
            by_name,
            vec![("Counter", 5), ("bump", 2), ("reset", 5), ("main", 9)]
        );

        let rs = "fn a() {\n    let s = \"}\";\n    let c = '{';\n    let q = '\\'';\n    let u = '\\u{7b}';\n}\n\nstruct Unit;\nfn b<'x>(v: &'x str) {\n}\n";
        let path = Path::new("/w/lib.rs");
        let syms = search_document_symbols(rs, path);
        let ends = document_symbol_end_lines(rs, path, &syms);
        let by_name: Vec<(&str, usize)> =
            syms.iter().map(|s| s.name.as_str()).zip(ends).collect();
        assert_eq!(by_name, vec![("a", 5), ("Unit", 7), ("b", 9)]);
    }

    #[test]
    fn test_rust_symbol_extraction() {
        let src = r#"
            pub mod parser;
            pub const MAX_SIZE: usize = 1024;
            pub struct Engine {
                id: u32,
            }
            pub enum State {
                Active,
                Idle,
            }
            pub trait Service {
                fn run(&self);
            }
            impl Engine {
                pub fn start(&self) {}
            }
            fn helper() {}
        "#;

        let symbols = extract_rust_symbols(src, "file:///workspace/engine.rs");
        let names: Vec<&str> = symbols.iter().map(|s| s.name.as_str()).collect();

        assert!(names.contains(&"parser"));
        assert!(names.contains(&"MAX_SIZE"));
        assert!(names.contains(&"Engine"));
        assert!(names.contains(&"State"));
        assert!(names.contains(&"Service"));
        assert!(names.contains(&"start"));
        assert!(names.contains(&"helper"));

        let start_sym = symbols.iter().find(|s| s.name == "start").unwrap();
        assert_eq!(start_sym.kind, SymbolKind::Method);
        assert_eq!(start_sym.container_name.as_deref(), Some("Engine"));
    }

    #[test]
    fn test_js_ts_and_python_symbol_extraction() {
        let ts_src = r#"
            export interface User { id: string; }
            export class AuthManager {
                login() {}
            }
            export const logout = () => {};
            function checkStatus() {}
        "#;
        let ts_syms = extract_js_ts_symbols(ts_src, "file:///workspace/auth.ts");
        let ts_names: Vec<&str> = ts_syms.iter().map(|s| s.name.as_str()).collect();
        assert!(ts_names.contains(&"User"));
        assert!(ts_names.contains(&"AuthManager"));
        assert!(ts_names.contains(&"logout"));
        assert!(ts_names.contains(&"checkStatus"));

        let py_src = r#"
class DataProcessor:
    def process(self):
        pass

def top_level_func():
    pass
        "#;
        let py_syms = extract_python_symbols(py_src, "file:///workspace/proc.py");
        let py_names: Vec<&str> = py_syms.iter().map(|s| s.name.as_str()).collect();
        assert!(py_names.contains(&"DataProcessor"));
        assert!(py_names.contains(&"process"));
        assert!(py_names.contains(&"top_level_func"));
    }

    #[test]
    fn test_unicode_symbol_extraction() {
        // 1. Rust Unicode identifiers (German umlauts, accented characters)
        let rs_src = r#"
            pub struct ÜberManager;
            pub trait Prüfer {
                fn prüfen(&self);
            }
            impl Prüfer for ÜberManager {
                fn prüfen(&self) {}
            }
            pub fn berechne_größe() -> usize { 42 }
        "#;
        let rs_syms = search_document_symbols(rs_src, Path::new("test.rs"));
        assert!(
            rs_syms.iter().any(|s| s.name == "ÜberManager" && s.kind == SymbolKind::Struct),
            "ÜberManager not found in Rust symbols"
        );
        assert!(
            rs_syms.iter().any(|s| s.name == "Prüfer" && s.kind == SymbolKind::Interface),
            "Prüfer not found in Rust symbols"
        );
        assert!(
            rs_syms.iter().any(|s| s.name == "berechne_größe" && s.kind == SymbolKind::Function),
            "berechne_größe not found or truncated in Rust symbols"
        );
        let prufen_method = rs_syms
            .iter()
            .find(|s| s.name == "prüfen" && s.kind == SymbolKind::Method)
            .expect("prüfen method with ÜberManager container");
        assert_eq!(prufen_method.container_name.as_deref(), Some("ÜberManager"));

        // 2. JavaScript / TypeScript Unicode & $ identifiers
        let ts_src = r#"
            export class CaféRésumé {}
            export function créerSession() {}
            export const $zahlen_über = () => {};
        "#;
        let ts_syms = search_document_symbols(ts_src, Path::new("service.ts"));
        assert!(
            ts_syms.iter().any(|s| s.name == "CaféRésumé" && s.kind == SymbolKind::Class),
            "CaféRésumé not found or truncated"
        );
        assert!(
            ts_syms.iter().any(|s| s.name == "créerSession" && s.kind == SymbolKind::Function),
            "créerSession not found or truncated"
        );
        assert!(
            ts_syms.iter().any(|s| s.name == "$zahlen_über" && s.kind == SymbolKind::Function),
            "$zahlen_über not found or truncated"
        );

        // 3. Python CJK & accented identifiers
        let py_src = r#"
class ユーザーマネージャー:
    def 認証する(self):
        pass

def 用户登录():
    pass
"#;
        let py_syms = search_document_symbols(py_src, Path::new("auth.py"));
        assert!(
            py_syms.iter().any(|s| s.name == "ユーザーマネージャー" && s.kind == SymbolKind::Class),
            "ユーザーマネージャー class not found"
        );
        assert!(
            py_syms.iter().any(|s| s.name == "認証する" && s.kind == SymbolKind::Method),
            "認証する method not found"
        );
        assert!(
            py_syms.iter().any(|s| s.name == "用户登录" && s.kind == SymbolKind::Function),
            "用户登录 function not found"
        );

        // 4. Go Unicode symbols
        let go_src = r#"
func PrüfenAktion() {}
type ÜberService struct {}
"#;
        let go_syms = search_document_symbols(go_src, Path::new("service.go"));
        assert!(
            go_syms.iter().any(|s| s.name == "PrüfenAktion" && s.kind == SymbolKind::Function),
            "PrüfenAktion not found in Go symbols"
        );
        assert!(
            go_syms.iter().any(|s| s.name == "ÜberService" && s.kind == SymbolKind::Struct),
            "ÜberService not found in Go symbols"
        );

        // 5. Workspace symbol search across folders
        let temp_dir = std::env::temp_dir().join(format!("rustcode_sym_test_{}", uuid::Uuid::new_v4()));
        let folder_a = temp_dir.join("folder_a");
        let folder_b = temp_dir.join("folder_b");
        fs::create_dir_all(&folder_a).unwrap();
        fs::create_dir_all(&folder_b).unwrap();

        fs::write(folder_a.join("service.rs"), rs_src).unwrap();
        fs::write(folder_a.join("service.ts"), ts_src).unwrap();
        fs::write(folder_b.join("auth.py"), py_src).unwrap();
        fs::write(folder_b.join("service.go"), go_src).unwrap();

        let folders = vec![
            WorkspaceFolder::new(folder_a, Some("FolderA".to_string()), 0),
            WorkspaceFolder::new(folder_b, Some("FolderB".to_string()), 1),
        ];

        let test_queries = [
            ("größe", "berechne_größe"),
            ("Über", "ÜberManager"),
            ("prüfen", "prüfen"),
            ("Café", "CaféRésumé"),
            ("créer", "créerSession"),
            ("用户", "用户登录"),
            ("ユーザー", "ユーザーマネージャー"),
        ];

        for (query, expected_name) in test_queries {
            let results = search_workspace_symbols(&folders, query);
            assert!(
                results.iter().any(|s| s.name == expected_name),
                "Expected search_workspace_symbols to find '{}' for query '{}', found: {:?}",
                expected_name,
                query,
                results.iter().map(|s| &s.name).collect::<Vec<_>>()
            );
        }

        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_workspace_symbols_nucleo_ranking_and_gitignore() {
        let temp_dir =
            std::env::temp_dir().join(format!("rustcode_sym_nucleo_{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&temp_dir).unwrap();
        fs::write(temp_dir.join(".gitignore"), "ignored.rs\n").unwrap();
        fs::write(
            temp_dir.join("ignored.rs"),
            "pub fn parse_ignored() {}\n",
        )
        .unwrap();
        fs::write(
            temp_dir.join("lib.rs"),
            r#"
pub fn p_a_r_s_e_scattered() {}
pub fn runParseQuery() {}
pub fn parse_query() {}
"#,
        )
        .unwrap();

        let folders = vec![WorkspaceFolder::new(
            temp_dir.clone(),
            Some("Root".to_string()),
            0,
        )];

        // Ignored file symbols are excluded; empty query preserves document order
        let all = search_workspace_symbols(&folders, "");
        let all_names: Vec<&str> = all.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(
            all_names,
            vec!["p_a_r_s_e_scattered", "runParseQuery", "parse_query"]
        );

        // Nucleo ranks exact prefix > camelCase boundary > scattered
        let ranked = search_workspace_symbols(&folders, "parse");
        let ranked_names: Vec<&str> = ranked.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(
            ranked_names,
            vec!["parse_query", "runParseQuery", "p_a_r_s_e_scattered"]
        );

        // Adversarial Unicode/symbol queries never panic
        for q in ["!", "^", "$", "'", "🚀", "std::foo()", "   "] {
            let _ = search_workspace_symbols(&folders, q);
        }

        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_lsp_workspace_symbol_ingestion_dedup_and_ranking() {
        let raw_response = serde_json::json!([
            {
                "name": "AuthService",
                "kind": 5,
                "containerName": "auth::core",
                "location": {
                    "uri": "file:///workspace/src/auth.rs",
                    "range": {
                        "start": { "line": 10, "character": 0 },
                        "end": { "line": 10, "character": 11 }
                    }
                }
            },
            {
                "name": "AuthToken",
                "kind": 23,
                "location": {
                    "uri": "file:///workspace/src/token.rs"
                }
            }
        ]);

        let parsed = parse_lsp_workspace_symbols(&raw_response);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].name, "AuthService");
        assert_eq!(parsed[0].kind, SymbolKind::Class);
        assert_eq!(parsed[0].container_name.as_deref(), Some("auth::core"));
        assert_eq!(parsed[1].name, "AuthToken");
        assert_eq!(parsed[1].kind, SymbolKind::Struct);
        assert_eq!(parsed[1].location.range.start.line, 0);

        // Null response returns empty gracefully
        assert!(parse_lsp_workspace_symbols(&Value::Null).is_empty());

        // Merge with local symbols: duplicate AuthService at line 10 deduplicates, keeping LSP entry
        let local = vec![
            SymbolInformation {
                name: "AuthService".to_string(),
                kind: SymbolKind::Struct,
                tags: None,
                deprecated: None,
                location: LspLocation {
                    uri: "file:///workspace/src/auth.rs".to_string(),
                    range: LspRange::new(LspPosition::new(10, 0), LspPosition::new(10, 11)),
                },
                container_name: None,
            },
            SymbolInformation {
                name: "auth_helper".to_string(),
                kind: SymbolKind::Function,
                tags: None,
                deprecated: None,
                location: LspLocation {
                    uri: "file:///workspace/src/util.rs".to_string(),
                    range: LspRange::new(LspPosition::new(3, 0), LspPosition::new(3, 11)),
                },
                container_name: None,
            },
        ];

        let merged = merge_and_rank_workspace_symbols(parsed, local, "Auth", 10);
        assert_eq!(merged.len(), 3);
        let svc = merged.iter().find(|s| s.name == "AuthService").unwrap();
        // LSP entry won deduplication over local entry
        assert_eq!(svc.container_name.as_deref(), Some("auth::core"));
        assert_eq!(svc.kind, SymbolKind::Class);
    }
}
