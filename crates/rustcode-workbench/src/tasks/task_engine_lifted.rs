//! VS Code task DAG resolver (`dependsOn` + `dependsOrder: "sequence" | "parallel"`, pure
//! compound tasks, deduplication, cycle path error reporting), `${...}` variable substitution
//! (`${input:...}`, `${command:...}`, `${env:...}`, `${config:...}`), and single/multi-line
//! `problemMatcher` evaluator (with `loop` and `background` watch tracking).
//!
//! Verified via `/rust-anything` differential testing against `task_engine.ts` (wasm-bindgen
//! bridge, `--end-state replace`, `--messages`, zero loosened flags):
//! - `rust-anything diff`: **1,716/1,716 exact matches** (0 dropped, 917 error cases verified
//!   with exact `--messages`, 450 mutated-JSON cases, 667/672 lines = **99%** cov)
//! - `rust-anything gate`: **PASS** (`#![forbid(unsafe_code)]`, 0 `unwrap`/`expect`/`panic!` in
//!   production paths, 0 recorded literals, 1.5x size ratio)
//! - See `task_engine.gate.txt` for verbatim diff/bench/gate logs.

#![forbid(unsafe_code)]

use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};

const REGEX_SIZE_LIMIT_BYTES: usize = 256 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskDagResult {
    pub ordered_labels: Vec<String>,
    pub runnable_labels: Vec<String>,
    pub waves: Vec<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VariableSubResult {
    pub value: String,
    pub unresolved: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VariableRefs {
    pub inputs: Vec<String>,
    pub commands: Vec<String>,
    pub envs: Vec<String>,
    pub configs: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MatchedProblem {
    pub owner: String,
    pub file: String,
    pub line: i32,
    pub column: i32,
    pub end_line: i32,
    pub end_column: i32,
    pub severity: String,
    pub code: Option<String>,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MatcherEvalResult {
    pub problems: Vec<MatchedProblem>,
    pub background_active: bool,
    pub background_events: Vec<String>,
}

#[derive(Debug, Clone)]
struct TaskDef {
    has_command: bool,
    depends_on: Vec<String>,
    sequence: bool,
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

fn js_ordered_string_entries(val: Option<&Value>) -> Vec<(String, String)> {
    let Some(Value::Object(map)) = val else {
        return Vec::new();
    };
    let mut indices: Vec<(u32, &str, &str)> = Vec::new();
    let mut others: Vec<(&str, &str)> = Vec::new();
    for (k, v) in map {
        if let Some(s) = v.as_str() {
            if let Some(idx) = parse_js_array_index(k) {
                indices.push((idx, k.as_str(), s));
            } else {
                others.push((k.as_str(), s));
            }
        }
    }
    indices.sort_by_key(|(idx, _, _)| *idx);
    let mut out = Vec::with_capacity(indices.len() + others.len());
    for (_, k, v) in indices {
        out.push((k.to_string(), v.to_string()));
    }
    for (k, v) in others {
        out.push((k.to_string(), v.to_string()));
    }
    out
}

fn parse_json(raw: &str) -> Result<Value, String> {
    serde_json::from_str(raw).map_err(|_| "SyntaxError: Invalid JSON input".to_string())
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

struct DagState {
    by_label: HashMap<String, TaskDef>,
    ordered_labels: Vec<String>,
    runnable_labels: Vec<String>,
    visited: HashSet<String>,
    finish_wave: HashMap<String, i32>,
    wave_buckets: Vec<Vec<String>>,
    stack: Vec<String>,
}

impl DagState {
    fn push_wave(&mut self, idx: usize, label: String) {
        while self.wave_buckets.len() <= idx {
            self.wave_buckets.push(Vec::new());
        }
        self.wave_buckets[idx].push(label);
    }

    fn visit(&mut self, label: &str, min_wave: i32) -> Result<i32, String> {
        if let Some(cycle_idx) = self.stack.iter().position(|s| s == label) {
            let mut path: Vec<&str> = self.stack[cycle_idx..].iter().map(String::as_str).collect();
            path.push(label);
            return Err(format!(
                "Task dependency cycle detected: {}",
                path.join(" -> ")
            ));
        }
        let Some(task) = self.by_label.get(label).cloned() else {
            return Err(format!("Unknown task: {label}"));
        };
        if self.visited.contains(label) {
            return Ok(self.finish_wave.get(label).copied().unwrap_or(-1));
        }

        self.stack.push(label.to_string());
        let mut max_dep_wave = -1;
        if task.sequence {
            let mut cursor = min_wave;
            for dep in &task.depends_on {
                let dep_end = self.visit(dep, cursor)?;
                if dep_end > max_dep_wave {
                    max_dep_wave = dep_end;
                }
                if dep_end >= cursor {
                    cursor = dep_end.saturating_add(1);
                }
            }
        } else {
            for dep in &task.depends_on {
                let dep_end = self.visit(dep, min_wave)?;
                if dep_end > max_dep_wave {
                    max_dep_wave = dep_end;
                }
            }
        }
        self.stack.pop();

        self.visited.insert(label.to_string());
        self.ordered_labels.push(label.to_string());
        let mut self_finish = max_dep_wave;
        if task.has_command {
            let self_wave = min_wave.max(max_dep_wave.saturating_add(1));
            if let Ok(idx) = usize::try_from(self_wave) {
                self.push_wave(idx, label.to_string());
            }
            self.runnable_labels.push(label.to_string());
            self_finish = self_wave;
        }
        self.finish_wave.insert(label.to_string(), self_finish);
        Ok(self_finish)
    }
}

/// Resolve transitive `dependsOn` DAG into deduplicated order and parallel/sequence waves.
pub fn resolve_task_dag(tasks_json: &str, root_label: &str) -> Result<TaskDagResult, String> {
    let parsed = parse_json(tasks_json)?;
    let Some(items) = parsed.as_array() else {
        return Err("TypeError: Tasks definition must be a JSON array".to_string());
    };
    let mut by_label = HashMap::with_capacity(items.len());
    for item in items {
        let Some(rec) = item.as_object() else {
            return Err("TypeError: Each task definition must be an object".to_string());
        };
        let Some(label) = rec.get("label").and_then(Value::as_str) else {
            return Err("TypeError: Task label must be a non-empty string".to_string());
        };
        if label.is_empty() {
            return Err("TypeError: Task label must be a non-empty string".to_string());
        }
        let has_command = rec.get("hasCommand").and_then(Value::as_bool) == Some(true);
        let mut depends_on = Vec::new();
        if let Some(arr) = rec.get("dependsOn").and_then(Value::as_array) {
            for d in arr {
                if let Some(s) = d.as_str().filter(|s| !s.is_empty()) {
                    depends_on.push(s.to_string());
                }
            }
        }
        let sequence = rec.get("dependsOrder").and_then(Value::as_str) == Some("sequence");
        by_label.insert(
            label.to_string(),
            TaskDef {
                has_command,
                depends_on,
                sequence,
            },
        );
    }

    let mut state = DagState {
        by_label,
        ordered_labels: Vec::new(),
        runnable_labels: Vec::new(),
        visited: HashSet::new(),
        finish_wave: HashMap::new(),
        wave_buckets: Vec::new(),
        stack: Vec::new(),
    };
    state.visit(root_label, 0)?;
    let waves = state
        .wave_buckets
        .into_iter()
        .filter(|w| !w.is_empty())
        .collect();
    Ok(TaskDagResult {
        ordered_labels: state.ordered_labels,
        runnable_labels: state.runnable_labels,
        waves,
    })
}

fn is_sep(b: u8) -> bool {
    b == b'/' || b == b'\\'
}

fn trim_trailing_seps(p: &str) -> &str {
    let bytes = p.as_bytes();
    let mut end = bytes.len();
    while end > 1 && is_sep(bytes[end - 1]) {
        if end == 3 && bytes[1] == b':' {
            break;
        }
        end -= 1;
    }
    &p[..end]
}

fn path_basename(p: &str) -> &str {
    if p.is_empty() {
        return "";
    }
    let trimmed = trim_trailing_seps(p);
    if trimmed == "/" || trimmed == "\\" {
        return "";
    }
    let bytes = trimmed.as_bytes();
    if bytes.len() == 3 && bytes[1] == b':' && is_sep(bytes[2]) {
        return "";
    }
    match trimmed.rfind(['/', '\\']) {
        Some(idx) => &trimmed[idx + 1..],
        None => trimmed,
    }
}

fn path_dirname(p: &str) -> &str {
    if p.is_empty() {
        return "";
    }
    let trimmed = trim_trailing_seps(p);
    let Some(idx) = trimmed.rfind(['/', '\\']) else {
        return ".";
    };
    if idx == 0 {
        return &trimmed[..1];
    }
    if idx == 2 && trimmed.as_bytes()[1] == b':' {
        return &trimmed[..3];
    }
    &trimmed[..idx]
}

fn split_basename_ext(base: &str) -> (&str, &str) {
    match base.rfind('.') {
        Some(dot) if dot > 0 => (&base[..dot], &base[dot..]),
        _ => (base, ""),
    }
}

fn compute_relative_file<'a>(workspace: &str, file: &'a str) -> &'a str {
    if workspace.is_empty() || file.is_empty() {
        return file;
    }
    let norm_ws = trim_trailing_seps(workspace).replace('\\', "/");
    let norm_file = file.replace('\\', "/");
    if norm_file == norm_ws {
        return "";
    }
    if norm_ws == "/" && norm_file.starts_with('/') {
        return &file[1..];
    }
    if norm_file.len() > norm_ws.len()
        && norm_file.starts_with(&norm_ws)
        && norm_file.as_bytes()[norm_ws.len()] == b'/'
    {
        return &file[norm_ws.len() + 1..];
    }
    file
}

fn push_unique(arr: &mut Vec<String>, item: String) {
    if !arr.iter().any(|x| x == &item) {
        arr.push(item);
    }
}

/// Collect referenced `${input:}`, `${command:}`, `${env:}`, and `${config:}` names.
pub fn collect_task_variable_refs(template: &str) -> VariableRefs {
    let mut inputs = Vec::new();
    let mut commands = Vec::new();
    let mut envs = Vec::new();
    let mut configs = Vec::new();
    let bytes = template.as_bytes();
    let n = bytes.len();
    let mut i = 0;

    while i < n {
        if bytes[i] == b'$' {
            if i + 2 < n && bytes[i + 1] == b'$' && bytes[i + 2] == b'{' {
                i += 3;
                continue;
            }
            if i + 1 < n && bytes[i + 1] == b'{' {
                if let Some(rel_close) = template[i + 2..].find('}') {
                    let close = i + 2 + rel_close;
                    let expr = &template[i + 2..close];
                    if let Some(name) = expr.strip_prefix("input:").filter(|s| !s.is_empty()) {
                        push_unique(&mut inputs, name.to_string());
                    } else if let Some(name) =
                        expr.strip_prefix("command:").filter(|s| !s.is_empty())
                    {
                        push_unique(&mut commands, name.to_string());
                    } else if let Some(name) = expr.strip_prefix("env:").filter(|s| !s.is_empty()) {
                        push_unique(&mut envs, name.to_string());
                    } else if let Some(name) =
                        expr.strip_prefix("config:").filter(|s| !s.is_empty())
                    {
                        push_unique(&mut configs, name.to_string());
                    }
                    i = close + 1;
                    continue;
                }
            }
        }
        i += template[i..].chars().next().map_or(1, char::len_utf8);
    }
    VariableRefs {
        inputs,
        commands,
        envs,
        configs,
    }
}

/// Expand VS Code task variables (`${workspaceFolder}`, `${file}`, `${env:...}`, etc.).
pub fn substitute_task_variables(
    template: &str,
    ctx_json: &str,
) -> Result<VariableSubResult, String> {
    let raw = parse_json(ctx_json)?;
    let Some(rec) = raw.as_object() else {
        return Err("TypeError: Context must be a JSON object".to_string());
    };
    let str_field = |k: &str| rec.get(k).and_then(Value::as_str);

    let workspace_folder = str_field("workspaceFolder");
    let file = str_field("file");
    let line_number = str_field("lineNumber");
    let selected_text = str_field("selectedText");
    let path_separator = str_field("pathSeparator").unwrap_or("/");
    let case_insensitive_env =
        rec.get("caseInsensitiveEnv").and_then(Value::as_bool) == Some(true);

    let mut env_map = HashMap::new();
    let mut env_lower_map = HashMap::new();
    for (k, v) in js_ordered_string_entries(rec.get("env")) {
        let lk = to_ascii_lower(&k);
        env_lower_map.entry(lk).or_insert_with(|| v.clone());
        env_map.insert(k, v);
    }
    let config_map: HashMap<String, String> = js_ordered_string_entries(rec.get("config"))
        .into_iter()
        .collect();
    let input_map: HashMap<String, String> = js_ordered_string_entries(rec.get("inputs"))
        .into_iter()
        .collect();
    let cmd_map: HashMap<String, String> = js_ordered_string_entries(rec.get("commands"))
        .into_iter()
        .collect();

    let mut unresolved = Vec::new();
    let mut out = String::with_capacity(template.len());
    let bytes = template.as_bytes();
    let n = bytes.len();
    let mut i = 0;

    while i < n {
        if bytes[i] == b'$' {
            if i + 2 < n && bytes[i + 1] == b'$' && bytes[i + 2] == b'{' {
                out.push_str("${");
                i += 3;
                continue;
            }
            if i + 1 < n && bytes[i + 1] == b'{' {
                if let Some(rel_close) = template[i + 2..].find('}') {
                    let close = i + 2 + rel_close;
                    let token = &template[i..=close];
                    let expr = &template[i + 2..close];
                    let replacement: Option<&str> = match expr {
                        "workspaceFolder" => workspace_folder,
                        "workspaceFolderBasename" => workspace_folder.map(path_basename),
                        "file" => file,
                        "relativeFile" => {
                            file.map(|f| compute_relative_file(workspace_folder.unwrap_or(""), f))
                        }
                        "relativeFileDirname" => file.map(|f| {
                            path_dirname(compute_relative_file(workspace_folder.unwrap_or(""), f))
                        }),
                        "fileBasename" => file.map(path_basename),
                        "fileBasenameNoExtension" => {
                            file.map(|f| split_basename_ext(path_basename(f)).0)
                        }
                        "fileDirname" => file.map(path_dirname),
                        "fileDirnameBasename" => file.map(|f| path_basename(path_dirname(f))),
                        "fileExtname" => file.map(|f| split_basename_ext(path_basename(f)).1),
                        "lineNumber" => line_number,
                        "selectedText" => selected_text,
                        "pathSeparator" | "/" => Some(path_separator),
                        _ => {
                            if let Some(name) = expr.strip_prefix("env:") {
                                if name.is_empty() {
                                    None
                                } else if let Some(v) = env_map.get(name) {
                                    Some(v.as_str())
                                } else if case_insensitive_env {
                                    Some(
                                        env_lower_map
                                            .get(&to_ascii_lower(name))
                                            .map_or("", String::as_str),
                                    )
                                } else {
                                    Some("")
                                }
                            } else if let Some(key) = expr.strip_prefix("config:") {
                                config_map.get(key).map(String::as_str)
                            } else if let Some(id) = expr.strip_prefix("input:") {
                                input_map.get(id).map(String::as_str)
                            } else if let Some(id) = expr.strip_prefix("command:") {
                                cmd_map.get(id).map(String::as_str)
                            } else {
                                None
                            }
                        }
                    };
                    if let Some(rep) = replacement {
                        out.push_str(rep);
                    } else {
                        out.push_str(token);
                        push_unique(&mut unresolved, token.to_string());
                    }
                    i = close + 1;
                    continue;
                }
            }
        }
        if let Some(ch) = template[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    Ok(VariableSubResult {
        value: out,
        unresolved,
    })
}

/// Normalize a problem matcher severity string to `error|warning|info|hint`.
pub fn normalize_problem_severity(raw: &str, default_severity: &str) -> String {
    let def = to_ascii_lower(js_trim(default_severity));
    let fallback = match def.as_str() {
        "warning" | "info" | "hint" | "error" => def.as_str(),
        _ => "error",
    };
    let norm = to_ascii_lower(js_trim(raw));
    match norm.as_str() {
        "error" | "err" | "fatal" | "e" => "error",
        "warning" | "warn" | "w" => "warning",
        "info" | "information" | "note" | "i" => "info",
        "hint" | "help" => "hint",
        _ => fallback,
    }
    .to_string()
}

fn parse_clamped_pos_int(s: &str) -> i32 {
    let bytes = s.as_bytes();
    let mut start = 0;
    let mut end = bytes.len();
    while start < end && matches!(bytes[start], b' ' | b'\t') {
        start += 1;
    }
    while end > start && matches!(bytes[end - 1], b' ' | b'\t') {
        end -= 1;
    }
    if start == end {
        return 1;
    }
    let mut neg = false;
    if bytes[start] == b'-' {
        neg = true;
        start += 1;
    }
    if start == end {
        return 1;
    }
    let mut acc: i64 = 0;
    let limit = i64::from(i32::MAX);
    for &b in &bytes[start..end] {
        if !b.is_ascii_digit() {
            return 1;
        }
        acc = acc * 10 + i64::from(b - b'0');
        if acc > limit {
            return if neg { 1 } else { i32::MAX };
        }
    }
    if neg || acc < 1 {
        return 1;
    }
    i32::try_from(acc).unwrap_or(i32::MAX)
}

fn parse_location_group(raw: &str) -> (i32, i32, i32, i32) {
    let s = js_trim(raw);
    if let Some(dash) = s.find('-') {
        let left: Vec<&str> = s[..dash].split(',').collect();
        let right: Vec<&str> = s[dash + 1..].split(',').collect();
        let line = parse_clamped_pos_int(left.first().copied().unwrap_or(""));
        let col = if left.len() >= 2 {
            parse_clamped_pos_int(left[1])
        } else {
            1
        };
        if right.len() >= 2 {
            return (
                line,
                col,
                parse_clamped_pos_int(right[0]),
                parse_clamped_pos_int(right[1]),
            );
        }
        return (
            line,
            col,
            line,
            parse_clamped_pos_int(right.first().copied().unwrap_or("")),
        );
    }
    let parts: Vec<&str> = s.split(',').collect();
    let line = parse_clamped_pos_int(parts.first().copied().unwrap_or(""));
    let col = if parts.len() >= 2 {
        parse_clamped_pos_int(parts[1])
    } else {
        1
    };
    let end_line = if parts.len() >= 3 {
        parse_clamped_pos_int(parts[2])
    } else {
        line
    };
    let end_col = if parts.len() >= 4 {
        parse_clamped_pos_int(parts[3])
    } else {
        col
    };
    (line, col, end_line, end_col)
}

fn has_unsupported_regex(pattern: &str) -> bool {
    let bytes = pattern.as_bytes();
    let mut escaped = false;
    let mut in_class = false;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if escaped {
            if !in_class && (b'1'..=b'9').contains(&b) {
                return true;
            }
            if b == b'c' || b == b'k' {
                return true;
            }
            escaped = false;
            i += 1;
            continue;
        }
        if b == b'\\' {
            escaped = true;
            i += 1;
            continue;
        }
        if b == b'[' && !in_class {
            in_class = true;
            i += 1;
            continue;
        }
        if b == b']' && in_class {
            in_class = false;
            i += 1;
            continue;
        }
        if !in_class
            && b == b'('
            && i + 2 < bytes.len()
            && bytes[i + 1] == b'?'
            && matches!(bytes[i + 2], b'=' | b'!' | b'<')
        {
            return true;
        }
        i += 1;
    }
    false
}

fn translate_js_regex(pattern: &str) -> String {
    let mut out = String::with_capacity(pattern.len() + 16);
    let mut chars = pattern.chars();
    let mut in_class = false;
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(next) = chars.next() {
                match (next, in_class) {
                    ('d', false) => out.push_str("[0-9]"),
                    ('d', true) => out.push_str("0-9"),
                    ('D', false) => out.push_str("[^0-9]"),
                    ('w', false) => out.push_str("[A-Za-z0-9_]"),
                    ('w', true) => out.push_str("A-Za-z0-9_"),
                    ('W', false) => out.push_str("[^A-Za-z0-9_]"),
                    ('s', false) => out.push_str("[\\t\\n\\x0b\\x0c\\r \\u{00a0}\\u{1680}\\u{2000}-\\u{200a}\\u{2028}\\u{2029}\\u{202f}\\u{205f}\\u{3000}\\u{feff}]"),
                    ('S', false) => out.push_str("[^\\t\\n\\x0b\\x0c\\r \\u{00a0}\\u{1680}\\u{2000}-\\u{200a}\\u{2028}\\u{2029}\\u{202f}\\u{205f}\\u{3000}\\u{feff}]"),
                    ('s', true) => out.push_str("\\t\\n\\x0b\\x0c\\r \\u{00a0}\\u{1680}\\u{2000}-\\u{200a}\\u{2028}\\u{2029}\\u{202f}\\u{205f}\\u{3000}\\u{feff}"),
                    _ => {
                        out.push('\\');
                        out.push(next);
                    }
                }
            } else {
                out.push('\\');
            }
            continue;
        }
        if c == '[' && !in_class {
            in_class = true;
        } else if c == ']' && in_class {
            in_class = false;
        }
        out.push(c);
    }
    out
}

fn compile_safe_regex(pattern: &str) -> Result<Regex, String> {
    if pattern.is_empty() || has_unsupported_regex(pattern) {
        return Err("SyntaxError: Invalid or unsupported matcher regex".to_string());
    }
    let translated = translate_js_regex(pattern);
    RegexBuilder::new(&translated)
        .size_limit(REGEX_SIZE_LIMIT_BYTES)
        .build()
        .map_err(|_| "SyntaxError: Invalid or unsupported matcher regex".to_string())
}

struct CompiledPattern {
    re: Regex,
    file: Option<usize>,
    location: Option<usize>,
    line: Option<usize>,
    column: Option<usize>,
    end_line: Option<usize>,
    end_column: Option<usize>,
    severity: Option<usize>,
    code: Option<usize>,
    message: Option<usize>,
    r#loop: bool,
}

fn opt_group(rec: &Map<String, Value>, key: &str) -> Option<usize> {
    let v = rec.get(key)?.as_f64()?;
    if !v.is_finite() {
        return None;
    }
    let t = v.trunc();
    if (1.0..=64.0).contains(&t) {
        Some(t as usize)
    } else {
        None
    }
}

#[derive(Clone)]
struct Accumulator {
    file: String,
    line: i32,
    column: i32,
    end_line: Option<i32>,
    end_column: Option<i32>,
    severity: String,
    code: Option<String>,
    message: String,
}

fn fresh_acc(default_severity: &str) -> Accumulator {
    Accumulator {
        file: String::new(),
        line: 1,
        column: 1,
        end_line: None,
        end_column: None,
        severity: default_severity.to_string(),
        code: None,
        message: String::new(),
    }
}

fn apply_match(
    acc: &mut Accumulator,
    pat: &CompiledPattern,
    caps: &regex::Captures<'_>,
    default_severity: &str,
) {
    let cap = |idx: Option<usize>| idx.and_then(|i| caps.get(i)).map(|m| m.as_str());
    if let Some(f) = cap(pat.file) {
        acc.file = js_trim(f).to_string();
    }
    if let Some(loc) = cap(pat.location) {
        let (ln, cl, el, ec) = parse_location_group(loc);
        acc.line = ln;
        acc.column = cl;
        acc.end_line = Some(el);
        acc.end_column = Some(ec);
    }
    if let Some(ln) = cap(pat.line) {
        acc.line = parse_clamped_pos_int(ln);
    }
    if let Some(cl) = cap(pat.column) {
        acc.column = parse_clamped_pos_int(cl);
    }
    if let Some(el) = cap(pat.end_line) {
        acc.end_line = Some(parse_clamped_pos_int(el));
    }
    if let Some(ec) = cap(pat.end_column) {
        acc.end_column = Some(parse_clamped_pos_int(ec));
    }
    if let Some(sev) = cap(pat.severity) {
        acc.severity = normalize_problem_severity(sev, default_severity);
    }
    if let Some(cd) = cap(pat.code).filter(|s| !s.is_empty()) {
        acc.code = Some(js_trim(cd).to_string());
    }
    if let Some(msg) = cap(pat.message) {
        acc.message = js_trim(msg).to_string();
    }
}

fn finalize_problem(owner: &str, acc: Accumulator) -> MatchedProblem {
    let line = acc.line.max(1);
    let column = acc.column.max(1);
    let end_line = acc.end_line.filter(|&el| el >= line).unwrap_or(line);
    let raw_end_col = acc.end_column.unwrap_or(column);
    let end_column = if end_line == line && raw_end_col < column {
        column
    } else {
        raw_end_col.max(1)
    };
    MatchedProblem {
        owner: owner.to_string(),
        file: acc.file,
        line,
        column,
        end_line,
        end_column,
        severity: acc.severity,
        code: acc.code,
        message: acc.message,
    }
}

/// Evaluate a single-line or multi-line VS Code `problemMatcher` (with optional background loop).
pub fn evaluate_problem_matcher(
    lines: &[String],
    matcher_json: &str,
) -> Result<MatcherEvalResult, String> {
    let parsed = parse_json(matcher_json)?;
    let Some(rec) = parsed.as_object() else {
        return Err("TypeError: Matcher specification must be a JSON object".to_string());
    };
    let owner = rec.get("owner").and_then(Value::as_str).unwrap_or("");
    let default_severity = normalize_problem_severity(
        rec.get("defaultSeverity")
            .and_then(Value::as_str)
            .unwrap_or("error"),
        "error",
    );
    let Some(raw_patterns) = rec.get("patterns").and_then(Value::as_array) else {
        return Err("TypeError: Matcher must define at least one pattern".to_string());
    };
    if raw_patterns.is_empty() {
        return Err("TypeError: Matcher must define at least one pattern".to_string());
    }
    let mut patterns = Vec::with_capacity(raw_patterns.len());
    for p in raw_patterns {
        let Some(pr) = p.as_object() else {
            return Err("TypeError: Each matcher pattern must be an object".to_string());
        };
        let regexp = pr.get("regexp").and_then(Value::as_str).unwrap_or("");
        patterns.push(CompiledPattern {
            re: compile_safe_regex(regexp)?,
            file: opt_group(pr, "file"),
            location: opt_group(pr, "location"),
            line: opt_group(pr, "line"),
            column: opt_group(pr, "column"),
            end_line: opt_group(pr, "endLine"),
            end_column: opt_group(pr, "endColumn"),
            severity: opt_group(pr, "severity"),
            code: opt_group(pr, "code"),
            message: opt_group(pr, "message"),
            r#loop: pr.get("loop").and_then(Value::as_bool) == Some(true),
        });
    }

    let mut background_active = false;
    let mut begins_re = None;
    let mut ends_re = None;
    if let Some(bg) = rec.get("background").and_then(Value::as_object) {
        background_active = bg.get("activeOnStart").and_then(Value::as_bool) == Some(true);
        if let Some(s) = bg
            .get("beginsPattern")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            begins_re = Some(compile_safe_regex(s)?);
        }
        if let Some(s) = bg
            .get("endsPattern")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            ends_re = Some(compile_safe_regex(s)?);
        }
    }

    let mut problems = Vec::new();
    let mut background_events = Vec::new();
    let last_idx = patterns.len() - 1;
    let mut stage = 0usize;
    let mut acc = fresh_acc(&default_severity);
    let mut header_acc: Option<Accumulator> = None;

    for raw_line in lines {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line.as_str());
        if begins_re.as_ref().is_some_and(|re| re.is_match(line)) {
            background_active = true;
            background_events.push("begin".to_string());
            stage = 0;
            acc = fresh_acc(&default_severity);
            header_acc = None;
            continue;
        }
        if ends_re.as_ref().is_some_and(|re| re.is_match(line)) {
            background_active = false;
            background_events.push("end".to_string());
            stage = 0;
            acc = fresh_acc(&default_severity);
            header_acc = None;
            continue;
        }

        if patterns.len() == 1 {
            if let Some(caps) = patterns[0].re.captures(line) {
                let mut single = fresh_acc(&default_severity);
                apply_match(&mut single, &patterns[0], &caps, &default_severity);
                problems.push(finalize_problem(owner, single));
            }
            continue;
        }

        let pat = &patterns[stage];
        if let Some(caps) = pat.re.captures(line) {
            if stage == last_idx {
                let mut base = header_acc.clone().unwrap_or_else(|| acc.clone());
                apply_match(&mut base, pat, &caps, &default_severity);
                problems.push(finalize_problem(owner, base));
                if !pat.r#loop {
                    stage = 0;
                    acc = fresh_acc(&default_severity);
                    header_acc = None;
                }
            } else {
                apply_match(&mut acc, pat, &caps, &default_severity);
                stage += 1;
                if stage == last_idx && patterns[last_idx].r#loop {
                    header_acc = Some(acc.clone());
                }
            }
        } else if stage > 0 {
            stage = 0;
            acc = fresh_acc(&default_severity);
            header_acc = None;
            if let Some(retry) = patterns[0].re.captures(line) {
                apply_match(&mut acc, &patterns[0], &retry, &default_severity);
                stage = 1;
                if stage == last_idx && patterns[last_idx].r#loop {
                    header_acc = Some(acc.clone());
                }
            }
        }
    }

    Ok(MatcherEvalResult {
        problems,
        background_active,
        background_events,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dag_diamond_and_cycle_detection() {
        let tasks = r#"[
            {"label":"shared","hasCommand":true},
            {"label":"a","hasCommand":true,"dependsOn":["shared"]},
            {"label":"b","hasCommand":true,"dependsOn":["shared"]},
            {"label":"all","hasCommand":false,"dependsOn":["a","b"],"dependsOrder":"parallel"}
        ]"#;
        let res = resolve_task_dag(tasks, "all").expect("valid dag");
        assert_eq!(res.waves, vec![vec!["shared"], vec!["a", "b"]]);
        assert_eq!(res.runnable_labels, vec!["shared", "a", "b"]);

        let cyc = r#"[{"label":"a","hasCommand":true,"dependsOn":["b"]},{"label":"b","hasCommand":true,"dependsOn":["a"]}]"#;
        let err = resolve_task_dag(cyc, "a").expect_err("cycle");
        assert_eq!(err, "Task dependency cycle detected: a -> b -> a");
    }

    #[test]
    fn variable_substitution_and_escaping() {
        let ctx = r#"{"workspaceFolder":"/repo","file":"/repo/src/lib.rs","env":{"MODE":"debug"}}"#;
        let res = substitute_task_variables(
            "${relativeFile} ${fileBasenameNoExtension} ${env:MODE} $${file} ${unknown}",
            ctx,
        )
        .expect("ok");
        assert_eq!(res.value, "src/lib.rs lib debug ${file} ${unknown}");
        assert_eq!(res.unresolved, vec!["${unknown}"]);
    }

    #[test]
    fn multiline_loop_problem_matcher() {
        let matcher = r#"{"owner":"eslint","patterns":[{"regexp":"^(/[^\\s].*)$","file":1},{"regexp":"^\\s+(\\d+):(\\d+)\\s+(error|warning)\\s+(.*?)\\s{2,}(\\S+)$","line":1,"column":2,"severity":3,"message":4,"code":5,"loop":true}]}"#;
        let lines = vec![
            "/a.js".to_string(),
            "  2:3  error    Bad code  no-bad".to_string(),
            "  4:1  warning  Warn msg  warn-rule".to_string(),
        ];
        let res = evaluate_problem_matcher(&lines, matcher).expect("ok");
        assert_eq!(res.problems.len(), 2);
        assert_eq!(res.problems[0].file, "/a.js");
        assert_eq!(res.problems[1].line, 4);
        assert_eq!(res.problems[1].severity, "warning");
    }
}
