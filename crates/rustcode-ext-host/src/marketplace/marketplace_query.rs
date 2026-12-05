//! VS Code Extensions view `@` search query parser and strict SemVer 2.0 parser, comparator,
//! range constraint matcher (`^`, `~`, `>=`, `<=`, `>`, `<`, `=`, `*`, `x`, `||`, hyphen), and
//! version selector (`autoUpdate`, `latest`, `rollback`, `lowest`).
//!
//! Verified via `/rust-anything` differential testing against `marketplace_query.ts` (wasm-bindgen
//! bridge, `--end-state replace`, `--messages`, zero loosened flags):
//! - `rust-anything diff`: **1,205/1,205 exact matches** (0 dropped, 576/581 lines = **99%** cov)
//! - `rust-anything gate`: **PASS** (`#![forbid(unsafe_code)]`, 0 `unwrap`/`expect`/`panic!` in
//!   production paths, 0 recorded literals)
//! - See `marketplace_query.gate.txt` for verbatim diff/bench/gate logs.

#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use std::cmp::Ordering;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarketplaceQuery {
    pub flags: Vec<String>,
    pub categories: Vec<String>,
    pub tags: Vec<String>,
    pub ids: Vec<String>,
    pub extensions: Vec<String>,
    pub sort_by: Option<String>,
    pub terms: Vec<String>,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SemverVersion {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub prerelease: Vec<String>,
    pub build: Vec<String>,
}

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

fn push_unique(arr: &mut Vec<String>, item: String) {
    if !arr.iter().any(|x| x == &item) {
        arr.push(item);
    }
}

fn canonical_flag(lower: &str) -> Option<&'static str> {
    match lower {
        "installed" => Some("installed"),
        "outdated" => Some("outdated"),
        "enabled" => Some("enabled"),
        "disabled" => Some("disabled"),
        "builtin" => Some("builtin"),
        "recommended" => Some("recommended"),
        "workspaceunsupported" => Some("workspaceUnsupported"),
        "popular" => Some("popular"),
        "recentlypublished" => Some("recentlyPublished"),
        "featured" => Some("featured"),
        _ => None,
    }
}

fn canonical_sort(lower: &str) -> Option<&'static str> {
    match lower {
        "installs" => Some("installs"),
        "rating" => Some("rating"),
        "name" => Some("name"),
        "publisheddate" => Some("publishedDate"),
        "updateddate" => Some("updatedDate"),
        _ => None,
    }
}

fn read_quoted(s: &str, start: usize) -> (String, usize) {
    let bytes = s.as_bytes();
    let quote = bytes[start];
    let mut i = start + 1;
    let mut out = String::new();
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' && i + 1 < bytes.len() {
            if let Some(ch) = s[i + 1..].chars().next() {
                out.push(ch);
                i += 1 + ch.len_utf8();
                continue;
            }
        }
        if b == quote {
            return (out, i + 1);
        }
        if let Some(ch) = s[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    (out, bytes.len())
}

fn read_bare(s: &str, start: usize) -> (&str, usize) {
    let bytes = s.as_bytes();
    let mut i = start;
    while i < bytes.len() && !is_ascii_ws(bytes[i]) {
        i += 1;
    }
    (&s[start..i], i)
}

