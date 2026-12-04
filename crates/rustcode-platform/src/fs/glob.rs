//! VS Code-compatible glob pattern matcher used for `files.watcherExclude` and `files.exclude`.
//!
//! Supports `**` (zero or more path segments), `*` (within segment), `?` (single non-slash char),
//! character classes `[abc]` / `[a-z]` / `[!a-z]` / `[^a-z]`, and brace alternatives `{a,b,c}`.

#![forbid(unsafe_code)]

use std::path::Path;

/// Expand top-level `{a,b,c}` brace groups into individual pattern variants (bounded to prevent
/// exponential blowup on pathological user patterns).
fn expand_braces(pattern: &str) -> Vec<String> {
    const MAX_EXPANSIONS: usize = 64;
    let mut results = vec![pattern.to_string()];

    loop {
        let mut expanded_any = false;
        let mut next = Vec::new();
        for pat in &results {
            if let Some((open, close)) = find_first_brace_group(pat) {
                let prefix = &pat[..open];
                let inner = &pat[open + 1..close];
                let suffix = &pat[close + 1..];
                let alts = split_brace_alternatives(inner);
                if alts.len() > 1 && next.len() + alts.len() <= MAX_EXPANSIONS {
                    expanded_any = true;
                    for alt in alts {
                        next.push(format!("{prefix}{alt}{suffix}"));
                    }
                    continue;
                }
            }
            next.push(pat.clone());
        }
        results = next;
        if !expanded_any || results.len() >= MAX_EXPANSIONS {
            break;
        }
    }

    results
}

fn find_first_brace_group(s: &str) -> Option<(usize, usize)> {
    let bytes = s.as_bytes();
    let mut open_idx = None;
    let mut depth = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i += 2;
            continue;
        }
        if bytes[i] == b'{' {
            if depth == 0 {
                open_idx = Some(i);
            }
            depth += 1;
        } else if bytes[i] == b'}' && depth > 0 {
            depth -= 1;
            if depth == 0 {
                return open_idx.map(|o| (o, i));
            }
        }
        i += 1;
    }
    None
}

