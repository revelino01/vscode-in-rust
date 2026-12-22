//! Task Problem Matcher registry and parser (`contributes.problemMatchers`, plus built-ins
//! `$tsc`, `$tsc-watch`, `$rustc`, `$gcc`, `$msCompile`, `$eslint-compact`, `$eslint-stylish`,
//! `$jshint`, `$jshint-stylish`, `$go`, `$lessCompile`, `$node-sass`, `$python`).

use crate::provider::DiagnosticCollectionManager;
use parking_lot::RwLock;
use regex::{Regex, RegexBuilder};
use rustcode_protocols::lsp::{
    DiagnosticCode, DiagnosticSeverity, LspDiagnostic, LspPosition, LspRange,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

const REGEX_SIZE_LIMIT_BYTES: usize = 256 * 1024;
const MAX_TRACEBACK_SKIP_LINES: usize = 8;

/// Strips ANSI CSI (`ESC [ ...`), OSC (`ESC ] ... BEL/ST`), and simple 2-byte `ESC` sequences
/// so problem matchers evaluate clean text even when tasks execute inside a live TTY.
pub fn strip_ansi_sequences(input: &str) -> String {
    if !input.as_bytes().contains(&0x1b) {
        return input.to_string();
    }
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == 0x1b {
            i += 1;
            if i >= bytes.len() {
                break;
            }
            match bytes[i] {
                b'[' => {
                    // CSI: ESC [ params intermediates final (0x40..=0x7E)
                    i += 1;
                    let params_start = i;
                    let mut final_byte = None;
                    while i < bytes.len() {
                        let b = bytes[i];
                        i += 1;
                        if (0x40..=0x7e).contains(&b) {
                            final_byte = Some(b);
                            break;
                        }
                    }
                    // Windows ConPTY repaints text with cursor moves instead of spaces and
                    // newlines, so keep their effect on the plain text.
                    match final_byte {
                        Some(b'C') => {
                            let params = &input[params_start..i - 1];
                            let count = params.parse::<usize>().unwrap_or(1).clamp(1, 512);
                            out.extend(std::iter::repeat_n(' ', count));
                        }
                        Some(b'H' | b'f' | b'E') if !out.is_empty() && !out.ends_with('\n') => {
                            out.push('\n');
                        }
                        _ => {}
                    }
                }
                b']' => {
                    // OSC: ESC ] ... (BEL 0x07 | ST ESC \)
                    i += 1;
                    while i < bytes.len() {
                        if bytes[i] == 0x07 {
                            i += 1;
                            break;
                        }
                        if bytes[i] == 0x1b && i + 1 < bytes.len() && bytes[i + 1] == b'\\' {
                            i += 2;
                            break;
                        }
                        i += 1;
                    }
                }
                b'(' | b')' | b'*' | b'+' => {
                    // Charset designation ESC ( X — advance past full UTF-8 scalar if non-ASCII.
                    i += 1;
                    if let Some(ch) = input[i..].chars().next() {
                        i += ch.len_utf8();
                    }
                }
                _ => {
                    if let Some(ch) = input[i..].chars().next() {
                        i += ch.len_utf8();
                    } else {
                        i = bytes.len();
                    }
                }
            }
            continue;
        }
        let start = i;
        while i < bytes.len() && bytes[i] != 0x1b {
            i += 1;
        }
        out.push_str(&input[start..i]);
    }
    out
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ProblemPattern {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub regexp: String,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub patterns: Vec<ProblemPattern>,
    #[serde(default)]
    pub file: Option<usize>,
    #[serde(default)]
    pub location: Option<usize>,
    #[serde(default)]
    pub line: Option<usize>,
    #[serde(default)]
    pub column: Option<usize>,
    #[serde(default)]
    pub end_line: Option<usize>,
    #[serde(default)]
    pub end_column: Option<usize>,
    #[serde(default)]
    pub severity: Option<usize>,
    #[serde(default)]
    pub code: Option<usize>,
    #[serde(default)]
    pub message: Option<usize>,
    #[serde(default)]
    pub r#loop: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(untagged)]
#[allow(clippy::large_enum_variant)]
pub enum ProblemPatternSpec {
    Name(String),
    Single(ProblemPattern),
    MultiLine(Vec<ProblemPattern>),
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(untagged)]
pub enum BackgroundPatternSpec {
    Regexp(String),
    Object { regexp: String },
}

impl BackgroundPatternSpec {
    pub fn as_regexp(&self) -> &str {
        match self {
            Self::Regexp(s) => s.as_str(),
            Self::Object { regexp } => regexp.as_str(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct BackgroundMatcher {
    #[serde(default)]
    pub active_on_start: Option<bool>,
    #[serde(default)]
    pub begins_pattern: Option<BackgroundPatternSpec>,
    #[serde(default)]
    pub ends_pattern: Option<BackgroundPatternSpec>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ProblemMatcherContribution {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub base: Option<String>,
    #[serde(default)]
    pub owner: Option<String>,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub severity: Option<String>,
    #[serde(default)]
    pub file_location: Option<serde_json::Value>,
    #[serde(default)]
    pub pattern: Option<ProblemPatternSpec>,
    #[serde(default)]
    pub background: Option<BackgroundMatcher>,
}

#[derive(Clone)]
struct CompiledMatcher {
    name: String,
    owner: String,
    source: String,
    default_severity: DiagnosticSeverity,
    patterns: Vec<(ProblemPattern, Regex)>,
}

/// `(activeOnStart, beginsPattern, endsPattern)` for a background problem matcher.
pub type CompiledBackgroundPatterns = (bool, Option<Regex>, Option<Regex>);

#[derive(Clone, Default)]
pub struct ProblemMatcherRegistry {
    matchers: Arc<RwLock<HashMap<String, ProblemMatcherContribution>>>,
}

impl ProblemMatcherRegistry {
    pub fn new() -> Self {
        let reg = Self::default();
        reg.register_builtin_matchers();
        reg
    }

    fn register_builtin_matchers(&self) {
        let builtins = [
            ProblemMatcherContribution {
                name: Some("tsc".to_string()),
                owner: Some("typescript".to_string()),
                source: Some("ts".to_string()),
                severity: Some("error".to_string()),
                pattern: Some(ProblemPatternSpec::Single(ProblemPattern {
                    regexp: r"^([^\s].*)\((\d+),(\d+)\):\s+(error|warning)\s+(TS\d+):\s+(.*)$"
                        .to_string(),
                    file: Some(1),
                    line: Some(2),
                    column: Some(3),
                    severity: Some(4),
                    code: Some(5),
                    message: Some(6),
                    ..Default::default()
                })),
                ..Default::default()
            },
            ProblemMatcherContribution {
                name: Some("tsc-watch".to_string()),
                base: Some("$tsc".to_string()),
                owner: Some("typescript".to_string()),
                source: Some("ts".to_string()),
                severity: Some("error".to_string()),
                background: Some(BackgroundMatcher {
                    active_on_start: Some(true),
                    begins_pattern: Some(BackgroundPatternSpec::Regexp(
                        r"^\s*(?:\d{1,2}:\d{2}:\d{2}\s*(?:AM|PM)?\s*-\s*)?(?:Starting compilation in watch mode|File change detected\. Starting incremental compilation)\.\.\."
                            .to_string(),
                    )),
                    ends_pattern: Some(BackgroundPatternSpec::Regexp(
                        r"^\s*(?:\d{1,2}:\d{2}:\d{2}\s*(?:AM|PM)?\s*-\s*)?Found \d+ errors?\. Watching for file changes\."
                            .to_string(),
                    )),
                }),
                ..Default::default()
            },
            ProblemMatcherContribution {
                name: Some("gcc".to_string()),
                owner: Some("cpp".to_string()),
                source: Some("gcc".to_string()),
                severity: Some("error".to_string()),
                pattern: Some(ProblemPatternSpec::Single(ProblemPattern {
                    regexp: r"^((?:[A-Za-z]:)?[^:\s][^:]*):(\d+)(?::(\d+))?:\s+(fatal error|error|warning|note):\s+(.*)$"
                        .to_string(),
                    file: Some(1),
                    line: Some(2),
                    column: Some(3),
                    severity: Some(4),
                    message: Some(5),
                    ..Default::default()
                })),
                ..Default::default()
            },
            ProblemMatcherContribution {
                name: Some("msCompile".to_string()),
                owner: Some("msCompile".to_string()),
                source: Some("msCompile".to_string()),
                severity: Some("error".to_string()),
                pattern: Some(ProblemPatternSpec::Single(ProblemPattern {
                    regexp: r"^\s*(?:\d+>)?([^\s].*?)\((\d+(?:,\d+(?:,\d+,\d+)?)?)\)\s*:\s+(?:fatal\s+)?(error|warning|info)\s+([A-Za-z_]*\d+)?\s*:\s*(.*)$"
                        .to_string(),
                    file: Some(1),
                    location: Some(2),
                    severity: Some(3),
                    code: Some(4),
                    message: Some(5),
                    ..Default::default()
                })),
                ..Default::default()
            },
            ProblemMatcherContribution {
                name: Some("eslint-compact".to_string()),
                owner: Some("eslint".to_string()),
                source: Some("eslint".to_string()),
                severity: Some("warning".to_string()),
                pattern: Some(ProblemPatternSpec::Single(ProblemPattern {
                    regexp: r"^(.+):\s+line\s+(\d+),\s+col\s+(\d+),\s+(Error|Warning)\s+-\s+(.+?)(?:\s+\(([^)]+)\))?\s*$"
                        .to_string(),
                    file: Some(1),
                    line: Some(2),
                    column: Some(3),
                    severity: Some(4),
                    message: Some(5),
                    code: Some(6),
                    ..Default::default()
                })),
                ..Default::default()
            },
            ProblemMatcherContribution {
                name: Some("eslint-stylish".to_string()),
                owner: Some("eslint".to_string()),
                source: Some("eslint".to_string()),
                severity: Some("warning".to_string()),
                pattern: Some(ProblemPatternSpec::MultiLine(vec![
                    ProblemPattern {
                        regexp: r"^([^\s].*)$".to_string(),
                        file: Some(1),
                        ..Default::default()
                    },
                    ProblemPattern {
                        regexp: r"^\s+(\d+):(\d+)\s+(error|warning)\s+(.+?)(?:\s{2,}(\S+))?\s*$"
                            .to_string(),
                        line: Some(1),
                        column: Some(2),
                        severity: Some(3),
                        message: Some(4),
                        code: Some(5),
                        r#loop: Some(true),
                        ..Default::default()
                    },
                ])),
                ..Default::default()
            },
            ProblemMatcherContribution {
                name: Some("jshint".to_string()),
                owner: Some("jshint".to_string()),
                source: Some("jshint".to_string()),
                severity: Some("warning".to_string()),
                pattern: Some(ProblemPatternSpec::Single(ProblemPattern {
                    regexp: r"^((?:[A-Za-z]:)?[^:\r\n]+):\s+line\s+(\d+),\s+col\s+(\d+),\s+(.+?)(?:\s+\(([EW]\d+)\))?\.?\s*$"
                        .to_string(),
                    file: Some(1),
                    line: Some(2),
                    column: Some(3),
                    message: Some(4),
                    code: Some(5),
                    ..Default::default()
                })),
                ..Default::default()
            },
            ProblemMatcherContribution {
                name: Some("jshint-stylish".to_string()),
                owner: Some("jshint".to_string()),
                source: Some("jshint".to_string()),
                severity: Some("warning".to_string()),
                pattern: Some(ProblemPatternSpec::MultiLine(vec![
                    ProblemPattern {
                        regexp: r"^([^\s].*)$".to_string(),
                        file: Some(1),
                        ..Default::default()
                    },
                    ProblemPattern {
                        regexp: r"^\s+line\s+(\d+)\s+col\s+(\d+)\s+(.+?)\s*$".to_string(),
                        line: Some(1),
                        column: Some(2),
                        message: Some(3),
                        r#loop: Some(true),
                        ..Default::default()
                    },
                ])),
                ..Default::default()
            },
            ProblemMatcherContribution {
                name: Some("go".to_string()),
                owner: Some("go".to_string()),
                source: Some("go".to_string()),
                severity: Some("error".to_string()),
                pattern: Some(ProblemPatternSpec::Single(ProblemPattern {
                    regexp: r"^\s*((?:[A-Za-z]:)?[^:\s][^:]*\.go):(\d+)(?::(\d+))?:\s*(.*)$"
                        .to_string(),
                    file: Some(1),
                    line: Some(2),
                    column: Some(3),
                    message: Some(4),
                    ..Default::default()
                })),
                ..Default::default()
            },
            ProblemMatcherContribution {
                name: Some("lessCompile".to_string()),
                owner: Some("less".to_string()),
                source: Some("less".to_string()),
                severity: Some("error".to_string()),
                pattern: Some(ProblemPatternSpec::Single(ProblemPattern {
                    regexp: r"^\s*(.+?)\s+in\s+(.+?)\s+on\s+line\s+(\d+),\s+column\s+(\d+):?\s*$"
                        .to_string(),
                    message: Some(1),
                    file: Some(2),
                    line: Some(3),
                    column: Some(4),
                    ..Default::default()
                })),
                ..Default::default()
            },
            ProblemMatcherContribution {
                name: Some("node-sass".to_string()),
                owner: Some("scss".to_string()),
                source: Some("node-sass".to_string()),
                severity: Some("error".to_string()),
                pattern: Some(ProblemPatternSpec::MultiLine(vec![
                    ProblemPattern {
                        regexp: r"^(?:(Error|Warning):\s+)(.*)$".to_string(),
                        severity: Some(1),
                        message: Some(2),
                        ..Default::default()
                    },
                    ProblemPattern {
                        regexp: r"^\s+on\s+line\s+(\d+)(?::(\d+))?\s+of\s+(.+?)\s*$".to_string(),
                        line: Some(1),
                        column: Some(2),
                        file: Some(3),
                        ..Default::default()
                    },
                ])),
                ..Default::default()
            },
            ProblemMatcherContribution {
                name: Some("python".to_string()),
                owner: Some("python".to_string()),
                source: Some("python".to_string()),
                severity: Some("error".to_string()),
                pattern: Some(ProblemPatternSpec::MultiLine(vec![
                    ProblemPattern {
                        regexp: r#"^\s*File "([^"]+)", line (\d+)(?:, in .*)?$"#.to_string(),
                        kind: Some("traceback".to_string()),
                        file: Some(1),
                        line: Some(2),
                        ..Default::default()
                    },
                    ProblemPattern {
                        regexp: r"^([A-Za-z_][A-Za-z0-9_.]*(?:Error|Exception|Warning))(?::\s*(.*))?$"
                            .to_string(),
                        code: Some(1),
                        message: Some(2),
                        ..Default::default()
                    },
                ])),
                ..Default::default()
            },
            ProblemMatcherContribution {
                name: Some("rustc".to_string()),
                owner: Some("rustc".to_string()),
                source: Some("rustc".to_string()),
                severity: Some("error".to_string()),
                pattern: Some(ProblemPatternSpec::MultiLine(vec![
                    ProblemPattern {
                        regexp: r"^(error|warning|warn|note)(?:\[(.*?)\])?:\s+(.*?)\s*$".to_string(),
                        severity: Some(1),
                        code: Some(2),
                        message: Some(3),
                        ..Default::default()
                    },
                    ProblemPattern {
                        regexp: r"^\s*-->\s+(.+?):(\d+):(\d+)\s*$".to_string(),
                        file: Some(1),
                        line: Some(2),
                        column: Some(3),
                        ..Default::default()
                    },
                ])),
                ..Default::default()
            },
        ];

        for m in builtins {
            let _ = self.register(m);
        }
    }

    pub fn normalize_name(name: &str) -> String {
        name.trim().trim_start_matches('$').to_string()
    }

    pub fn register(&self, matcher: ProblemMatcherContribution) -> Result<String, String> {
        let name = matcher
            .name
            .as_deref()
            .or(matcher.base.as_deref())
            .map(Self::normalize_name)
            .filter(|n| !n.is_empty())
            .ok_or_else(|| "ProblemMatcher must specify a non-empty name".to_string())?;
        // Validate regex compilation eagerly with bounded compiled size.
        let _ = self.compile_contribution(&name, &matcher)?;
        self.matchers.write().insert(name.clone(), matcher);
        Ok(name)
    }

    pub fn list_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.matchers.read().keys().cloned().collect();
        names.sort();
        names
    }

    pub fn get(&self, name: &str) -> Option<ProblemMatcherContribution> {
        self.matchers.read().get(&Self::normalize_name(name)).cloned()
    }

    fn merge_with_base(
        &self,
        entry: ProblemMatcherContribution,
        map: &HashMap<String, ProblemMatcherContribution>,
    ) -> ProblemMatcherContribution {
        if let Some(base_name) = &entry.base {
            let base_key = Self::normalize_name(base_name);
            if let Some(base) = map.get(&base_key).cloned() {
                let base = if base.base.is_some() {
                    self.merge_with_base(base, map)
                } else {
                    base
                };
                return ProblemMatcherContribution {
                    name: entry.name.or(base.name),
                    base: entry.base,
                    owner: entry.owner.or(base.owner),
                    source: entry.source.or(base.source),
                    severity: entry.severity.or(base.severity),
                    file_location: entry.file_location.or(base.file_location),
                    pattern: entry.pattern.or(base.pattern),
                    background: entry.background.or(base.background),
                };
            }
        }
        entry
    }

    pub fn resolve_contribution(&self, name: &str) -> Result<ProblemMatcherContribution, String> {
        let key = Self::normalize_name(name);
        let map = self.matchers.read();
        let entry = map
            .get(&key)
            .cloned()
            .ok_or_else(|| format!("Unknown problem matcher '{}'", name))?;
        Ok(self.merge_with_base(entry, &map))
    }

    pub fn resolve_contribution_inline(
        &self,
        contrib: &ProblemMatcherContribution,
    ) -> Result<ProblemMatcherContribution, String> {
        let map = self.matchers.read();
        if let Some(base_name) = &contrib.base {
            let base_key = Self::normalize_name(base_name);
            if !map.contains_key(&base_key) {
                return Err(format!("Unknown base problem matcher '{}'", base_name));
            }
        }
        Ok(self.merge_with_base(contrib.clone(), &map))
    }

    pub fn resolve_owner_for_name(&self, name: &str) -> Option<String> {
        self.resolve_contribution(name)
            .ok()
            .and_then(|c| c.owner.or(c.name))
            .map(|s| Self::normalize_name(&s))
            .filter(|s| !s.is_empty())
    }

    pub fn resolve_owner_for_contribution(&self, contrib: &ProblemMatcherContribution) -> Option<String> {
        self.resolve_contribution_inline(contrib)
            .ok()
            .and_then(|c| c.owner.or(c.name).or(c.source))
            .map(|s| Self::normalize_name(&s))
            .filter(|s| !s.is_empty())
    }

    /// Compile a matcher's `background` section into
    /// `(activeOnStart, beginsPattern, endsPattern)`.
    pub fn compile_background(
        &self,
        contrib: &ProblemMatcherContribution,
    ) -> Result<Option<CompiledBackgroundPatterns>, String> {
        let resolved = self.resolve_contribution_inline(contrib)?;
        let Some(bg) = resolved.background else {
            return Ok(None);
        };
        let active_on_start = bg.active_on_start.unwrap_or(false);
        let begins = match bg.begins_pattern {
            Some(spec) => Some(
                RegexBuilder::new(spec.as_regexp())
                    .size_limit(REGEX_SIZE_LIMIT_BYTES)
                    .build()
                    .map_err(|e| format!("Invalid background beginsPattern regex: {}", e))?,
            ),
            None => None,
        };
        let ends = match bg.ends_pattern {
            Some(spec) => Some(
                RegexBuilder::new(spec.as_regexp())
                    .size_limit(REGEX_SIZE_LIMIT_BYTES)
                    .build()
                    .map_err(|e| format!("Invalid background endsPattern regex: {}", e))?,
            ),
            None => None,
        };
        Ok(Some((active_on_start, begins, ends)))
    }

    fn compile_contribution(
        &self,
        name: &str,
        contrib: &ProblemMatcherContribution,
    ) -> Result<CompiledMatcher, String> {
        let raw_patterns = match &contrib.pattern {
            Some(ProblemPatternSpec::Single(p)) => vec![p.clone()],
            Some(ProblemPatternSpec::MultiLine(list)) => list.clone(),
            Some(ProblemPatternSpec::Name(ref_name)) => {
                let ref_contrib = self.resolve_contribution(ref_name)?;
                match ref_contrib.pattern {
                    Some(ProblemPatternSpec::Single(p)) => vec![p],
                    Some(ProblemPatternSpec::MultiLine(list)) => list,
                    _ => return Err(format!("Referenced problem pattern '{}' missing", ref_name)),
                }
            }
            None => {
                if let Some(base) = &contrib.base {
                    let base_contrib = self.resolve_contribution(base)?;
                    match base_contrib.pattern {
                        Some(ProblemPatternSpec::Single(p)) => vec![p],
                        Some(ProblemPatternSpec::MultiLine(list)) => list,
                        _ => Vec::new(),
                    }
                } else {
                    Vec::new()
                }
            }
        };

        let mut flattened_patterns = Vec::new();
        for pat in raw_patterns {
            if pat.regexp.is_empty() && !pat.patterns.is_empty() {
                flattened_patterns.extend(pat.patterns);
            } else if !pat.regexp.is_empty() {
                flattened_patterns.push(pat);
            }
        }

        let mut compiled = Vec::with_capacity(flattened_patterns.len());
        for pat in flattened_patterns {
            let re = RegexBuilder::new(&pat.regexp)
                .size_limit(REGEX_SIZE_LIMIT_BYTES)
                .build()
                .map_err(|e| format!("Invalid problem matcher regex in '{}': {}", name, e))?;
            compiled.push((pat, re));
        }

        Ok(CompiledMatcher {
            name: Self::normalize_name(name),
            owner: contrib
                .owner
                .clone()
                .unwrap_or_else(|| Self::normalize_name(name)),
            source: contrib
                .source
                .clone()
                .unwrap_or_else(|| Self::normalize_name(name)),
            default_severity: parse_severity_str(contrib.severity.as_deref()),
            patterns: compiled,
        })
    }

    pub fn parse_output(
        &self,
        matcher_name: &str,
        workspace_root: Option<&Path>,
        output: &str,
    ) -> Result<(String, HashMap<String, Vec<LspDiagnostic>>), String> {
        let contrib = self.resolve_contribution(matcher_name)?;
        self.parse_output_resolved(matcher_name, &contrib, workspace_root, output)
    }

    pub fn parse_output_contribution(
        &self,
        contrib: &ProblemMatcherContribution,
        workspace_root: Option<&Path>,
        output: &str,
    ) -> Result<(String, HashMap<String, Vec<LspDiagnostic>>), String> {
        let resolved = self.resolve_contribution_inline(contrib)?;
        let fallback_name = resolved
            .name
            .as_deref()
            .or(resolved.owner.as_deref())
            .or(resolved.source.as_deref())
            .unwrap_or("task");
        self.parse_output_resolved(fallback_name, &resolved, workspace_root, output)
    }

    fn parse_output_resolved(
        &self,
        matcher_name: &str,
        contrib: &ProblemMatcherContribution,
        workspace_root: Option<&Path>,
        output: &str,
    ) -> Result<(String, HashMap<String, Vec<LspDiagnostic>>), String> {
        let compiled = self.compile_contribution(matcher_name, contrib)?;
        let effective_base = resolve_file_location_base(contrib.file_location.as_ref(), workspace_root);
        let mut by_uri: HashMap<String, Vec<LspDiagnostic>> = HashMap::new();
        if compiled.patterns.is_empty() {
            return Ok((compiled.owner, by_uri));
        }

        let cleaned_output = strip_ansi_sequences(output);
        let lines: Vec<&str> = cleaned_output.lines().collect();
        let pat_count = compiled.patterns.len();
        let last_loops = pat_count >= 2 && compiled.patterns[pat_count - 1].0.r#loop == Some(true);
        let is_traceback =
            pat_count == 2 && compiled.patterns[0].0.kind.as_deref() == Some("traceback");
        let mut idx = 0usize;

        while idx < lines.len() {
            if is_traceback {
                let (head_pat, head_re) = &compiled.patterns[0];
                let head_line = lines[idx].trim_end_matches('\r');
                if let Some(head_caps) = head_re.captures(head_line) {
                    let mut acc = ProblemAccumulator::new(compiled.default_severity);
                    acc.apply(head_pat, &head_caps);
                    // Scan ahead skipping indented source/caret lines (Python 3.8–3.13 tracebacks)
                    let (tail_pat, tail_re) = &compiled.patterns[1];
                    let mut found_end = None;
                    let limit = (idx + 1 + MAX_TRACEBACK_SKIP_LINES).min(lines.len());
                    for (probe, raw_probe) in lines.iter().enumerate().take(limit).skip(idx + 1) {
                        let probe_line = raw_probe.trim_end_matches('\r');
                        if head_re.is_match(probe_line) {
                            // Another frame starts before the exception — advance to that frame.
                            break;
                        }
                        if let Some(tail_caps) = tail_re.captures(probe_line) {
                            acc.apply(tail_pat, &tail_caps);
                            if acc.message.as_deref().is_none_or(|m| m.is_empty()) {
                                acc.message = acc.code.clone();
                            }
                            if let Some(code) = acc.code.as_deref() {
                                if code.ends_with("Warning") {
                                    acc.severity = DiagnosticSeverity::Warning;
                                }
                            }
                            found_end = Some(probe + 1);
                            break;
                        }
                        // Only skip indented source/caret lines or blank lines within a frame.
                        if !probe_line.is_empty() && !probe_line.starts_with([' ', '\t']) {
                            break;
                        }
                    }
                    if let Some(next_idx) = found_end {
                        acc.push_into(&compiled, effective_base.as_deref(), &mut by_uri);
                        idx = next_idx;
                        continue;
                    }
                }
                idx += 1;
                continue;
            }

            if last_loops {
                let header_count = pat_count - 1;
                if idx + header_count >= lines.len() {
                    break;
                }
                let mut header_acc = ProblemAccumulator::new(compiled.default_severity);
                let mut header_ok = true;
                for offset in 0..header_count {
                    let (pat, re) = &compiled.patterns[offset];
                    let line_str = lines[idx + offset].trim_end_matches('\r');
                    if let Some(caps) = re.captures(line_str) {
                        header_acc.apply(pat, &caps);
                    } else {
                        header_ok = false;
                        break;
                    }
                }
                if header_ok {
                    let (loop_pat, loop_re) = &compiled.patterns[pat_count - 1];
                    let mut cursor = idx + header_count;
                    let mut matched_any = 0usize;
                    while cursor < lines.len() {
                        let line_str = lines[cursor].trim_end_matches('\r');
                        if let Some(caps) = loop_re.captures(line_str) {
                            let mut item_acc = header_acc.clone();
                            item_acc.apply(loop_pat, &caps);
                            item_acc.push_into(&compiled, effective_base.as_deref(), &mut by_uri);
                            matched_any += 1;
                            cursor += 1;
                        } else {
                            break;
                        }
                    }
                    if matched_any > 0 {
                        idx = cursor;
                        continue;
                    }
                }
                idx += 1;
                continue;
            }

            let mut acc = ProblemAccumulator::new(compiled.default_severity);
            let mut matched_all = true;
            for offset in 0..pat_count {
                if idx + offset >= lines.len() {
                    matched_all = false;
                    break;
                }
                let (pat, re) = &compiled.patterns[offset];
                let line_str = lines[idx + offset].trim_end_matches('\r');
                let Some(caps) = re.captures(line_str) else {
                    matched_all = false;
                    break;
                };
                acc.apply(pat, &caps);
            }

            if matched_all {
                acc.push_into(&compiled, effective_base.as_deref(), &mut by_uri);
                idx += pat_count;
            } else {
                idx += 1;
            }
        }

        let _ = &compiled.name;
        Ok((compiled.owner, by_uri))
    }

    pub fn apply_task_output_to_diagnostics(
        &self,
        matcher_name: &str,
        workspace_root: Option<&Path>,
        output: &str,
        diagnostics: &DiagnosticCollectionManager,
    ) -> Result<usize, String> {
        let (owner, by_uri) = self.parse_output(matcher_name, workspace_root, output)?;
        let mut total = 0usize;
        for (uri, diags) in by_uri {
            total += diags.len();
            diagnostics.set_diagnostics(&owner, &uri, diags);
        }
        Ok(total)
    }

    pub fn apply_contribution_output_to_diagnostics(
        &self,
        contrib: &ProblemMatcherContribution,
        workspace_root: Option<&Path>,
        output: &str,
        diagnostics: &DiagnosticCollectionManager,
    ) -> Result<(String, usize), String> {
        let (owner, by_uri) = self.parse_output_contribution(contrib, workspace_root, output)?;
        let mut total = 0usize;
        for (uri, diags) in by_uri {
            total += diags.len();
            diagnostics.set_diagnostics(&owner, &uri, diags);
        }
        Ok((owner, total))
    }
}

#[derive(Clone)]
struct ProblemAccumulator {
    file: Option<String>,
    line: u32,
    col: u32,
    end_line: Option<u32>,
    end_col: Option<u32>,
    severity: DiagnosticSeverity,
    explicit_severity: bool,
    code: Option<String>,
    message: Option<String>,
}

impl ProblemAccumulator {
    fn new(default_severity: DiagnosticSeverity) -> Self {
        Self {
            file: None,
            line: 1,
            col: 1,
            end_line: None,
            end_col: None,
            severity: default_severity,
            explicit_severity: false,
            code: None,
            message: None,
        }
    }

    fn apply(&mut self, pat: &ProblemPattern, caps: &regex::Captures<'_>) {
        if let Some(g) = pat.file.and_then(|i| caps.get(i)) {
            self.file = Some(g.as_str().trim().to_string());
        }
        if let Some(g) = pat.location.and_then(|i| caps.get(i)) {
            let nums: Vec<u32> = g
                .as_str()
                .split(|c: char| !c.is_ascii_digit())
                .filter(|s| !s.is_empty())
                .filter_map(|s| s.parse::<u32>().ok())
                .collect();
            if let Some(&l) = nums.first() {
                self.line = l.max(1);
            }
            if let Some(&c) = nums.get(1) {
                self.col = c.max(1);
            }
            if let Some(&el) = nums.get(2) {
                self.end_line = Some(el.max(1));
            }
            if let Some(&ec) = nums.get(3) {
                self.end_col = Some(ec.max(1));
            }
        }
        if let Some(g) = pat.line.and_then(|i| caps.get(i)) {
            self.line = g.as_str().parse::<u32>().unwrap_or(1).max(1);
        }
        if let Some(g) = pat.column.and_then(|i| caps.get(i)) {
            self.col = g.as_str().parse::<u32>().unwrap_or(1).max(1);
        }
        if let Some(g) = pat.end_line.and_then(|i| caps.get(i)) {
            self.end_line = g.as_str().parse::<u32>().ok().map(|v| v.max(1));
        }
        if let Some(g) = pat.end_column.and_then(|i| caps.get(i)) {
            self.end_col = g.as_str().parse::<u32>().ok().map(|v| v.max(1));
        }
        if let Some(g) = pat.severity.and_then(|i| caps.get(i)) {
            self.severity = parse_severity_str(Some(g.as_str()));
            self.explicit_severity = true;
        }
        if let Some(g) = pat.code.and_then(|i| caps.get(i)) {
            let c = g.as_str().trim();
            if !c.is_empty() {
                self.code = Some(c.to_string());
                if !self.explicit_severity {
                    if c.starts_with('E') && c[1..].bytes().all(|b| b.is_ascii_digit()) {
                        self.severity = DiagnosticSeverity::Error;
                    } else if c.starts_with('W') && c[1..].bytes().all(|b| b.is_ascii_digit()) {
                        self.severity = DiagnosticSeverity::Warning;
                    }
                }
            }
        }
        if let Some(g) = pat.message.and_then(|i| caps.get(i)) {
            self.message = Some(g.as_str().trim().to_string());
        }
    }

    fn push_into(
        self,
        compiled: &CompiledMatcher,
        effective_base: Option<&Path>,
        by_uri: &mut HashMap<String, Vec<LspDiagnostic>>,
    ) {
        if let (Some(file_str), Some(message)) = (self.file, self.message) {
            if file_str.is_empty() {
                return;
            }
            let uri = resolve_problem_file_uri(&file_str, effective_base);
            let start = LspPosition::new(self.line.saturating_sub(1), self.col.saturating_sub(1));
            let end = LspPosition::new(
                self.end_line.unwrap_or(self.line).saturating_sub(1),
                self.end_col.unwrap_or(self.col).saturating_sub(1),
            );
            by_uri.entry(uri).or_default().push(LspDiagnostic {
                range: LspRange::new(start, end),
                severity: Some(self.severity),
                message,
                source: Some(compiled.source.clone()),
                code: self.code.map(DiagnosticCode::String),
            });
        }
    }
}

fn resolve_file_location_base(
    file_location: Option<&serde_json::Value>,
    workspace_root: Option<&Path>,
) -> Option<std::path::PathBuf> {
    let base_fallback = workspace_root.map(Path::to_path_buf);
    let Some(loc) = file_location else {
        return base_fallback;
    };
    match loc {
        serde_json::Value::String(mode) if mode == "absolute" => None,
        serde_json::Value::Array(arr) => {
            let mode = arr.first().and_then(|v| v.as_str()).unwrap_or("");
            if mode == "absolute" {
                return None;
            }
            if let Some(sub) = arr.get(1).and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                let sub_path = Path::new(sub);
                if sub_path.is_absolute() {
                    return Some(sub_path.to_path_buf());
                }
                if let Some(root) = workspace_root {
                    return Some(root.join(sub_path));
                }
                return Some(sub_path.to_path_buf());
            }
            base_fallback
        }
        _ => base_fallback,
    }
}

fn parse_severity_str(raw: Option<&str>) -> DiagnosticSeverity {
    match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("warning" | "warn") => DiagnosticSeverity::Warning,
        Some("info" | "note" | "information") => DiagnosticSeverity::Information,
        Some("hint") => DiagnosticSeverity::Hint,
        _ => DiagnosticSeverity::Error,
    }
}

fn resolve_problem_file_uri(file_str: &str, workspace_root: Option<&Path>) -> String {
    if rustcode_platform::is_file_uri(file_str) {
        return file_str.to_string();
    }
    let p = Path::new(file_str);
    let resolved = if p.is_absolute() {
        p.to_path_buf()
    } else if let Some(root) = workspace_root {
        root.join(p)
    } else {
        p.to_path_buf()
    };
    rustcode_platform::path_to_file_uri(&resolved)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rustc_matcher_reads_cargo_output_from_a_windows_terminal() {
        let reg = ProblemMatcherRegistry::new();
        let ws = Path::new("/repo");
        let main_uri = rustcode_platform::path_to_file_uri(&ws.join("src/main.rs"));
        // The same E0308 build failure as a TTY shows it: coloured, with trailing padding,
        // and repainted by ConPTY with cursor moves instead of spaces and newlines.
        let outputs = [
            "   Compiling demo v0.1.0 (/repo)\r\nerror[E0308]: mismatched types\r\n --> src/main.rs:4:18   \r\n  |\r\n",
            "\x1b[0m\x1b[1m\x1b[38;5;9merror[E0308]\x1b[0m\x1b[0m\x1b[1m: mismatched types\x1b[0m\n\x1b[0m \x1b[0m\x1b[0m\x1b[1m\x1b[38;5;12m--> \x1b[0m\x1b[0msrc/main.rs:4:18\x1b[0m\n",
            "error[E0308]:\x1b[1Cmismatched\x1b[1Ctypes\r\n\x1b[1C-->\x1b[1Csrc/main.rs:4:18\r\n",
            "\x1b[H\x1b[2Jerror[E0308]: mismatched types\x1b[2;1H --> src/main.rs:4:18\x1b[3;1H  |",
        ];
        for output in outputs {
            let (_, by_uri) = reg.parse_output("$rustc", Some(ws), output).unwrap();
            let diags = by_uri.get(&main_uri).unwrap_or_else(|| panic!("no match in {output:?}"));
            assert_eq!(diags.len(), 1);
            assert_eq!(diags[0].message, "mismatched types");
            assert_eq!(diags[0].code, Some(DiagnosticCode::String("E0308".into())));
            assert_eq!(diags[0].range.start.line, 3);
            assert_eq!(diags[0].range.start.character, 17);
        }

        // Clippy and plain warnings have no `[code]`.
        let (_, by_uri) = reg
            .parse_output("$rustc", Some(ws), "warning: unused variable: `x`\n --> src/main.rs:2:9\n")
            .unwrap();
        assert_eq!(by_uri[&main_uri][0].severity, Some(DiagnosticSeverity::Warning));
    }

    #[test]
    fn strip_ansi_keeps_cursor_moves_as_spaces_and_line_breaks() {
        assert_eq!(strip_ansi_sequences("a\x1b[3Cb"), "a   b");
        assert_eq!(strip_ansi_sequences("a\x1b[Cb"), "a b");
        assert_eq!(strip_ansi_sequences("\x1b[Hone\x1b[2;1Htwo"), "one\ntwo");
        assert_eq!(strip_ansi_sequences("one\r\n\x1b[2;1Htwo"), "one\r\ntwo");
    }

    #[test]
    fn test_builtin_problem_matchers_feed_diagnostics() {
        let reg = ProblemMatcherRegistry::new();
        let diags = DiagnosticCollectionManager::new();
        let ws = Path::new("/repo");

        let tsc_output = "\
src/index.ts(12,5): error TS2322: Type 'string' is not assignable to type 'number'.\n\
src/util.ts(4,1): warning TS6133: 'x' is declared but its value is never read.\n";
        let count_tsc = reg
            .apply_task_output_to_diagnostics("$tsc", Some(ws), tsc_output, &diags)
            .unwrap();
        assert_eq!(count_tsc, 2);
        let idx_diags = diags.get_diagnostics_for_uri(&rustcode_platform::path_to_file_uri(
            &ws.join("src/index.ts"),
        ));
        assert_eq!(idx_diags.len(), 1);
        assert_eq!(idx_diags[0].range.start.line, 11);
        assert_eq!(idx_diags[0].range.start.character, 4);
        assert_eq!(idx_diags[0].severity, Some(DiagnosticSeverity::Error));
        assert_eq!(
            idx_diags[0].code,
            Some(DiagnosticCode::String("TS2322".into()))
        );

        let rustc_output = "\
error[E0308]: mismatched types\n \
 --> src/main.rs:8:12\n";
        let count_rustc = reg
            .apply_task_output_to_diagnostics("$rustc", Some(ws), rustc_output, &diags)
            .unwrap();
        assert_eq!(count_rustc, 1);
        let main_diags = diags.get_diagnostics_for_uri(&rustcode_platform::path_to_file_uri(
            &ws.join("src/main.rs"),
        ));
        assert_eq!(main_diags.len(), 1);
        assert_eq!(main_diags[0].range.start.line, 7);
        assert_eq!(main_diags[0].range.start.character, 11);
    }

    #[test]
    fn test_expanded_builtin_problem_matchers_and_ansi_stripping() {
        let reg = ProblemMatcherRegistry::new();
        let ws = Path::new("/repo");

        // All 13 required built-in matchers are registered
        for name in [
            "tsc",
            "tsc-watch",
            "rustc",
            "gcc",
            "msCompile",
            "eslint-compact",
            "eslint-stylish",
            "jshint",
            "jshint-stylish",
            "go",
            "lessCompile",
            "node-sass",
            "python",
        ] {
            assert!(
                reg.get(name).is_some(),
                "missing built-in problem matcher ${name}"
            );
        }

        // $msCompile with 1> prefix and 4-part location range
        let (_, ms) = reg
            .parse_output(
                "$msCompile",
                Some(ws),
                "  1>src/Program.cs(14,3,14,18): error CS0103: The name 'foo' does not exist\n",
            )
            .unwrap();
        let cs_diags = &ms[&rustcode_platform::path_to_file_uri(&ws.join("src/Program.cs"))];
        assert_eq!(cs_diags.len(), 1);
        assert_eq!(cs_diags[0].range.start, LspPosition::new(13, 2));
        assert_eq!(cs_diags[0].range.end, LspPosition::new(13, 17));
        assert_eq!(cs_diags[0].code, Some(DiagnosticCode::String("CS0103".into())));

        // $eslint-compact with rule code and ANSI colors
        let (_, ec) = reg
            .parse_output(
                "$eslint-compact",
                Some(ws),
                "\x1b[31msrc/a.js: line 3, col 9, Error - Unexpected var (no-var)\x1b[0m\n",
            )
            .unwrap();
        let ec_d = &ec[&rustcode_platform::path_to_file_uri(&ws.join("src/a.js"))][0];
        assert_eq!(ec_d.range.start, LspPosition::new(2, 8));
        assert_eq!(ec_d.code, Some(DiagnosticCode::String("no-var".into())));

        // $eslint-stylish multi-line looping matcher
        let stylish = concat!(
            "src/app.ts\n",
            "  10:5  error    Unexpected console statement  no-console\n",
            "  14:1  warning  Missing semicolon             semi\n",
            "\n",
            "src/util.ts\n",
            "  2:3   error    Unused variable               no-unused-vars\n",
        );
        let (_, es) = reg.parse_output("$eslint-stylish", Some(ws), stylish).unwrap();
        assert_eq!(
            es[&rustcode_platform::path_to_file_uri(&ws.join("src/app.ts"))].len(),
            2
        );
        assert_eq!(
            es[&rustcode_platform::path_to_file_uri(&ws.join("src/util.ts"))].len(),
            1
        );

        // $jshint single-line with E/W code severity inference
        let (_, jh) = reg
            .parse_output(
                "$jshint",
                Some(ws),
                "src/legacy.js: line 7, col 12, Missing semicolon. (W033)\nsrc/legacy.js: line 9, col 1, Unclosed string. (E015)\n",
            )
            .unwrap();
        let jh_list = &jh[&rustcode_platform::path_to_file_uri(&ws.join("src/legacy.js"))];
        assert_eq!(jh_list.len(), 2);
        assert_eq!(jh_list[0].severity, Some(DiagnosticSeverity::Warning));
        assert_eq!(jh_list[1].severity, Some(DiagnosticSeverity::Error));

        // $jshint-stylish looping matcher
        let (_, jhs) = reg
            .parse_output(
                "$jshint-stylish",
                Some(ws),
                "src/old.js\n  line 4  col 8  'x' is not defined.\n  line 9  col 2  Missing semicolon.\n",
            )
            .unwrap();
        assert_eq!(
            jhs[&rustcode_platform::path_to_file_uri(&ws.join("src/old.js"))].len(),
            2
        );

        // $go
        let (_, go) = reg
            .parse_output(
                "$go",
                Some(ws),
                "cmd/main.go:22:14: undefined: fmt.Printl\ncmd/main.go:30: syntax error\n",
            )
            .unwrap();
        let go_list = &go[&rustcode_platform::path_to_file_uri(&ws.join("cmd/main.go"))];
        assert_eq!(go_list.len(), 2);
        assert_eq!(go_list[0].range.start, LspPosition::new(21, 13));
        assert_eq!(go_list[1].range.start, LspPosition::new(29, 0));

        // $lessCompile
        let (_, less) = reg
            .parse_output(
                "$lessCompile",
                Some(ws),
                "NameError: variable @accent is undefined in styles/site.less on line 18, column 4:\n",
            )
            .unwrap();
        let less_d = &less[&rustcode_platform::path_to_file_uri(&ws.join("styles/site.less"))][0];
        assert_eq!(less_d.range.start, LspPosition::new(17, 3));

        // $node-sass
        let (_, sass) = reg
            .parse_output(
                "$node-sass",
                Some(ws),
                "Error: Undefined variable: \"$primary\".\n        on line 6:12 of styles/theme.scss\n",
            )
            .unwrap();
        let sass_d = &sass[&rustcode_platform::path_to_file_uri(&ws.join("styles/theme.scss"))][0];
        assert_eq!(sass_d.range.start, LspPosition::new(5, 11));

        // $python traceback (including Python 3.11+ caret lines)
        let py_tb = concat!(
            "Traceback (most recent call last):\n",
            "  File \"src/runner.py\", line 42, in run\n",
            "    return compute(0)\n",
            "  File \"src/math_ops.py\", line 12, in compute\n",
            "    return 1 / x\n",
            "           ~~^~~\n",
            "ZeroDivisionError: division by zero\n",
        );
        let (_, py) = reg.parse_output("$python", Some(ws), py_tb).unwrap();
        let py_d = &py[&rustcode_platform::path_to_file_uri(&ws.join("src/math_ops.py"))][0];
        assert_eq!(py_d.range.start.line, 11);
        assert_eq!(
            py_d.code,
            Some(DiagnosticCode::String("ZeroDivisionError".into()))
        );
        assert_eq!(py_d.message, "division by zero");

        // UTF-8 safety: ESC followed by multi-byte UTF-8 characters must never panic
        assert_eq!(strip_ansi_sequences("\x1béok"), "ok");
        assert_eq!(strip_ansi_sequences("\x1b(éok"), "ok");
        assert_eq!(strip_ansi_sequences("\x1b[31mhél\x1b[0mlo\x1b"), "héllo");
    }
}