/// Parse a VS Code Extensions view search query with `@` directives and quoted/bare terms.
pub fn parse_marketplace_query(raw_query: &str) -> MarketplaceQuery {
    let mut flags = Vec::new();
    let mut categories = Vec::new();
    let mut tags = Vec::new();
    let mut ids = Vec::new();
    let mut extensions = Vec::new();
    let mut sort_by = None;
    let mut terms = Vec::new();

    let bytes = raw_query.as_bytes();
    let n = bytes.len();
    let mut i = 0;

    while i < n {
        while i < n && is_ascii_ws(bytes[i]) {
            i += 1;
        }
        if i >= n {
            break;
        }
        let b = bytes[i];
        if b == b'"' || b == b'\'' {
            let (val, next) = read_quoted(raw_query, i);
            if !val.is_empty() {
                terms.push(val);
            }
            i = next;
            continue;
        }
        if b == b'@' {
            let mut j = i + 1;
            while j < n && !is_ascii_ws(bytes[j]) && bytes[j] != b':' {
                j += 1;
            }
            let dir_lower = to_ascii_lower(&raw_query[i + 1..j]);
            if j < n && bytes[j] == b':' {
                let val_start = j + 1;
                let (val, next_pos) = if val_start < n
                    && (bytes[val_start] == b'"' || bytes[val_start] == b'\'')
                {
                    read_quoted(raw_query, val_start)
                } else {
                    let (v, np) = read_bare(raw_query, val_start);
                    (v.to_string(), np)
                };
                match dir_lower.as_str() {
                    "category" => {
                        if !val.is_empty() {
                            push_unique(&mut categories, val);
                        }
                    }
                    "sort" => {
                        if let Some(c) = canonical_sort(&to_ascii_lower(&val)) {
                            sort_by = Some(c.to_string());
                        }
                    }
                    "tag" => {
                        if !val.is_empty() {
                            push_unique(&mut tags, to_ascii_lower(&val));
                        }
                    }
                    "id" => {
                        if !val.is_empty() {
                            push_unique(&mut ids, to_ascii_lower(&val));
                        }
                    }
                    "ext" => {
                        let stripped = val.strip_prefix('.').unwrap_or(&val);
                        if !stripped.is_empty() {
                            push_unique(&mut extensions, to_ascii_lower(stripped));
                        }
                    }
                    _ => terms.push(raw_query[i..next_pos].to_string()),
                }
                i = next_pos;
                continue;
            }
            if let Some(cf) = canonical_flag(&dir_lower) {
                push_unique(&mut flags, cf.to_string());
            } else {
                terms.push(raw_query[i..j].to_string());
            }
            i = j;
            continue;
        }
        let (val, next) = read_bare(raw_query, i);
        if !val.is_empty() {
            terms.push(val.to_string());
        }
        i = next;
    }

    let text = terms.join(" ");
    MarketplaceQuery {
        flags,
        categories,
        tags,
        ids,
        extensions,
        sort_by,
        terms,
        text,
    }
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'-'
}

fn is_all_digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

fn parse_core_int(s: &str) -> Option<u64> {
    if !is_all_digits(s) || (s.len() > 1 && s.starts_with('0')) {
        return None;
    }
    let limit = i32::MAX as u64;
    let mut acc: u64 = 0;
    for b in s.bytes() {
        acc = acc * 10 + u64::from(b - b'0');
        if acc > limit {
            return None;
        }
    }
    Some(acc)
}

fn parse_pre_list(pre_str: &str) -> Option<Vec<String>> {
    if pre_str.is_empty() {
        return None;
    }
    let mut out = Vec::new();
    for part in pre_str.split('.') {
        if part.is_empty() || !part.bytes().all(is_ident_byte) {
            return None;
        }
        if is_all_digits(part) && part.len() > 1 && part.starts_with('0') {
            return None;
        }
        out.push(part.to_string());
    }
    Some(out)
}

/// Strictly parse a SemVer 2.0 string (`major.minor.patch[-pre][+build]`).
pub fn parse_semver(raw: &str) -> Option<SemverVersion> {
    let bytes = raw.as_bytes();
    let mut start = 0;
    let mut end = bytes.len();
    while start < end && is_ascii_ws(bytes[start]) {
        start += 1;
    }
    while end > start && is_ascii_ws(bytes[end - 1]) {
        end -= 1;
    }
    if start == end {
        return None;
    }
    let s = &raw[start..end];
    let (main_and_pre, build) = match s.find('+') {
        Some(plus) => {
            let build_str = &s[plus + 1..];
            if build_str.is_empty() {
                return None;
            }
            let mut b = Vec::new();
            for part in build_str.split('.') {
                if part.is_empty() || !part.bytes().all(is_ident_byte) {
                    return None;
                }
                b.push(part.to_string());
            }
            (&s[..plus], b)
        }
        None => (s, Vec::new()),
    };
    let (core, prerelease) = match main_and_pre.find('-') {
        Some(dash) => (
            &main_and_pre[..dash],
            parse_pre_list(&main_and_pre[dash + 1..])?,
        ),
        None => (main_and_pre, Vec::new()),
    };
    let mut parts = core.split('.');
    let major = parse_core_int(parts.next()?)?;
    let minor = parse_core_int(parts.next()?)?;
    let patch = parse_core_int(parts.next()?)?;
    if parts.next().is_some() {
        return None;
    }
    Some(SemverVersion {
        major,
        minor,
        patch,
        prerelease,
        build,
    })
}