fn split_brace_alternatives(s: &str) -> Vec<&str> {
    let bytes = s.as_bytes();
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut depth = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i += 2;
            continue;
        }
        match bytes[i] {
            b'{' => depth += 1,
            b'}' => depth = depth.saturating_sub(1),
            b',' if depth == 0 => {
                parts.push(&s[start..i]);
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    parts.push(&s[start..]);
    parts
}

/// Normalize a path string to forward slashes `/` with no leading `./`.
pub fn normalize_glob_path(path: &Path) -> String {
    let raw = path.to_string_lossy().replace('\\', "/");
    raw.strip_prefix("./").unwrap_or(&raw).to_string()
}

/// Match a normalized forward-slash `text` against a single VS Code glob `pattern`.
pub fn glob_matches(pattern: &str, text: &str) -> bool {
    let pat_norm = pattern.trim().replace('\\', "/");
    if pat_norm.is_empty() {
        return false;
    }
    let text_norm = text.replace('\\', "/");
    let text_trimmed = text_norm.trim_start_matches("./");

    for variant in expand_braces(&pat_norm) {
        let p_chars: Vec<char> = variant.chars().collect();
        let t_chars: Vec<char> = text_trimmed.chars().collect();
        if match_chars(&p_chars, &t_chars) {
            return true;
        }
        // Also allow `**/foo` or `foo/**` patterns to match the directory itself (`foo`)
        if let Some(prefix_dir) = variant.strip_suffix("/**") {
            let dp: Vec<char> = prefix_dir.chars().collect();
            if match_chars(&dp, &t_chars) {
                return true;
            }
        }
    }
    false
}

/// Match a filesystem `path` (optionally relative to `roots`) against a list of glob patterns.
pub fn path_matches_any_glob(path: &Path, roots: &[&Path], patterns: &[String]) -> bool {
    if patterns.is_empty() {
        return false;
    }
    let full = normalize_glob_path(path);
    let mut candidates = vec![full];
    for root in roots {
        if let Some(rel) = super::path_strip_prefix(path, root) {
            let rel_str = normalize_glob_path(&rel);
            if !rel_str.is_empty() {
                candidates.push(rel_str);
            }
        }
    }

    for pattern in patterns {
        for candidate in &candidates {
            if glob_matches(pattern, candidate) {
                return true;
            }
        }
    }
    false
}

/// Iterative DP/memoized glob matcher over character slices (O(P*T) worst-case, zero ReDoS!).
fn match_chars(pat: &[char], text: &[char]) -> bool {
    let plen = pat.len();
    let tlen = text.len();
    // Memo table: 0 = unknown, 1 = false, 2 = true
    let mut memo = vec![0u8; (plen + 1) * (tlen + 1)];
    match_dp(pat, text, 0, 0, &mut memo)
}

fn match_dp(pat: &[char], text: &[char], pi: usize, ti: usize, memo: &mut [u8]) -> bool {
    let tlen = text.len();
    let idx = pi * (tlen + 1) + ti;
    if memo[idx] != 0 {
        return memo[idx] == 2;
    }

    let matched = if pi == pat.len() {
        ti == tlen
    } else if pat[pi] == '*' && pi + 1 < pat.len() && pat[pi + 1] == '*' {
        // `**` globstar: matches zero or more segments (including `/`).
        // Collapse consecutive `*` and optional trailing `/` when matching zero segments.
        let mut next_pi = pi + 2;
        while next_pi < pat.len() && pat[next_pi] == '*' {
            next_pi += 1;
        }
        let skip_slash = next_pi < pat.len() && pat[next_pi] == '/';

        // Option 1: match zero characters (if `**/`, can skip the `/` when at start or right after `/`)
        let zero_ok = if skip_slash {
            if ti == 0 || (ti > 0 && text[ti - 1] == '/') {
                match_dp(pat, text, next_pi + 1, ti, memo)
            } else {
                false
            }
        } else {
            match_dp(pat, text, next_pi, ti, memo)
        };

        if zero_ok {
            true
        } else if ti < tlen {
            // Option 2: consume one character (including `/`) and stay at `**`
            match_dp(pat, text, pi, ti + 1, memo)
        } else {
            false
        }
    } else if pat[pi] == '*' {
        // Single `*`: matches zero or more non-`/` characters.
        if match_dp(pat, text, pi + 1, ti, memo) {
            true
        } else if ti < tlen && text[ti] != '/' {
            match_dp(pat, text, pi, ti + 1, memo)
        } else {
            false
        }
    } else if pat[pi] == '?' {
        ti < tlen && text[ti] != '/' && match_dp(pat, text, pi + 1, ti + 1, memo)
    } else if pat[pi] == '[' {
        if let Some((end_bracket, class_matches)) = match_char_class(pat, pi, text.get(ti).copied())
        {
            class_matches
                && ti < tlen
                && text[ti] != '/'
                && match_dp(pat, text, end_bracket + 1, ti + 1, memo)
        } else {
            // Unclosed `[` treated as literal
            ti < tlen && text[ti] == '[' && match_dp(pat, text, pi + 1, ti + 1, memo)
        }
    } else if pat[pi] == '\\' && pi + 1 < pat.len() {
        ti < tlen && text[ti] == pat[pi + 1] && match_dp(pat, text, pi + 2, ti + 1, memo)
    } else {
        let eq = ti < tlen && chars_equal(pat[pi], text[ti]);
        eq && match_dp(pat, text, pi + 1, ti + 1, memo)
    };

    memo[idx] = if matched { 2 } else { 1 };
    matched
}

fn chars_equal(a: char, b: char) -> bool {
    #[cfg(windows)]
    {
        a.eq_ignore_ascii_case(&b)
    }
    #[cfg(not(windows))]
    {
        a == b
    }
}

fn match_char_class(pat: &[char], start: usize, ch: Option<char>) -> Option<(usize, bool)> {
    let mut i = start + 1;
    if i >= pat.len() {
        return None;
    }
    let negated = pat[i] == '!' || pat[i] == '^';
    if negated {
        i += 1;
    }
    let mut found = false;
    let first_idx = i;
    while i < pat.len() {
        if pat[i] == ']' && i > first_idx {
            return Some((i, if negated { !found } else { found }));
        }
        if i + 2 < pat.len() && pat[i + 1] == '-' && pat[i + 2] != ']' {
            let lo = pat[i];
            let hi = pat[i + 2];
            if let Some(c) = ch {
                if c >= lo && c <= hi {
                    found = true;
                }
            }
            i += 3;
        } else {
            if let Some(c) = ch {
                if chars_equal(pat[i], c) {
                    found = true;
                }
            }
            i += 1;
        }
    }
    None
}

/// Extract active (`value == true`) exclude glob patterns from a VS Code exclude map
/// (such as `files.watcherExclude` or `files.exclude`).
pub fn extract_enabled_globs(val: &serde_json::Value) -> Vec<String> {
    let Some(obj) = val.as_object() else {
        return Vec::new();
    };
    obj.iter()
        .filter_map(|(k, v)| match v {
            serde_json::Value::Bool(true) => Some(k.clone()),
            serde_json::Value::Object(_) => Some(k.clone()), // VS Code `{ "when": ... }` form
            _ => None,
        })
        .collect()
}