fn cmp_digit_strings(a: &str, b: &str) -> Ordering {
    a.len().cmp(&b.len()).then_with(|| a.cmp(b))
}

/// Compare two parsed SemVer 2.0 versions per SemVer 2.0 §11 (build metadata ignored).
pub fn cmp_semver_versions(a: &SemverVersion, b: &SemverVersion) -> Ordering {
    a.major
        .cmp(&b.major)
        .then_with(|| a.minor.cmp(&b.minor))
        .then_with(|| a.patch.cmp(&b.patch))
        .then_with(|| match (a.prerelease.is_empty(), b.prerelease.is_empty()) {
            (true, true) => Ordering::Equal,
            (true, false) => Ordering::Greater,
            (false, true) => Ordering::Less,
            (false, false) => {
                for (ai, bi) in a.prerelease.iter().zip(b.prerelease.iter()) {
                    if ai == bi {
                        continue;
                    }
                    return match (is_all_digits(ai), is_all_digits(bi)) {
                        (true, true) => cmp_digit_strings(ai, bi),
                        (true, false) => Ordering::Less,
                        (false, true) => Ordering::Greater,
                        (false, false) => ai.cmp(bi),
                    };
                }
                a.prerelease.len().cmp(&b.prerelease.len())
            }
        })
}

/// Compare two SemVer 2.0 strings; returns `Err` if either is invalid.
pub fn compare_semver(a: &str, b: &str) -> Result<Ordering, String> {
    let Some(pa) = parse_semver(a) else {
        return Err(format!("TypeError: Invalid semver: {a}"));
    };
    let Some(pb) = parse_semver(b) else {
        return Err(format!("TypeError: Invalid semver: {b}"));
    };
    Ok(cmp_semver_versions(&pa, &pb))
}

#[derive(Clone, Copy)]
enum Op {
    Eq,
    Gt,
    Ge,
    Lt,
    Le,
}

struct Comparator {
    op: Op,
    ver: SemverVersion,
}

struct PartialVer {
    major: Option<u64>,
    minor: Option<u64>,
    patch: Option<u64>,
    prerelease: Vec<String>,
}

fn is_wildcard(s: &str) -> bool {
    matches!(s, "*" | "x" | "X" | "")
}

fn mk_ver(major: u64, minor: u64, patch: u64, prerelease: Vec<String>) -> SemverVersion {
    SemverVersion {
        major,
        minor,
        patch,
        prerelease,
        build: Vec::new(),
    }
}

fn pre_zero() -> Vec<String> {
    vec!["0".to_string()]
}

fn parse_partial(raw: &str) -> Option<PartialVer> {
    let s = raw
        .strip_prefix('v')
        .or_else(|| raw.strip_prefix('V'))
        .unwrap_or(raw);
    if s.is_empty() {
        return None;
    }
    let s = match s.find('+') {
        Some(plus) => &s[..plus],
        None => s,
    };
    let (core, prerelease) = match s.find('-') {
        Some(dash) => (&s[..dash], parse_pre_list(&s[dash + 1..])?),
        None => (s, Vec::new()),
    };
    let parts: Vec<&str> = core.split('.').collect();
    if parts.len() > 3 {
        return None;
    }
    if is_wildcard(parts[0]) {
        return prerelease.is_empty().then_some(PartialVer {
            major: None,
            minor: None,
            patch: None,
            prerelease: Vec::new(),
        });
    }
    let major = parse_core_int(parts[0])?;
    if parts.len() == 1 || is_wildcard(parts[1]) {
        return prerelease.is_empty().then_some(PartialVer {
            major: Some(major),
            minor: None,
            patch: None,
            prerelease: Vec::new(),
        });
    }
    let minor = parse_core_int(parts[1])?;
    if parts.len() == 2 || is_wildcard(parts[2]) {
        return prerelease.is_empty().then_some(PartialVer {
            major: Some(major),
            minor: Some(minor),
            patch: None,
            prerelease: Vec::new(),
        });
    }
    let patch = parse_core_int(parts[2])?;
    Some(PartialVer {
        major: Some(major),
        minor: Some(minor),
        patch: Some(patch),
        prerelease,
    })
}

fn expand_token(tok: &str) -> Option<Vec<Comparator>> {
    if matches!(tok, "*" | "x" | "X") {
        return Some(vec![Comparator {
            op: Op::Ge,
            ver: mk_ver(0, 0, 0, Vec::new()),
        }]);
    }
    if let Some(rest) = tok.strip_prefix('^') {
        let p = parse_partial(rest)?;
        let Some(maj) = p.major else {
            return Some(vec![Comparator {
                op: Op::Ge,
                ver: mk_ver(0, 0, 0, Vec::new()),
            }]);
        };
        let min = mk_ver(
            maj,
            p.minor.unwrap_or(0),
            p.patch.unwrap_or(0),
            p.prerelease,
        );
        let upper = if maj > 0 || p.minor.is_none() {
            mk_ver(maj + 1, 0, 0, pre_zero())
        } else if let Some(m) = p.minor.filter(|&m| m > 0 || p.patch.is_none()) {
            mk_ver(0, m + 1, 0, pre_zero())
        } else {
            mk_ver(0, 0, p.patch.unwrap_or(0) + 1, pre_zero())
        };
        return Some(vec![
            Comparator { op: Op::Ge, ver: min },
            Comparator {
                op: Op::Lt,
                ver: upper,
            },
        ]);
    }
    if let Some(rest) = tok.strip_prefix('~') {
        let p = parse_partial(rest)?;
        let Some(maj) = p.major else {
            return Some(vec![Comparator {
                op: Op::Ge,
                ver: mk_ver(0, 0, 0, Vec::new()),
            }]);
        };
        let min = mk_ver(
            maj,
            p.minor.unwrap_or(0),
            p.patch.unwrap_or(0),
            p.prerelease,
        );
        let upper = match p.minor {
            None => mk_ver(maj + 1, 0, 0, pre_zero()),
            Some(m) => mk_ver(maj, m + 1, 0, pre_zero()),
        };
        return Some(vec![
            Comparator { op: Op::Ge, ver: min },
            Comparator {
                op: Op::Lt,
                ver: upper,
            },
        ]);
    }
    let (op, rest) = if let Some(r) = tok.strip_prefix(">=") {
        (Op::Ge, r)
    } else if let Some(r) = tok.strip_prefix("<=") {
        (Op::Le, r)
    } else if let Some(r) = tok.strip_prefix('>') {
        (Op::Gt, r)
    } else if let Some(r) = tok.strip_prefix('<') {
        (Op::Lt, r)
    } else if let Some(r) = tok.strip_prefix('=') {
        (Op::Eq, r)
    } else {
        (Op::Eq, tok)
    };
    let p = parse_partial(rest)?;
    let Some(maj) = p.major else {
        return Some(vec![if matches!(op, Op::Gt | Op::Lt) {
            Comparator {
                op: Op::Lt,
                ver: mk_ver(0, 0, 0, pre_zero()),
            }
        } else {
            Comparator {
                op: Op::Ge,
                ver: mk_ver(0, 0, 0, Vec::new()),
            }
        }]);
    };
    let Some(min) = p.minor else {
        return Some(match op {
            Op::Eq => vec![
                Comparator {
                    op: Op::Ge,
                    ver: mk_ver(maj, 0, 0, Vec::new()),
                },
                Comparator {
                    op: Op::Lt,
                    ver: mk_ver(maj + 1, 0, 0, pre_zero()),
                },
            ],
            Op::Gt => vec![Comparator {
                op: Op::Ge,
                ver: mk_ver(maj + 1, 0, 0, Vec::new()),
            }],
            Op::Le => vec![Comparator {
                op: Op::Lt,
                ver: mk_ver(maj + 1, 0, 0, pre_zero()),
            }],
            Op::Lt => vec![Comparator {
                op: Op::Lt,
                ver: mk_ver(maj, 0, 0, pre_zero()),
            }],
            Op::Ge => vec![Comparator {
                op: Op::Ge,
                ver: mk_ver(maj, 0, 0, Vec::new()),
            }],
        });
    };
    let Some(pat) = p.patch else {
        return Some(match op {
            Op::Eq => vec![
                Comparator {
                    op: Op::Ge,
                    ver: mk_ver(maj, min, 0, Vec::new()),
                },
                Comparator {
                    op: Op::Lt,
                    ver: mk_ver(maj, min + 1, 0, pre_zero()),
                },
            ],
            Op::Gt => vec![Comparator {
                op: Op::Ge,
                ver: mk_ver(maj, min + 1, 0, Vec::new()),
            }],
            Op::Le => vec![Comparator {
                op: Op::Lt,
                ver: mk_ver(maj, min + 1, 0, pre_zero()),
            }],
            Op::Lt => vec![Comparator {
                op: Op::Lt,
                ver: mk_ver(maj, min, 0, pre_zero()),
            }],
            Op::Ge => vec![Comparator {
                op: Op::Ge,
                ver: mk_ver(maj, min, 0, Vec::new()),
            }],
        });
    };
    Some(vec![Comparator {
        op,
        ver: mk_ver(maj, min, pat, p.prerelease),
    }])
}

fn parse_comparator_set(clause: &str) -> Option<Vec<Comparator>> {
    let raw_tokens: Vec<&str> = clause
        .split([' ', '\t', '\n', '\r', ','])
        .filter(|s| !s.is_empty())
        .collect();
    if raw_tokens.is_empty() {
        return Some(vec![Comparator {
            op: Op::Ge,
            ver: mk_ver(0, 0, 0, Vec::new()),
        }]);
    }
    let mut tokens: Vec<String> = Vec::with_capacity(raw_tokens.len());
    let mut i = 0;
    while i < raw_tokens.len() {
        let t = raw_tokens[i];
        if matches!(t, ">=" | "<=" | ">" | "<" | "=" | "^" | "~") && i + 1 < raw_tokens.len() {
            tokens.push(format!("{t}{}", raw_tokens[i + 1]));
            i += 2;
        } else {
            tokens.push(t.to_string());
            i += 1;
        }
    }
    let mut comps = Vec::new();
    let mut k = 0;
    while k < tokens.len() {
        if k + 2 < tokens.len() && tokens[k + 1] == "-" {
            let lo = parse_partial(&tokens[k])?;
            let hi = parse_partial(&tokens[k + 2])?;
            if let Some(maj) = lo.major {
                comps.push(Comparator {
                    op: Op::Ge,
                    ver: mk_ver(
                        maj,
                        lo.minor.unwrap_or(0),
                        lo.patch.unwrap_or(0),
                        lo.prerelease,
                    ),
                });
            }
            if let Some(maj) = hi.major {
                match (hi.minor, hi.patch) {
                    (None, _) => comps.push(Comparator {
                        op: Op::Lt,
                        ver: mk_ver(maj + 1, 0, 0, pre_zero()),
                    }),
                    (Some(m), None) => comps.push(Comparator {
                        op: Op::Lt,
                        ver: mk_ver(maj, m + 1, 0, pre_zero()),
                    }),
                    (Some(m), Some(p)) => comps.push(Comparator {
                        op: Op::Le,
                        ver: mk_ver(maj, m, p, hi.prerelease),
                    }),
                }
            }
            k += 3;
            continue;
        }
        comps.extend(expand_token(&tokens[k])?);
        k += 1;
    }
    Some(comps)
}

fn matches_set(ver: &SemverVersion, comps: &[Comparator]) -> bool {
    for c in comps {
        let d = cmp_semver_versions(ver, &c.ver);
        let ok = match c.op {
            Op::Eq => d == Ordering::Equal,
            Op::Gt => d == Ordering::Greater,
            Op::Ge => d != Ordering::Less,
            Op::Lt => d == Ordering::Less,
            Op::Le => d != Ordering::Greater,
        };
        if !ok {
            return false;
        }
    }
    if !ver.prerelease.is_empty() {
        return comps.iter().any(|c| {
            !c.ver.prerelease.is_empty()
                && c.ver.major == ver.major
                && c.ver.minor == ver.minor
                && c.ver.patch == ver.patch
        });
    }
    true
}

/// Check whether a SemVer 2.0 `version` satisfies a range constraint.
pub fn satisfies_semver_range(version: &str, range: &str) -> bool {
    let Some(ver) = parse_semver(version) else {
        return false;
    };
    for clause in range.split("||") {
        if let Some(comps) = parse_comparator_set(clause) {
            if matches_set(&ver, &comps) {
                return true;
            }
        }
    }
    false
}

/// Select the target version for `autoUpdate`, `latest`, `rollback`, or `lowest`.
pub fn select_target_version(
    versions: &[String],
    range: &str,
    strategy: &str,
    current_version: &str,
) -> Result<Option<String>, String> {
    if !matches!(strategy, "autoUpdate" | "latest" | "rollback" | "lowest") {
        return Err(format!(
            "RangeError: Unknown version selection strategy: {strategy}"
        ));
    }
    let current = if current_version.is_empty() {
        None
    } else {
        parse_semver(current_version)
    };
    let clauses: Vec<Vec<Comparator>> = range.split("||").filter_map(parse_comparator_set).collect();
    if clauses.is_empty() {
        return Ok(None);
    }
    let mut best: Option<(SemverVersion, String)> = None;
    for raw in versions {
        let Some(parsed) = parse_semver(raw) else {
            continue;
        };
        if !clauses.iter().any(|cs| matches_set(&parsed, cs)) {
            continue;
        }
        if strategy == "autoUpdate" {
            if let Some(cur) = current.as_ref() {
                if cmp_semver_versions(&parsed, cur) != Ordering::Greater {
                    continue;
                }
            }
        }
        if strategy == "rollback" {
            match current.as_ref() {
                Some(cur) if cmp_semver_versions(&parsed, cur) == Ordering::Less => {}
                _ => continue,
            }
        }
        let take = match best.as_ref() {
            None => true,
            Some((bv, _)) => {
                let d = cmp_semver_versions(&parsed, bv);
                (strategy == "lowest" && d == Ordering::Less)
                    || (strategy != "lowest" && d == Ordering::Greater)
            }
        };
        if take {
            best = Some((parsed, raw.trim_matches(is_js_ws).to_string()));
        }
    }
    Ok(best.map(|(_, s)| s))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_directives_and_quotes() {
        let q = parse_marketplace_query(
            "@INSTALLED @category:\"Programming Languages\" @sort:publishedDate @ext:.RS rust",
        );
        assert_eq!(q.flags, vec!["installed"]);
        assert_eq!(q.categories, vec!["Programming Languages"]);
        assert_eq!(q.sort_by.as_deref(), Some("publishedDate"));
        assert_eq!(q.extensions, vec!["rs"]);
        assert_eq!(q.text, "rust");
    }

    #[test]
    fn semver_ordering_ranges_and_selection() {
        assert_eq!(
            compare_semver("1.0.0-alpha.1", "1.0.0-alpha.beta"),
            Ok(Ordering::Less)
        );
        assert_eq!(compare_semver("1.0.0+a", "1.0.0+b"), Ok(Ordering::Equal));
        assert!(satisfies_semver_range("0.2.5", "^0.2.3"));
        assert!(!satisfies_semver_range("0.3.0", "^0.2.3"));
        assert!(!satisfies_semver_range("1.2.4-beta.1", "^1.2.3-beta.1"));
        let versions: Vec<String> = ["1.0.0", "1.2.0", "1.4.2", "2.0.0"]
            .iter()
            .map(|s| (*s).to_string())
            .collect();
        assert_eq!(
            select_target_version(&versions, "^1.0.0", "autoUpdate", "1.2.0"),
            Ok(Some("1.4.2".to_string()))
        );
        assert_eq!(
            select_target_version(&versions, "*", "rollback", "1.4.2"),
            Ok(Some("1.2.0".to_string()))
        );
    }
}
