//! Fast in-process cross-folder search and replace engine powered by `ripgrep`
//! (`ignore` + `grep-regex` + `grep-searcher`) and `nucleo-matcher` file ranking.

use crate::workspace::WorkspaceFolder;
use grep_matcher::Matcher as GrepMatcher;
use grep_regex::RegexMatcherBuilder;
use grep_searcher::{sinks::UTF8, BinaryDetection, SearcherBuilder};
use ignore::overrides::{Override, OverrideBuilder};
use ignore::{DirEntry, ParallelVisitor, ParallelVisitorBuilder, WalkBuilder, WalkState};
use nucleo_matcher::pattern::{AtomKind, CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher as NucleoMatcher, Utf32Str};
use rustcode_platform::configuration::ConfigurationService;
use serde_json::Value;
use std::borrow::Cow;
use std::cmp::Reverse;
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
#[cfg(any(windows, unix))]
use std::sync::Condvar;
use std::sync::Mutex;

#[derive(Debug, Clone)]
pub struct SearchQuery {
    pub query: String,
    pub is_regex: bool,
    pub match_case: bool,
    pub match_whole_word: bool,
    pub files_to_include: Vec<String>,
    pub files_to_exclude: Vec<String>,
    pub max_results: usize,
    pub smart_case: bool,
    pub include_hidden: bool,
    pub use_gitignore: bool,
    /// Number of surrounding context lines to capture before each match.
    pub context_lines_before: usize,
    /// Number of surrounding context lines to capture after each match.
    pub context_lines_after: usize,
    /// Restrict search strictly to currently open editor buffers.
    pub only_open_editors: bool,
    /// Whether to apply workspace `search.exclude` / `files.exclude` config settings.
    pub use_exclude_settings: bool,
}

impl Default for SearchQuery {
    fn default() -> Self {
        Self {
            query: String::new(),
            is_regex: false,
            match_case: false,
            match_whole_word: false,
            files_to_include: Vec::new(),
            files_to_exclude: Vec::new(),
            max_results: 2000,
            smart_case: false,
            include_hidden: false,
            use_gitignore: true,
            context_lines_before: 0,
            context_lines_after: 0,
            only_open_editors: false,
            use_exclude_settings: true,
        }
    }
}

impl SearchQuery {
    /// Apply `files.exclude`, `search.exclude` (honoring `false` overrides), and
    /// `search.useIgnoreFiles` from `config` onto this query.
    pub fn apply_config(&mut self, config: &ConfigurationService, resource: Option<&Path>) {
        let (excludes, use_ignore_files) = resolve_search_config_excludes(config, resource);
        self.use_gitignore = use_ignore_files;
        if self.use_exclude_settings {
            self.files_to_exclude = excludes;
        }
    }
}

/// Merge VS Code `files.exclude` and `search.exclude` JSON maps into effective exclude globs.
///
/// Entries in `search.exclude` override `files.exclude`; setting a glob to `false` in
/// `search.exclude` (or in a higher-priority config layer) explicitly removes that exclusion.
pub fn merge_exclude_patterns(
    files_exclude: Option<&Value>,
    search_exclude: Option<&Value>,
) -> Vec<String> {
    let mut effective: BTreeMap<String, bool> = BTreeMap::new();
    let mut apply_map = |val: Option<&Value>| {
        let Some(map) = val.and_then(Value::as_object) else {
            return;
        };
        for (glob, rule) in map {
            let trimmed = glob.trim();
            if trimmed.is_empty() {
                continue;
            }
            match rule {
                Value::Bool(enabled) => {
                    effective.insert(trimmed.to_string(), *enabled);
                }
                // VS Code sibling-condition object `{ "when": "$(basename).ts" }` counts as active exclude.
                Value::Object(_) => {
                    effective.insert(trimmed.to_string(), true);
                }
                _ => {}
            }
        }
    };

    apply_map(files_exclude);
    apply_map(search_exclude);

    effective
        .into_iter()
        .filter_map(|(glob, enabled)| enabled.then_some(glob))
        .collect()
}

/// Resolve merged `(exclude_globs, use_ignore_files)` from `ConfigurationService`
/// (`files.exclude` + `search.exclude` with `false` overrides + `search.useIgnoreFiles`).
pub fn resolve_search_config_excludes(
    config: &ConfigurationService,
    resource: Option<&Path>,
) -> (Vec<String>, bool) {
    let files_exclude = config.get_value_for_resource("files.exclude", resource);
    let search_exclude = config.get_value_for_resource("search.exclude", resource);
    let excludes = merge_exclude_patterns(files_exclude.as_ref(), search_exclude.as_ref());
    let use_ignore_files = config
        .get_for_resource::<bool>("search.useIgnoreFiles", resource)
        .unwrap_or(true);
    (excludes, use_ignore_files)
}

/// An in-memory open editor buffer (either backed by a disk file or untitled).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenEditorBuffer {
    pub uri: String,
    pub title: String,
    pub path: Option<PathBuf>,
    pub content: String,
    pub is_dirty: bool,
}

/// Identifies a specific dismissed match excluded from Replace All.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DismissedMatch {
    pub file_path: PathBuf,
    pub line_number: usize,
    pub start_col: usize,
    pub end_col: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextSearchMatch {
    pub line_number: usize, // 1-based start line
    pub end_line_number: usize, // 1-based end line (equals `line_number` for single-line matches)
    pub start_col: usize,   // 0-based character offset in `line_content`
    pub end_col: usize,     // 0-based character offset in `line_content`
    pub line_content: String,
    pub context_before: Vec<(usize, String)>,
    pub context_after: Vec<(usize, String)>,
}

impl TextSearchMatch {
    /// Construct a single-line match without surrounding context lines.
    pub fn single_line(
        line_number: usize,
        start_col: usize,
        end_col: usize,
        line_content: impl Into<String>,
    ) -> Self {
        Self {
            line_number,
            end_line_number: line_number,
            start_col,
            end_col,
            line_content: line_content.into(),
            context_before: Vec::new(),
            context_after: Vec::new(),
        }
    }

    /// Returns `true` when this match spans multiple lines.
    pub fn is_multiline(&self) -> bool {
        self.end_line_number > self.line_number
    }

    /// Returns the 0-based `(start, end)` UTF-8 byte offsets within `line_content`.
    pub fn byte_col_range(&self) -> (usize, usize) {
        let start_byte = char_index_to_byte_offset(&self.line_content, self.start_col);
        let end_byte = char_index_to_byte_offset(&self.line_content, self.end_col);
        (start_byte, end_byte)
    }

    /// Returns the 0-based `(start, end)` UTF-16 code-unit offsets within `line_content`.
    pub fn utf16_col_range(&self) -> (usize, usize) {
        let start_utf16 = char_index_to_utf16_offset(&self.line_content, self.start_col);
        let end_utf16 = char_index_to_utf16_offset(&self.line_content, self.end_col);
        (start_utf16, end_utf16)
    }
}

fn char_index_to_byte_offset(s: &str, char_idx: usize) -> usize {
    s.char_indices()
        .nth(char_idx)
        .map_or(s.len(), |(byte_idx, _)| byte_idx)
}

fn char_index_to_utf16_offset(s: &str, char_idx: usize) -> usize {
    s.chars().take(char_idx).map(char::len_utf16).sum()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileSearchResult {
    pub folder_name: String,
    pub folder_path: PathBuf,
    pub file_path: PathBuf,
    pub relative_path: PathBuf,
    pub matches: Vec<TextSearchMatch>,
}

#[derive(Debug, Clone, Default)]
pub struct SearchResults {
    pub file_results: Vec<FileSearchResult>,
    pub total_matches: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReplaceFileOutcome {
    pub file_path: PathBuf,
    pub replacements: usize,
    pub updated_content: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkspaceReplaceResult {
    pub files_modified: usize,
    pub total_replacements: usize,
    pub modified_files: Vec<ReplaceFileOutcome>,
}

/// Perform in-process text search across all workspace folders.
/// Returns `SearchResults::default()` on empty or invalid regex queries without panicking.
pub fn search_text(folders: &[WorkspaceFolder], query: &SearchQuery) -> SearchResults {
    try_search_text(folders, query).unwrap_or_default()
}

/// Perform in-process text search across all workspace folders, surfacing regex or glob errors.
pub fn try_search_text(
    folders: &[WorkspaceFolder],
    query: &SearchQuery,
) -> Result<SearchResults, String> {
    try_search_text_cancellable(folders, query, None)
}

/// Perform in-process text search across all workspace folders with optional cooperative
/// cancellation (for responsive background debounced searches on large workspaces).
pub fn try_search_text_cancellable(
    folders: &[WorkspaceFolder],
    query: &SearchQuery,
    cancelled: Option<&AtomicBool>,
) -> Result<SearchResults, String> {
    try_search_text_with_open_buffers(folders, query, &[], cancelled)
}

/// Search an in-memory UTF-8 text buffer using the same multiline `grep-searcher` engine and
/// configurable context lines as workspace disk search.
pub fn search_in_buffer(
    content: &str,
    query: &SearchQuery,
    max_matches: usize,
) -> Result<Vec<TextSearchMatch>, String> {
    if query.query.is_empty() || query.query.trim().is_empty() || max_matches == 0 {
        return Ok(Vec::new());
    }
    let matcher = build_grep_matcher(query)?;
    let multiline = query_is_multiline(query);
    let mut searcher = SearcherBuilder::new()
        .binary_detection(BinaryDetection::quit(b'\x00'))
        .line_number(true)
        .multi_line(multiline)
        .build();
    let mut matches = Vec::new();
    let _ = searcher.search_slice(
        &matcher,
        content.as_bytes(),
        UTF8(|line_number, block| {
            let keep_going = extract_matches_from_block(
                line_number as usize,
                block,
                &matcher,
                multiline,
                max_matches,
                &mut matches,
            );
            Ok(keep_going)
        }),
    );
    if !matches.is_empty() && (query.context_lines_before > 0 || query.context_lines_after > 0) {
        populate_context_lines_from_text(
            content,
            &mut matches,
            query.context_lines_before,
            query.context_lines_after,
        );
    }
    Ok(matches)
}

/// Perform text search across workspace folders AND open/dirty/untitled editor buffers.
///
/// - When `query.only_open_editors` is `true`, only `open_buffers` are searched.
/// - When `query.only_open_editors` is `false`, disk files are searched while skipping any disk
///   file that has a dirty in-memory buffer in `open_buffers`, then dirty and untitled buffers
///   are searched live and merged without duplication.
pub fn try_search_text_with_open_buffers(
    folders: &[WorkspaceFolder],
    query: &SearchQuery,
    open_buffers: &[OpenEditorBuffer],
    cancelled: Option<&AtomicBool>,
) -> Result<SearchResults, String> {
    if query.query.trim().is_empty() || query.max_results == 0 {
        return Ok(SearchResults::default());
    }

    let matcher = build_grep_matcher(query)?;
    let mut results = SearchResults::default();

    if query.only_open_editors {
        search_open_buffers_into(
            folders,
            query,
            &matcher,
            open_buffers,
            false,
            cancelled,
            &mut results,
        )?;
        return Ok(results);
    }

    let dirty_disk_paths: Vec<PathBuf> = open_buffers
        .iter()
        .filter(|b| b.is_dirty)
        .filter_map(|b| b.path.clone())
        .collect();

    for folder in folders {
        if cancelled.is_some_and(|c| c.load(Ordering::Relaxed)) {
            break;
        }
        if results.total_matches >= query.max_results {
            break;
        }
        walk_and_search_folder(
            folder,
            query,
            &matcher,
            &dirty_disk_paths,
            cancelled,
            &mut results,
        )?;
    }

    if !open_buffers.is_empty()
        && !cancelled.is_some_and(|c| c.load(Ordering::Relaxed))
        && results.total_matches < query.max_results
    {
        search_open_buffers_into(
            folders,
            query,
            &matcher,
            open_buffers,
            true,
            cancelled,
            &mut results,
        )?;
    }

    Ok(results)
}

fn search_open_buffers_into(
    folders: &[WorkspaceFolder],
    query: &SearchQuery,
    matcher: &grep_regex::RegexMatcher,
    open_buffers: &[OpenEditorBuffer],
    only_dirty_or_untitled: bool,
    cancelled: Option<&AtomicBool>,
    results: &mut SearchResults,
) -> Result<(), String> {
    let multiline = query_is_multiline(query);
    let mut searcher = SearcherBuilder::new()
        .binary_detection(BinaryDetection::quit(b'\x00'))
        .line_number(true)
        .multi_line(multiline)
        .build();

    let mut seen_paths: Vec<PathBuf> = results
        .file_results
        .iter()
        .map(|f| f.file_path.clone())
        .collect();

    for buf in open_buffers {
        if cancelled.is_some_and(|c| c.load(Ordering::Relaxed)) {
            break;
        }
        if results.total_matches >= query.max_results {
            break;
        }
        let is_untitled = buf.path.is_none();
        if only_dirty_or_untitled && !buf.is_dirty && !is_untitled {
            continue;
        }

        let file_path = buf
            .path
            .clone()
            .unwrap_or_else(|| PathBuf::from(&buf.uri));

        if seen_paths
            .iter()
            .any(|existing| rustcode_platform::paths_equivalent(existing, &file_path))
        {
            continue;
        }

        let matched_folder = buf.path.as_ref().and_then(|p| {
            folders
                .iter()
                .find(|f| rustcode_platform::path_starts_with(p, &f.path))
        });

        // Respect include/exclude filters for file-backed open buffers.
        if let Some(p) = &buf.path {
            let root = matched_folder
                .map(|f| f.path.as_path())
                .or_else(|| p.parent())
                .unwrap_or_else(|| Path::new("."));
            let (_, file_exc) = build_exclude_overrides(root, &query.files_to_exclude)?;
            let inc = build_include_overrides(root, &query.files_to_include)?;
            if !should_include_workspace_path(root, p, file_exc.as_ref(), inc.as_ref()) {
                continue;
            }
        }

        let remaining = query.max_results - results.total_matches;
        let mut matches = Vec::new();
        let _ = searcher.search_slice(
            matcher,
            buf.content.as_bytes(),
            UTF8(|line_number, block| {
                let keep_going = extract_matches_from_block(
                    line_number as usize,
                    block,
                    matcher,
                    multiline,
                    remaining,
                    &mut matches,
                );
                Ok(keep_going)
            }),
        );
        if matches.is_empty() {
            continue;
        }
        if query.context_lines_before > 0 || query.context_lines_after > 0 {
            populate_context_lines_from_text(
                &buf.content,
                &mut matches,
                query.context_lines_before,
                query.context_lines_after,
            );
        }

        let (folder_name, folder_path, relative_path) = match (matched_folder, &buf.path) {
            (Some(folder), Some(p)) => (
                folder.name.clone(),
                folder.path.clone(),
                folder
                    .relative_path(p)
                    .unwrap_or_else(|| PathBuf::from(&buf.title)),
            ),
            (None, Some(p)) => (
                "Open Editors".to_string(),
                p.parent().map(Path::to_path_buf).unwrap_or_default(),
                PathBuf::from(&buf.title),
            ),
            (_, None) => (
                "Untitled".to_string(),
                PathBuf::new(),
                PathBuf::from(&buf.title),
            ),
        };

        results.total_matches += matches.len();
        seen_paths.push(file_path.clone());
        results.file_results.push(FileSearchResult {
            folder_name,
            folder_path,
            file_path,
            relative_path,
            matches,
        });
    }

    Ok(())
}

/// Apply VS Code-style Preserve Case (`AB`) transformation to `replacement` using the
/// capitalization pattern of `matched`.
pub fn apply_preserve_case(matched: &str, replacement: &str) -> String {
    if matched.is_empty() || replacement.is_empty() {
        return replacement.to_string();
    }

    let mut has_alpha = false;
    let mut all_upper = true;
    let mut all_lower = true;
    for ch in matched.chars() {
        if ch.is_alphabetic() {
            has_alpha = true;
            if !ch.is_uppercase() {
                all_upper = false;
            }
            if !ch.is_lowercase() {
                all_lower = false;
            }
        }
    }

    if !has_alpha {
        return replacement.to_string();
    }
    if all_upper {
        return replacement.to_uppercase();
    }
    if all_lower {
        return replacement.to_lowercase();
    }

    let mut matched_alpha = matched.chars().filter(|c| c.is_alphabetic());
    let first_is_upper = matched_alpha.next().is_some_and(char::is_uppercase);
    let rest_all_lower = matched_alpha.all(char::is_lowercase);

    if first_is_upper && rest_all_lower {
        // Title Case (e.g. "Hello" -> "World")
        let mut out = String::with_capacity(replacement.len());
        let mut applied_first = false;
        for ch in replacement.chars() {
            if !applied_first && ch.is_alphabetic() {
                for up in ch.to_uppercase() {
                    out.push(up);
                }
                applied_first = true;
            } else {
                for lo in ch.to_lowercase() {
                    out.push(lo);
                }
            }
        }
        return out;
    }

    // Mixed case (camelCase vs PascalCase): match the case of the first alphabetic char.
    let mut out = String::with_capacity(replacement.len());
    let mut applied_first = false;
    for ch in replacement.chars() {
        if !applied_first && ch.is_alphabetic() {
            if first_is_upper {
                for up in ch.to_uppercase() {
                    out.push(up);
                }
            } else {
                for lo in ch.to_lowercase() {
                    out.push(lo);
                }
            }
            applied_first = true;
        } else {
            out.push(ch);
        }
    }
    out
}

/// Split a VS Code comma-separated include/exclude glob list while respecting `{a,b}` braces.
pub fn parse_glob_list(input: &str) -> Vec<String> {
    let mut globs = Vec::new();
    let mut current = String::new();
    let mut brace_depth = 0usize;

    for ch in input.chars() {
        match ch {
            '{' => {
                brace_depth += 1;
                current.push(ch);
            }
            '}' => {
                brace_depth = brace_depth.saturating_sub(1);
                current.push(ch);
            }
            ',' if brace_depth == 0 => {
                let trimmed = current.trim();
                if !trimmed.is_empty() {
                    globs.push(trimmed.to_string());
                }
                current.clear();
            }
            _ => current.push(ch),
        }
    }
    let trimmed = current.trim();
    if !trimmed.is_empty() {
        globs.push(trimmed.to_string());
    }
    globs
}

/// Compute the replacement text preview for a single match on `line_content`.
pub fn preview_replacement_for_match(
    query: &SearchQuery,
    line_content: &str,
    start_col: usize,
    end_col: usize,
    replacement: &str,
    preserve_case: bool,
) -> String {
    let start_byte = char_index_to_byte_offset(line_content, start_col);
    let end_byte = char_index_to_byte_offset(line_content, end_col);
    let matched = line_content.get(start_byte..end_byte).unwrap_or("");

    let expanded = if query.is_regex {
        if let Ok(re) = build_capture_regex(query) {
            if let Some(caps) = re
                .captures_iter(line_content)
                .find(|c| c.get(0).is_some_and(|m| m.start() == start_byte && m.end() == end_byte))
            {
                let mut buf = String::new();
                caps.expand(replacement, &mut buf);
                buf
            } else {
                replacement.to_string()
            }
        } else {
            replacement.to_string()
        }
    } else {
        replacement.to_string()
    };

    if preserve_case {
        apply_preserve_case(matched, &expanded)
    } else {
        expanded
    }
}

/// Replace matches across in-memory text (supporting literal mode & regex `$1` capture groups).
pub fn replace_in_text(
    content: &str,
    query: &SearchQuery,
    replacement: &str,
) -> Result<(String, usize), String> {
    replace_in_text_with_options(content, query, replacement, false)
}

/// Replace matches across in-memory text with optional Preserve Case (`AB`).
pub fn replace_in_text_with_options(
    content: &str,
    query: &SearchQuery,
    replacement: &str,
    preserve_case: bool,
) -> Result<(String, usize), String> {
    replace_in_text_excluding_matches(content, query, replacement, preserve_case, &[])
}

/// Replace matches across in-memory text while skipping any dismissed `(line_1based, start_col, end_col)`
/// occurrences. Supports both single-line and multiline queries.
pub fn replace_in_text_excluding_matches(
    content: &str,
    query: &SearchQuery,
    replacement: &str,
    preserve_case: bool,
    dismissed_matches: &[(usize, usize, usize)],
) -> Result<(String, usize), String> {
    if query.query.trim().is_empty() {
        return Ok((content.to_string(), 0));
    }

    let matcher = build_grep_matcher(query)?;
    let capture_regex = if query.is_regex {
        Some(build_capture_regex(query)?)
    } else {
        None
    };

    if query_is_multiline(query) {
        return replace_multiline_in_text(
            content,
            &matcher,
            capture_regex.as_ref(),
            replacement,
            preserve_case,
            dismissed_matches,
        );
    }

    let mut out = String::with_capacity(content.len());
    let mut total_replacements = 0usize;

    for (line_idx, raw_line) in content.split_inclusive('\n').enumerate() {
        let cur_line = line_idx + 1;
        let (body, ending) = if let Some(stripped) = raw_line.strip_suffix("\r\n") {
            (stripped, "\r\n")
        } else if let Some(stripped) = raw_line.strip_suffix('\n') {
            (stripped, "\n")
        } else {
            (raw_line, "")
        };

        if let Some(re) = &capture_regex {
            let mut last_end = 0usize;
            let mut replaced_any = false;
            for caps in re.captures_iter(body) {
                if let Some(whole) = caps.get(0) {
                    let start_col = body[..whole.start()].chars().count();
                    let end_col = start_col + whole.as_str().chars().count();
                    if dismissed_matches.contains(&(cur_line, start_col, end_col)) {
                        continue;
                    }
                    replaced_any = true;
                    out.push_str(&body[last_end..whole.start()]);
                    if preserve_case {
                        let mut expanded = String::new();
                        caps.expand(replacement, &mut expanded);
                        out.push_str(&apply_preserve_case(whole.as_str(), &expanded));
                    } else {
                        caps.expand(replacement, &mut out);
                    }
                    last_end = whole.end();
                    total_replacements += 1;
                }
            }
            if replaced_any {
                out.push_str(&body[last_end..]);
            } else {
                out.push_str(body);
            }
        } else {
            let mut ranges = Vec::new();
            let _ = matcher.find_iter(body.as_bytes(), |m| {
                let start_col = body.get(..m.start()).unwrap_or("").chars().count();
                let end_col =
                    start_col + body.get(m.start()..m.end()).unwrap_or("").chars().count();
                if !dismissed_matches.contains(&(cur_line, start_col, end_col)) {
                    ranges.push((m.start(), m.end()));
                }
                true
            });
            if ranges.is_empty() {
                out.push_str(body);
            } else {
                let mut last_end = 0usize;
                for (start, end) in ranges {
                    out.push_str(&body[last_end..start]);
                    if preserve_case {
                        out.push_str(&apply_preserve_case(&body[start..end], replacement));
                    } else {
                        out.push_str(replacement);
                    }
                    last_end = end;
                    total_replacements += 1;
                }
                out.push_str(&body[last_end..]);
            }
        }

        out.push_str(ending);
    }

    Ok((out, total_replacements))
}

fn byte_offset_to_line_and_col(content: &str, byte_offset: usize) -> (usize, usize) {
    let clamped = floor_char_boundary(content, byte_offset);
    let prefix = &content[..clamped];
    let line_1based = prefix.bytes().filter(|&b| b == b'\n').count() + 1;
    let line_start = prefix.rfind('\n').map_or(0, |i| i + 1);
    let col_chars = prefix[line_start..].chars().count();
    (line_1based, col_chars)
}

/// Computes `(start_line_1based, start_col_chars, end_col_chars)` for a byte span `[start_byte..end_byte]`
/// matching the exact coordinate scheme produced by `extract_matches_from_block`.
fn multiline_match_coords(content: &str, start_byte: usize, end_byte: usize) -> (usize, usize, usize) {
    let m_start = floor_char_boundary(content, start_byte);
    let m_end = floor_char_boundary(content, end_byte).max(m_start);
    let (start_line, _) = byte_offset_to_line_and_col(content, m_start);
    let line_start_byte = content[..m_start].rfind('\n').map_or(0, |i| i + 1);
    let effective_end = if m_end > m_start && content.as_bytes().get(m_end - 1) == Some(&b'\n') {
        m_end - 1
    } else {
        m_end
    };
    let effective_end = floor_char_boundary(content, effective_end).max(m_start);
    let line_end_byte = content[effective_end..]
        .find('\n')
        .map_or(content.len(), |off| effective_end + off);
    let snippet = content[line_start_byte..line_end_byte].trim_end_matches('\r');
    let rel_start = floor_char_boundary(snippet, m_start.saturating_sub(line_start_byte));
    let rel_end = floor_char_boundary(snippet, effective_end.saturating_sub(line_start_byte))
        .max(rel_start);
    let start_col = snippet[..rel_start].chars().count();
    let end_col = start_col + snippet[rel_start..rel_end].chars().count();
    (start_line, start_col, end_col)
}

fn replace_multiline_in_text(
    content: &str,
    matcher: &grep_regex::RegexMatcher,
    capture_regex: Option<&regex::Regex>,
    replacement: &str,
    preserve_case: bool,
    dismissed_matches: &[(usize, usize, usize)],
) -> Result<(String, usize), String> {
    let mut out = String::with_capacity(content.len());
    let mut total_replacements = 0usize;
    let mut last_end = 0usize;

    if let Some(re) = capture_regex {
        for caps in re.captures_iter(content) {
            let Some(whole) = caps.get(0) else {
                continue;
            };
            let coords = multiline_match_coords(content, whole.start(), whole.end());
            if dismissed_matches.contains(&coords) {
                continue;
            }
            out.push_str(&content[last_end..whole.start()]);
            if preserve_case {
                let mut expanded = String::new();
                caps.expand(replacement, &mut expanded);
                out.push_str(&apply_preserve_case(whole.as_str(), &expanded));
            } else {
                caps.expand(replacement, &mut out);
            }
            last_end = whole.end();
            total_replacements += 1;
        }
    } else {
        let mut ranges = Vec::new();
        let _ = matcher.find_iter(content.as_bytes(), |m| {
            let coords = multiline_match_coords(content, m.start(), m.end());
            if !dismissed_matches.contains(&coords) {
                ranges.push((
                    floor_char_boundary(content, m.start()),
                    floor_char_boundary(content, m.end()),
                ));
            }
            true
        });
        for (start, end) in ranges {
            out.push_str(&content[last_end..start]);
            if preserve_case {
                out.push_str(&apply_preserve_case(&content[start..end], replacement));
            } else {
                out.push_str(replacement);
            }
            last_end = end;
            total_replacements += 1;
        }
    }

    out.push_str(&content[last_end..]);
    Ok((out, total_replacements))
}

/// Replace a single match at 1-based `line_number` and 0-based char columns `[start_col..end_col]`.
/// Verifies that the span still matches `query` before modifying text so stale offsets never corrupt files.
pub fn replace_single_match_in_text(
    content: &str,
    query: &SearchQuery,
    line_number: usize,
    start_col: usize,
    end_col: usize,
    replacement: &str,
    preserve_case: bool,
) -> Result<(String, bool), String> {
    if query.query.trim().is_empty() || line_number == 0 {
        return Ok((content.to_string(), false));
    }

    let matcher = build_grep_matcher(query)?;
    let capture_regex = if query.is_regex {
        Some(build_capture_regex(query)?)
    } else {
        None
    };

    if query_is_multiline(query) {
        let target = (line_number, start_col, end_col);
        if let Some(re) = &capture_regex {
            if let Some(caps) = re.captures_iter(content).find(|c| {
                c.get(0)
                    .is_some_and(|m| multiline_match_coords(content, m.start(), m.end()) == target)
            }) {
                let whole = caps.get(0).unwrap();
                let mut out = String::with_capacity(content.len());
                out.push_str(&content[..whole.start()]);
                if preserve_case {
                    let mut expanded = String::new();
                    caps.expand(replacement, &mut expanded);
                    out.push_str(&apply_preserve_case(whole.as_str(), &expanded));
                } else {
                    caps.expand(replacement, &mut out);
                }
                out.push_str(&content[whole.end()..]);
                return Ok((out, true));
            }
        } else {
            let mut matched_span = None;
            let _ = matcher.find_iter(content.as_bytes(), |m| {
                if multiline_match_coords(content, m.start(), m.end()) == target {
                    let s = floor_char_boundary(content, m.start());
                    let e = floor_char_boundary(content, m.end()).max(s);
                    matched_span = Some((s, e));
                    false
                } else {
                    true
                }
            });
            if let Some((start, end)) = matched_span {
                let mut out = String::with_capacity(content.len());
                out.push_str(&content[..start]);
                if preserve_case {
                    out.push_str(&apply_preserve_case(&content[start..end], replacement));
                } else {
                    out.push_str(replacement);
                }
                out.push_str(&content[end..]);
                return Ok((out, true));
            }
        }
        return Ok((content.to_string(), false));
    }

    let mut out = String::with_capacity(content.len());
    let mut replaced = false;

    for (idx, raw_line) in content.split_inclusive('\n').enumerate() {
        let cur_line = idx + 1;
        if cur_line != line_number || replaced {
            out.push_str(raw_line);
            continue;
        }

        let (body, ending) = if let Some(stripped) = raw_line.strip_suffix("\r\n") {
            (stripped, "\r\n")
        } else if let Some(stripped) = raw_line.strip_suffix('\n') {
            (stripped, "\n")
        } else {
            (raw_line, "")
        };

        let target_start = char_index_to_byte_offset(body, start_col);
        let target_end = char_index_to_byte_offset(body, end_col);

        if let Some(re) = &capture_regex {
            if let Some(caps) = re.captures_iter(body).find(|c| {
                c.get(0)
                    .is_some_and(|m| m.start() == target_start && m.end() == target_end)
            }) {
                let whole = caps.get(0).unwrap();
                out.push_str(&body[..whole.start()]);
                if preserve_case {
                    let mut expanded = String::new();
                    caps.expand(replacement, &mut expanded);
                    out.push_str(&apply_preserve_case(whole.as_str(), &expanded));
                } else {
                    caps.expand(replacement, &mut out);
                }
                out.push_str(&body[whole.end()..]);
                replaced = true;
            } else {
                out.push_str(body);
            }
        } else {
            let mut matched_span = None;
            let _ = matcher.find_iter(body.as_bytes(), |m| {
                if m.start() == target_start && m.end() == target_end {
                    matched_span = Some((m.start(), m.end()));
                    false
                } else {
                    true
                }
            });
            if let Some((start, end)) = matched_span {
                out.push_str(&body[..start]);
                if preserve_case {
                    out.push_str(&apply_preserve_case(&body[start..end], replacement));
                } else {
                    out.push_str(replacement);
                }
                out.push_str(&body[end..]);
                replaced = true;
            } else {
                out.push_str(body);
            }
        }
        out.push_str(ending);
    }

    Ok((out, replaced))
}

/// Replace all non-dismissed matches in a single file on disk.
pub fn replace_in_file_excluding_matches(
    path: &Path,
    query: &SearchQuery,
    replacement: &str,
    preserve_case: bool,
    dismissed_matches: &[(usize, usize, usize)],
) -> Result<Option<ReplaceFileOutcome>, String> {
    if query.query.trim().is_empty() {
        return Ok(None);
    }
    let bytes =
        fs::read(path).map_err(|e| format!("Failed to read '{}': {e}", path.display()))?;
    if bytes.contains(&0) {
        return Ok(None);
    }
    let content = String::from_utf8(bytes)
        .map_err(|_| format!("File '{}' is not valid UTF-8", path.display()))?;
    let (updated_content, replacements) = replace_in_text_excluding_matches(
        &content,
        query,
        replacement,
        preserve_case,
        dismissed_matches,
    )?;
    if replacements == 0 {
        return Ok(None);
    }
    fs::write(path, updated_content.as_bytes())
        .map_err(|e| format!("Failed to write '{}': {e}", path.display()))?;
    Ok(Some(ReplaceFileOutcome {
        file_path: path.to_path_buf(),
        replacements,
        updated_content,
    }))
}

/// Replace all matches in a single file on disk.
pub fn replace_in_file(
    path: &Path,
    query: &SearchQuery,
    replacement: &str,
    preserve_case: bool,
) -> Result<Option<ReplaceFileOutcome>, String> {
    replace_in_file_excluding_matches(path, query, replacement, preserve_case, &[])
}

/// Replace a single verified match in a file on disk.
pub fn replace_single_match_in_file(
    path: &Path,
    query: &SearchQuery,
    line_number: usize,
    start_col: usize,
    end_col: usize,
    replacement: &str,
    preserve_case: bool,
) -> Result<Option<ReplaceFileOutcome>, String> {
    if query.query.trim().is_empty() {
        return Ok(None);
    }
    let bytes =
        fs::read(path).map_err(|e| format!("Failed to read '{}': {e}", path.display()))?;
    if bytes.contains(&0) {
        return Ok(None);
    }
    let content = String::from_utf8(bytes)
        .map_err(|_| format!("File '{}' is not valid UTF-8", path.display()))?;
    let (updated_content, replaced) = replace_single_match_in_text(
        &content,
        query,
        line_number,
        start_col,
        end_col,
        replacement,
        preserve_case,
    )?;
    if !replaced {
        return Ok(None);
    }
    fs::write(path, updated_content.as_bytes())
        .map_err(|e| format!("Failed to write '{}': {e}", path.display()))?;
    Ok(Some(ReplaceFileOutcome {
        file_path: path.to_path_buf(),
        replacements: 1,
        updated_content,
    }))
}

/// Replace matches across workspace files on disk (supporting literal & regex `$1` capture groups).
pub fn replace_in_workspace(
    folders: &[WorkspaceFolder],
    query: &SearchQuery,
    replacement: &str,
) -> Result<WorkspaceReplaceResult, String> {
    replace_in_workspace_with_options(folders, query, replacement, false, &HashSet::new())
}

/// Collect all workspace files matching `query`'s include/exclude/gitignore/hidden filters.
pub fn collect_workspace_search_files(
    folders: &[WorkspaceFolder],
    query: &SearchQuery,
) -> Result<Vec<PathBuf>, String> {
    let mut files = Vec::new();
    for folder in folders {
        files.extend(collect_matching_workspace_files(folder, query)?);
    }
    Ok(files)
}

/// Replace matches across workspace files on disk with optional Preserve Case (`AB`) and skipped paths.
pub fn replace_in_workspace_with_options(
    folders: &[WorkspaceFolder],
    query: &SearchQuery,
    replacement: &str,
    preserve_case: bool,
    skipped_files: &HashSet<PathBuf>,
) -> Result<WorkspaceReplaceResult, String> {
    replace_in_workspace_with_dismissals(
        folders,
        query,
        replacement,
        preserve_case,
        skipped_files,
        &HashSet::new(),
    )
}

/// Replace matches across workspace files on disk honoring BOTH dismissed files (`skipped_files`)
/// AND individually dismissed matches (`dismissed_matches`).
pub fn replace_in_workspace_with_dismissals(
    folders: &[WorkspaceFolder],
    query: &SearchQuery,
    replacement: &str,
    preserve_case: bool,
    skipped_files: &HashSet<PathBuf>,
    dismissed_matches: &HashSet<DismissedMatch>,
) -> Result<WorkspaceReplaceResult, String> {
    if query.query.trim().is_empty() {
        return Ok(WorkspaceReplaceResult::default());
    }

    // Validate pattern up front before touching any files on disk.
    let _ = build_grep_matcher(query)?;
    if query.is_regex {
        let _ = build_capture_regex(query)?;
    }

    let mut result = WorkspaceReplaceResult::default();

    for folder in folders {
        let files = collect_matching_workspace_files(folder, query)?;
        for path in files {
            if skipped_files
                .iter()
                .any(|skipped| rustcode_platform::paths_equivalent(skipped, &path))
            {
                continue;
            }
            let Ok(bytes) = fs::read(&path) else {
                continue;
            };
            if bytes.contains(&0) {
                continue;
            }
            let Ok(content) = String::from_utf8(bytes) else {
                continue;
            };

            let file_dismissed: Vec<(usize, usize, usize)> = dismissed_matches
                .iter()
                .filter(|d| rustcode_platform::paths_equivalent(&d.file_path, &path))
                .map(|d| (d.line_number, d.start_col, d.end_col))
                .collect();

            let (updated_content, replacements) = replace_in_text_excluding_matches(
                &content,
                query,
                replacement,
                preserve_case,
                &file_dismissed,
            )?;
            if replacements > 0 {
                fs::write(&path, updated_content.as_bytes())
                    .map_err(|e| format!("Failed to write '{}': {e}", path.display()))?;
                result.files_modified += 1;
                result.total_replacements += replacements;
                result.modified_files.push(ReplaceFileOutcome {
                    file_path: path,
                    replacements,
                    updated_content,
                });
            }
        }
    }

    Ok(result)
}

/// Perform file search across all workspace folders matching a fuzzy query ranked by `nucleo`.
pub fn search_files(
    folders: &[WorkspaceFolder],
    pattern: &str,
    max_results: usize,
) -> Vec<PathBuf> {
    if max_results == 0 {
        return Vec::new();
    }

    let trimmed = pattern.trim();
    if trimmed.is_empty() {
        let mut files = Vec::new();
        for folder in folders {
            if files.len() >= max_results {
                break;
            }
            for entry in build_workspace_walker(&folder.path, false, true, None)
                .build()
                .flatten()
            {
                if files.len() >= max_results {
                    break;
                }
                if entry.file_type().is_some_and(|ft| ft.is_file()) {
                    files.push(entry.into_path());
                }
            }
        }
        return files;
    }

    let mut nucleo = NucleoMatcher::new(Config::DEFAULT.match_paths());
    let pat = parse_nucleo_pattern(trimmed);
    let mut char_buf = Vec::new();
    let mut indices = Vec::new();
    let mut scored: Vec<(u32, String, PathBuf)> = Vec::new();

    for folder in folders {
        for entry in build_workspace_walker(&folder.path, false, true, None)
            .build()
            .flatten()
        {
            if !entry.file_type().is_some_and(|ft| ft.is_file()) {
                continue;
            }
            let path = entry.into_path();
            let rel_str = path
                .strip_prefix(&folder.path)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            let file_name = path
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();

            let name_score = score_nucleo_match(
                &pat,
                trimmed,
                &file_name,
                &mut nucleo,
                &mut char_buf,
                &mut indices,
            );
            let rel_score = score_nucleo_match(
                &pat,
                trimmed,
                &rel_str,
                &mut nucleo,
                &mut char_buf,
                &mut indices,
            );
            let best_score = match (name_score, rel_score) {
                (Some(ns), Some(rs)) => Some(ns.saturating_add(16).max(rs)),
                (Some(ns), None) => Some(ns.saturating_add(16)),
                (None, Some(rs)) => Some(rs),
                (None, None) => None,
            };

            if let Some(score) = best_score {
                scored.push((score, rel_str, path));
            }
        }
    }

    scored.sort_by(|a, b| {
        Reverse(a.0)
            .cmp(&Reverse(b.0))
            .then_with(|| a.1.len().cmp(&b.1.len()))
            .then_with(|| a.1.cmp(&b.1))
    });
    scored
        .into_iter()
        .take(max_results)
        .map(|(_, _, p)| p)
        .collect()
}

pub(crate) fn parse_nucleo_pattern(query: &str) -> Pattern {
    let parsed = Pattern::parse(query, CaseMatching::Ignore, Normalization::Smart);
    if parsed.atoms.is_empty() {
        Pattern::new(
            query,
            CaseMatching::Ignore,
            Normalization::Smart,
            AtomKind::Fuzzy,
        )
    } else {
        parsed
    }
}

/// Computes a `nucleo-matcher` score adjusted with VS Code-style contiguity,
/// boundary, and prefix weighting so contiguous / camelCase matches outrank
/// scattered underscore-separated matches.
pub(crate) fn score_nucleo_match(
    pattern: &Pattern,
    query: &str,
    haystack: &str,
    matcher: &mut NucleoMatcher,
    char_buf: &mut Vec<char>,
    indices: &mut Vec<u32>,
) -> Option<u32> {
    indices.clear();
    let base_score = pattern.indices(Utf32Str::new(haystack, char_buf), matcher, indices)?;
    let mut score = base_score as i64;

    let q_trimmed = query.trim();
    if !q_trimmed.is_empty() {
        let hay_lower = haystack.to_lowercase();
        let q_lower = q_trimmed.to_lowercase();
        if hay_lower == q_lower {
            score += 240;
        } else if hay_lower.starts_with(&q_lower) {
            score += 140;
        } else if let Some(byte_pos) = hay_lower.find(&q_lower) {
            score += 80;
            if byte_pos > 0 {
                let prev_is_sep = hay_lower[..byte_pos]
                    .chars()
                    .next_back()
                    .is_some_and(|c| matches!(c, '_' | '-' | '/' | '\\' | '.' | ' ' | ':'));
                let char_pos = hay_lower[..byte_pos].chars().count();
                let is_camel = haystack
                    .chars()
                    .nth(char_pos)
                    .is_some_and(char::is_uppercase);
                if prev_is_sep || is_camel {
                    score += 24;
                }
            }
        }
    }

    if indices.len() >= 2 {
        indices.sort_unstable();
        indices.dedup();
        let mut gaps = 0i64;
        let mut skipped = 0i64;
        for w in indices.windows(2) {
            let diff = w[1].saturating_sub(w[0]);
            if diff > 1 {
                gaps += 1;
                skipped += (diff - 1) as i64;
            }
        }
        if gaps == 0 {
            score += 30;
        } else {
            score -= gaps * 20 + skipped.min(64) * 2;
        }
    } else if indices.len() == 1 {
        score += 10;
    }

    Some(score.max(1) as u32)
}

pub(crate) fn query_is_multiline(query: &SearchQuery) -> bool {
    if query.query.contains('\n') || query.query.contains('\r') {
        return true;
    }
    if query.is_regex {
        return query.query.contains(r"\n")
            || query.query.contains(r"\r")
            || query.query.contains(r"\s")
            || query.query.contains("(?s)")
            || query.query.contains("(?m)");
    }
    false
}

fn literal_multiline_pattern(raw: &str) -> String {
    let normalized = raw.replace("\r\n", "\n");
    normalized
        .split('\n')
        .map(regex::escape)
        .collect::<Vec<_>>()
        .join(r"\r?\n")
}

fn build_grep_matcher(query: &SearchQuery) -> Result<grep_regex::RegexMatcher, String> {
    let multiline = query_is_multiline(query);
    let mut builder = RegexMatcherBuilder::new();
    builder
        .word(query.match_whole_word)
        .multi_line(multiline);

    if query.smart_case && !query.match_case {
        builder.case_smart(true);
    } else {
        builder.case_insensitive(!query.match_case);
    }

    if !query.is_regex && multiline {
        // Build CRLF/LF-agnostic literal multiline regex so `"foo\nbar"` matches both LF and CRLF files.
        builder.fixed_strings(false);
        let pat = literal_multiline_pattern(&query.query);
        builder
            .build(&pat)
            .map_err(|e| format!("Invalid search pattern: {e}"))
    } else {
        builder.fixed_strings(!query.is_regex);
        builder
            .build(&query.query)
            .map_err(|e| format!("Invalid search pattern: {e}"))
    }
}

fn build_capture_regex(query: &SearchQuery) -> Result<regex::Regex, String> {
    let multiline = query_is_multiline(query);
    let pattern_body = if query.is_regex {
        query.query.clone()
    } else if multiline {
        literal_multiline_pattern(&query.query)
    } else {
        regex::escape(&query.query)
    };
    let full_pattern = if query.match_whole_word {
        format!(r"\b(?:{pattern_body})\b")
    } else {
        pattern_body
    };
    let case_insensitive = if query.smart_case && !query.match_case {
        !query.query.chars().any(char::is_uppercase)
    } else {
        !query.match_case
    };

    regex::RegexBuilder::new(&full_pattern)
        .case_insensitive(case_insensitive)
        .multi_line(multiline)
        .build()
        .map_err(|e| format!("Invalid replace regex: {e}"))
}

fn floor_char_boundary(s: &str, mut idx: usize) -> usize {
    idx = idx.min(s.len());
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

fn extract_matches_from_block(
    line_number: usize,
    block: &str,
    matcher: &grep_regex::RegexMatcher,
    multiline: bool,
    max_matches: usize,
    out: &mut Vec<TextSearchMatch>,
) -> bool {
    if !multiline {
        let clean_line = block.trim_end_matches(&['\r', '\n'][..]);
        let mut stop = false;
        let _ = matcher.find_iter(clean_line.as_bytes(), |m| {
            let start = floor_char_boundary(clean_line, m.start());
            let end = floor_char_boundary(clean_line, m.end()).max(start);
            let prefix = clean_line.get(..start).unwrap_or("");
            let matched = clean_line.get(start..end).unwrap_or("");
            let start_col = prefix.chars().count();
            let end_col = start_col + matched.chars().count();

            out.push(TextSearchMatch::single_line(
                line_number,
                start_col,
                end_col,
                clean_line,
            ));

            if out.len() >= max_matches {
                stop = true;
                false
            } else {
                true
            }
        });
        return !stop;
    }

    let mut stop = false;
    let _ = matcher.find_iter(block.as_bytes(), |m| {
        let m_start = floor_char_boundary(block, m.start());
        let m_end = floor_char_boundary(block, m.end()).max(m_start);
        let line_offset = block[..m_start].bytes().filter(|&b| b == b'\n').count();
        let start_line = line_number + line_offset;
        let line_start_byte = block[..m_start].rfind('\n').map_or(0, |i| i + 1);

        let effective_end = if m_end > m_start && block.as_bytes().get(m_end - 1) == Some(&b'\n') {
            m_end - 1
        } else {
            m_end
        };
        let effective_end = floor_char_boundary(block, effective_end).max(m_start);
        let newlines_in_match = block[m_start..effective_end]
            .bytes()
            .filter(|&b| b == b'\n')
            .count();
        let end_line = start_line + newlines_in_match;
        let line_end_byte = block[effective_end..]
            .find('\n')
            .map_or(block.len(), |off| effective_end + off);
        let snippet = block[line_start_byte..line_end_byte].trim_end_matches('\r');
        let rel_start = floor_char_boundary(snippet, m_start.saturating_sub(line_start_byte));
        let rel_end = floor_char_boundary(
            snippet,
            effective_end.saturating_sub(line_start_byte),
        )
        .max(rel_start);
        let start_col = snippet[..rel_start].chars().count();
        let end_col = start_col + snippet[rel_start..rel_end].chars().count();

        out.push(TextSearchMatch {
            line_number: start_line,
            end_line_number: end_line,
            start_col,
            end_col,
            line_content: snippet.to_string(),
            context_before: Vec::new(),
            context_after: Vec::new(),
        });

        if out.len() >= max_matches {
            stop = true;
            false
        } else {
            true
        }
    });
    !stop
}

fn populate_context_lines_from_text(
    text: &str,
    matches: &mut [TextSearchMatch],
    before_count: usize,
    after_count: usize,
) {
    if before_count == 0 && after_count == 0 {
        return;
    }
    let lines: Vec<&str> = text
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .collect();
    // Ignore trailing empty line produced by final newline
    let total_lines = if text.ends_with('\n') && !lines.is_empty() {
        lines.len() - 1
    } else {
        lines.len()
    };
    if total_lines == 0 {
        return;
    }

    for m in matches.iter_mut() {
        if before_count > 0 && m.line_number > 1 {
            let start_line = m.line_number.saturating_sub(before_count).max(1);
            m.context_before.clear();
            for ln in start_line..m.line_number {
                if let Some(&content) = lines.get(ln - 1) {
                    m.context_before.push((ln, content.to_string()));
                }
            }
        }
        if after_count > 0 && m.end_line_number < total_lines {
            let end_line = (m.end_line_number + after_count).min(total_lines);
            m.context_after.clear();
            for ln in (m.end_line_number + 1)..=end_line {
                if let Some(&content) = lines.get(ln - 1) {
                    m.context_after.push((ln, content.to_string()));
                }
            }
        }
    }
}

pub fn is_ignored_directory(name: &str) -> bool {
    matches!(
        name,
        ".git"
            | "node_modules"
            | "target"
            | ".cargo"
            | "dist"
            | "build"
            | ".svn"
            | ".hg"
            | ".idea"
            | ".vscode"
    )
}

fn normalize_override_glob(raw: &str) -> Option<String> {
    let p = raw.trim().replace('\\', "/");
    if p.is_empty() {
        return None;
    }
    let body = p.strip_prefix('!').unwrap_or(&p);
    if body.is_empty() {
        return None;
    }
    if body.starts_with('/') || body.starts_with("**/") || !body.contains('/') {
        Some(body.to_string())
    } else {
        Some(format!("**/{body}"))
    }
}

fn build_exclude_overrides(
    root: &Path,
    excludes: &[String],
) -> Result<(Option<Override>, Option<Override>), String> {
    let mut has_walk_prune = false;
    let mut walk_builder = OverrideBuilder::new(root);
    let mut has_file_exclude = false;
    let mut file_builder = OverrideBuilder::new(root);

    for raw in excludes {
        if let Some(norm) = normalize_override_glob(raw) {
            let negated = format!("!{norm}");
            file_builder
                .add(&negated)
                .map_err(|e| format!("Invalid exclude glob '{raw}': {e}"))?;
            has_file_exclude = true;

            let last_seg = norm.rsplit('/').next().unwrap_or(&norm);
            let is_plain_name_segment = !last_seg.is_empty()
                && !last_seg.contains('*')
                && !last_seg.contains('?')
                && !last_seg.contains('[')
                && !last_seg.contains('{');

            // Only push whole-subtree excludes (`/**`, `/`, or VS Code directory excludes like
            // `**/node_modules` / `**/target`) into WalkBuilder overrides so single-level excludes
            // like `handlers/*` do not prune subdirectories (`handlers/sub/`).
            if norm.ends_with("/**") || norm.ends_with('/') {
                walk_builder
                    .add(&negated)
                    .map_err(|e| format!("Invalid exclude glob '{raw}': {e}"))?;
                has_walk_prune = true;
            } else if is_plain_name_segment {
                let subtree = format!("!{norm}/**");
                file_builder
                    .add(&subtree)
                    .map_err(|e| format!("Invalid exclude glob '{raw}': {e}"))?;
                walk_builder
                    .add(&negated)
                    .map_err(|e| format!("Invalid exclude glob '{raw}': {e}"))?;
                walk_builder
                    .add(&subtree)
                    .map_err(|e| format!("Invalid exclude glob '{raw}': {e}"))?;
                has_walk_prune = true;
            }
        }
    }

    let walk_override = if has_walk_prune {
        Some(
            walk_builder
                .build()
                .map_err(|e| format!("Failed to build walk exclude overrides: {e}"))?,
        )
    } else {
        None
    };
    let file_override = if has_file_exclude {
        Some(
            file_builder
                .build()
                .map_err(|e| format!("Failed to build file exclude overrides: {e}"))?,
        )
    } else {
        None
    };

    Ok((walk_override, file_override))
}

fn build_include_overrides(root: &Path, includes: &[String]) -> Result<Option<Override>, String> {
    let mut patterns = Vec::new();
    for raw in includes {
        let trimmed = raw.trim().replace('\\', "/");
        if trimmed.is_empty() {
            continue;
        }
        if trimmed == "*" || trimmed == "**" {
            return Ok(None);
        }
        if let Some(mut norm) = normalize_override_glob(&trimmed) {
            if norm.ends_with('/') {
                norm.push_str("**");
            }
            patterns.push((raw.as_str(), norm));
        }
    }
    if patterns.is_empty() {
        return Ok(None);
    }

    let mut builder = OverrideBuilder::new(root);
    for (raw, norm) in patterns {
        builder
            .add(&norm)
            .map_err(|e| format!("Invalid include glob '{raw}': {e}"))?;
    }
    builder
        .build()
        .map(Some)
        .map_err(|e| format!("Failed to build include overrides: {e}"))
}

fn build_workspace_walker(
    root: &Path,
    include_hidden: bool,
    use_gitignore: bool,
    exclude_overrides: Option<Override>,
) -> WalkBuilder {
    let mut builder = WalkBuilder::new(root);
    builder
        .hidden(!include_hidden)
        .ignore(use_gitignore)
        .git_ignore(use_gitignore)
        .git_global(false)
        .git_exclude(use_gitignore)
        .require_git(false)
        .parents(false);
    if let Some(overrides) = exclude_overrides {
        builder.overrides(overrides);
    }
    builder
}

fn normalize_rel_path_for_glob(rel: &Path) -> Cow<'_, Path> {
    #[cfg(windows)]
    {
        let lossy = rel.to_string_lossy();
        if lossy.contains('\\') {
            return Cow::Owned(PathBuf::from(lossy.replace('\\', "/")));
        }
    }
    Cow::Borrowed(rel)
}

fn should_include_relative_path(
    rel: &Path,
    file_exclude_overrides: Option<&Override>,
    include_overrides: Option<&Override>,
) -> bool {
    if file_exclude_overrides.is_none() && include_overrides.is_none() {
        return true;
    }
    let norm = normalize_rel_path_for_glob(rel);
    if let Some(exc) = file_exclude_overrides {
        if exc.matched(norm.as_ref(), false).is_ignore() {
            return false;
        }
    }
    if let Some(inc) = include_overrides {
        if !inc.matched(norm.as_ref(), false).is_whitelist() {
            return false;
        }
    }
    true
}

fn should_include_workspace_path(
    folder_root: &Path,
    path: &Path,
    file_exclude_overrides: Option<&Override>,
    include_overrides: Option<&Override>,
) -> bool {
    if file_exclude_overrides.is_none() && include_overrides.is_none() {
        return true;
    }
    let rel = path.strip_prefix(folder_root).unwrap_or(path);
    should_include_relative_path(rel, file_exclude_overrides, include_overrides)
}

fn collect_matching_workspace_files(
    folder: &WorkspaceFolder,
    query: &SearchQuery,
) -> Result<Vec<PathBuf>, String> {
    let (walk_exclude_overrides, file_exclude_overrides) =
        build_exclude_overrides(&folder.path, &query.files_to_exclude)?;
    let include_overrides = build_include_overrides(&folder.path, &query.files_to_include)?;

    let walker = build_workspace_walker(
        &folder.path,
        query.include_hidden,
        query.use_gitignore,
        walk_exclude_overrides,
    )
    .build();

    let mut files = Vec::new();
    for entry in walker.flatten() {
        if !entry.file_type().is_some_and(|ft| ft.is_file()) {
            continue;
        }
        let path = entry.into_path();
        if should_include_workspace_path(
            &folder.path,
            &path,
            file_exclude_overrides.as_ref(),
            include_overrides.as_ref(),
        ) {
            files.push(path);
        }
    }
    Ok(files)
}

/// Fixed per-worker read buffer for single-syscall reads of small source files.
const SMALL_FILE_BUF_LEN: usize = 64 * 1024;

fn search_worker_threads() -> usize {
    let cpus = std::thread::available_parallelism().map_or(4, |n| n.get());
    #[cfg(windows)]
    {
        // Windows NTFS file-open/read operations spend significant wall time waiting in
        // kernel/minifilter I/O paths; modest oversubscription keeps all cores utilized.
        cpus.saturating_mul(3).clamp(4, 16)
    }
    #[cfg(target_os = "macos")]
    {
        // On macOS APFS each worker traverses disjoint directories via `openat`; 2x threads
        // overlaps per-file syscall latency on low-core runners without root-vnode contention.
        cpus.saturating_mul(2).clamp(4, 12)
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        cpus.clamp(2, 12)
    }
}

#[inline]
fn has_text_bom(data: &[u8]) -> bool {
    data.first().is_some_and(|&b| b >= 0xEF)
        && (data.starts_with(b"\xEF\xBB\xBF")
            || data.starts_with(b"\xFF\xFE")
            || data.starts_with(b"\xFE\xFF"))
}

#[derive(Clone, Copy)]
enum AsciiAnchor {
    Single(u8),
    Pair(u8, u8),
}

/// Zero-false-negative SIMD literal prefilter applied to complete, non-BOM byte slices
/// before invoking `grep-searcher` / `RegexMatcher`.
enum LiteralPrefilter {
    None,
    Exact {
        finder: Box<memchr::memmem::Finder<'static>>,
        /// Minimum file byte length across both UTF-8 and UTF-16 (with 2-byte BOM).
        /// For 3-byte UTF-8 chars (e.g. `"日本語"`, 9 UTF-8 bytes), UTF-16 + BOM is only
        /// `2 + 3 * 2 = 8` bytes, so using UTF-8 length alone would drop valid UTF-16 matches.
        min_file_bytes: usize,
    },
    AsciiCaseInsensitive {
        needle_lower: Vec<u8>,
        anchor: AsciiAnchor,
        anchor_idx: usize,
        has_special_fold: bool,
    },
}

fn ascii_anchor_rarity(lower: u8) -> u8 {
    match lower {
        // Letters with non-ASCII Unicode case-fold interactions (`k`<->U+212A, `s`<->U+017F,
        // `i` conservatively excluded for dotted/dotless I) are not used as unconditional anchors.
        b'i' | b'k' | b's' => 0,
        b'z' | b'q' | b'x' | b'j' => 175,
        b'v' | b'w' | b'y' | b'b' => 160,
        b'g' | b'h' | b'm' | b'p' | b'f' => 145,
        b'c' | b'u' | b'd' | b'l' => 125,
        b'r' | b'n' | b'o' | b't' | b'a' | b'e' => 105,
        b'2'..=b'9' => 225,
        b'0' => 215,
        b'1' => 205,
        b'_' | b'.' | b'-' | b'/' | b':' => 190,
        b' ' | b'\t' | b'(' | b')' | b'{' | b'}' | b',' | b';' => 80,
        _ => 245,
    }
}

impl LiteralPrefilter {
    fn from_query(query: &SearchQuery, multiline: bool) -> Self {
        if query.is_regex || multiline || query.query.is_empty() {
            return Self::None;
        }
        let case_insensitive = if query.smart_case && !query.match_case {
            !query.query.chars().any(char::is_uppercase)
        } else {
            !query.match_case
        };
        if !case_insensitive {
            let min_file_bytes = if query.query.is_ascii() {
                query.query.len()
            } else {
                query
                    .query
                    .len()
                    .min(2 + query.query.encode_utf16().count() * 2)
            };
            return Self::Exact {
                finder: Box::new(memchr::memmem::Finder::new(query.query.as_bytes()).into_owned()),
                min_file_bytes,
            };
        }
        if !query.query.is_ascii() {
            return Self::None;
        }
        let needle_lower: Vec<u8> = query
            .query
            .bytes()
            .map(|b| b.to_ascii_lowercase())
            .collect();
        let has_special_fold = needle_lower
            .iter()
            .any(|&b| matches!(b, b'i' | b'k' | b's'));
        let mut best: Option<(u8, usize, AsciiAnchor)> = None;
        for (idx, &b) in needle_lower.iter().enumerate() {
            let rank = ascii_anchor_rarity(b);
            if rank == 0 {
                continue;
            }
            let anchor = if b.is_ascii_alphabetic() {
                AsciiAnchor::Pair(b, b.to_ascii_uppercase())
            } else {
                AsciiAnchor::Single(b)
            };
            if best.is_none_or(|(best_rank, _, _)| rank > best_rank) {
                best = Some((rank, idx, anchor));
            }
        }
        match best {
            Some((_, anchor_idx, anchor)) => Self::AsciiCaseInsensitive {
                needle_lower,
                anchor,
                anchor_idx,
                has_special_fold,
            },
            None => Self::None,
        }
    }

    /// Lower bound on UTF-8 (and UTF-16 BOM) file byte length required for any match.
    #[inline]
    fn min_match_bytes(&self) -> usize {
        match self {
            Self::None => 0,
            Self::Exact { min_file_bytes, .. } => *min_file_bytes,
            // Every ASCII char expands to >= 1 byte in UTF-8 (including U+212A = 3 bytes,
            // U+017F = 2 bytes) and 2 bytes per code unit (+2 byte BOM) in UTF-16.
            Self::AsciiCaseInsensitive { needle_lower, .. } => needle_lower.len(),
        }
    }

    /// Returns `false` only when `data` (assumed to have no UTF-8/UTF-16 BOM) is mathematically
    /// guaranteed to contain zero matches.
    #[inline]
    fn may_match(&self, data: &[u8]) -> bool {
        match self {
            Self::None => true,
            Self::Exact { finder, .. } => {
                data.len() >= finder.needle().len() && finder.find(data).is_some()
            }
            Self::AsciiCaseInsensitive {
                needle_lower,
                anchor,
                anchor_idx,
                has_special_fold,
            } => {
                let n = needle_lower.len();
                if data.len() < n {
                    return false;
                }
                let anchor_idx = *anchor_idx;
                let tail = n - 1 - anchor_idx;
                let search_end = data.len() - tail;
                let mut pos = anchor_idx;
                while pos < search_end {
                    let rel = match *anchor {
                        AsciiAnchor::Single(b) => memchr::memchr(b, &data[pos..search_end]),
                        AsciiAnchor::Pair(lo, hi) => {
                            memchr::memchr2(lo, hi, &data[pos..search_end])
                        }
                    };
                    let Some(off) = rel else {
                        return false;
                    };
                    let hit = pos + off;
                    let start = hit - anchor_idx;
                    if data[start..start + n].eq_ignore_ascii_case(needle_lower) {
                        return true;
                    }
                    // If the query contains `i`/`k`/`s` and the file has non-ASCII UTF-8 bytes,
                    // delegate to `grep-regex` so Unicode case folds (`K`, `ſ`) are never missed.
                    if *has_special_fold && !data.is_ascii() {
                        return true;
                    }
                    pos = hit + 1;
                }
                false
            }
        }
    }
}

struct FastSearchContext<'s> {
    folder: &'s WorkspaceFolder,
    matcher: &'s grep_regex::RegexMatcher,
    prefilter: &'s LiteralPrefilter,
    multiline: bool,
    #[cfg(any(windows, unix))]
    include_hidden: bool,
    context_before: usize,
    context_after: usize,
    file_exclude_overrides: Option<&'s Override>,
    include_overrides: Option<&'s Override>,
    dirty_disk_paths: &'s [PathBuf],
    budget: usize,
    approx_matches: AtomicUsize,
    cancelled: Option<&'s AtomicBool>,
}

impl FastSearchContext<'_> {
    #[inline]
    fn is_cancelled(&self) -> bool {
        self.cancelled.is_some_and(|c| c.load(Ordering::Relaxed))
    }

    #[inline]
    fn remaining_budget(&self) -> usize {
        self.budget
            .saturating_sub(self.approx_matches.load(Ordering::Relaxed))
    }

    #[inline]
    fn should_stop(&self) -> bool {
        self.is_cancelled() || self.approx_matches.load(Ordering::Relaxed) >= self.budget
    }

    #[inline]
    fn is_dirty_disk_path(&self, full_path: &Path) -> bool {
        !self.dirty_disk_paths.is_empty()
            && self
                .dirty_disk_paths
                .iter()
                .any(|dirty| rustcode_platform::paths_equivalent(dirty, full_path))
    }

    #[inline]
    fn has_path_filters(&self) -> bool {
        self.file_exclude_overrides.is_some() || self.include_overrides.is_some()
    }

    fn record_file_matches(
        &self,
        file_path: PathBuf,
        relative_path: PathBuf,
        mut file_matches: Vec<TextSearchMatch>,
        context_populated: bool,
        local_results: &mut Vec<FileSearchResult>,
    ) {
        if file_matches.is_empty() {
            return;
        }
        if !context_populated && (self.context_before > 0 || self.context_after > 0) {
            if let Ok(content) = fs::read_to_string(&file_path) {
                populate_context_lines_from_text(
                    &content,
                    &mut file_matches,
                    self.context_before,
                    self.context_after,
                );
            }
        }
        self.approx_matches
            .fetch_add(file_matches.len(), Ordering::Relaxed);
        local_results.push(FileSearchResult {
            folder_name: self.folder.name.clone(),
            folder_path: self.folder.path.clone(),
            file_path,
            relative_path,
            matches: file_matches,
        });
    }
}

struct FileSearchScratch {
    fast_searcher: grep_searcher::Searcher,
    bom_searcher: grep_searcher::Searcher,
    read_buf: Vec<u8>,
}

impl FileSearchScratch {
    fn new(multiline: bool) -> Self {
        let fast_searcher = SearcherBuilder::new()
            .binary_detection(BinaryDetection::quit(b'\x00'))
            .line_number(true)
            .multi_line(multiline)
            .bom_sniffing(false)
            .build();
        let bom_searcher = SearcherBuilder::new()
            .binary_detection(BinaryDetection::quit(b'\x00'))
            .line_number(true)
            .multi_line(multiline)
            .bom_sniffing(true)
            .build();
        Self {
            fast_searcher,
            bom_searcher,
            read_buf: vec![0u8; SMALL_FILE_BUF_LEN],
        }
    }

    /// Search a file handle streaming via `bom_searcher` (used for files `>= 64 KiB`).
    fn search_large_file(
        &mut self,
        ctx: &FastSearchContext<'_>,
        file: &fs::File,
        remaining: usize,
        out: &mut Vec<TextSearchMatch>,
    ) -> Result<bool, ()> {
        let multiline = ctx.multiline;
        self.bom_searcher
            .search_file(
                ctx.matcher,
                file,
                UTF8(|line_number, block| {
                    let keep_going = extract_matches_from_block(
                        line_number as usize,
                        block,
                        ctx.matcher,
                        multiline,
                        remaining,
                        out,
                    );
                    Ok(keep_going)
                }),
            )
            .map(|()| false)
            .map_err(|_| ())
    }

    /// Open and search `path` using a single-syscall read into the reused 64 KiB buffer
    /// (avoiding `encoding_rs_io::BomPeeker`'s 3-byte probe read and extra EOF reads when
    /// `known_size` is provided).
    fn search_path_fast(
        &mut self,
        ctx: &FastSearchContext<'_>,
        path: &Path,
        known_size: Option<u64>,
        remaining: usize,
        out: &mut Vec<TextSearchMatch>,
    ) -> Result<bool, ()> {
        if let Some(size) = known_size {
            if size == 0 || size < ctx.prefilter.min_match_bytes() as u64 {
                return Ok(true);
            }
        }
        let mut file = fs::File::open(path).map_err(|_| ())?;
        if known_size.is_some_and(|s| s >= SMALL_FILE_BUF_LEN as u64) {
            return self.search_large_file(ctx, &file, remaining, out);
        }

        let mut total = 0usize;
        let expected = known_size.map(|s| s as usize);
        loop {
            match file.read(&mut self.read_buf[total..]) {
                Ok(0) => break,
                Ok(n) => {
                    total += n;
                    if total == SMALL_FILE_BUF_LEN {
                        file.seek(SeekFrom::Start(0)).map_err(|_| ())?;
                        return self.search_large_file(ctx, &file, remaining, out);
                    }
                    if expected == Some(total) {
                        break;
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => return Err(()),
            }
        }
        drop(file);
        search_complete_slice_inner(
            &mut self.fast_searcher,
            &mut self.bom_searcher,
            ctx,
            &self.read_buf[..total],
            remaining,
            out,
        )
    }
}

/// Search a complete in-memory file slice. Returns `Ok(true)` if context lines (when requested)
/// were already populated from `data`, `Ok(false)` if the caller should read UTF-8 text from disk,
/// or `Err(())` if the slice produced a sink/UTF-8 error.
fn search_complete_slice_inner(
    fast_searcher: &mut grep_searcher::Searcher,
    bom_searcher: &mut grep_searcher::Searcher,
    ctx: &FastSearchContext<'_>,
    data: &[u8],
    remaining: usize,
    out: &mut Vec<TextSearchMatch>,
) -> Result<bool, ()> {
    if data.is_empty() {
        return Ok(true);
    }
    let multiline = ctx.multiline;
    if has_text_bom(data) {
        bom_searcher
            .search_slice(
                ctx.matcher,
                data,
                UTF8(|line_number, block| {
                    let keep_going = extract_matches_from_block(
                        line_number as usize,
                        block,
                        ctx.matcher,
                        multiline,
                        remaining,
                        out,
                    );
                    Ok(keep_going)
                }),
            )
            .map(|()| false)
            .map_err(|_| ())
    } else {
        if !ctx.prefilter.may_match(data) {
            return Ok(true);
        }
        fast_searcher
            .search_slice(
                ctx.matcher,
                data,
                UTF8(|line_number, block| {
                    let keep_going = extract_matches_from_block(
                        line_number as usize,
                        block,
                        ctx.matcher,
                        multiline,
                        remaining,
                        out,
                    );
                    Ok(keep_going)
                }),
            )
            .map_err(|_| ())?;
        if !out.is_empty() && (ctx.context_before > 0 || ctx.context_after > 0) {
            if let Ok(text) = std::str::from_utf8(data) {
                populate_context_lines_from_text(
                    text,
                    out,
                    ctx.context_before,
                    ctx.context_after,
                );
                return Ok(true);
            }
            return Ok(false);
        }
        Ok(true)
    }
}

struct FolderSearchVisitorBuilder<'s> {
    ctx: &'s FastSearchContext<'s>,
    collected: &'s Mutex<Vec<FileSearchResult>>,
}

impl<'s> ParallelVisitorBuilder<'s> for FolderSearchVisitorBuilder<'s> {
    fn build(&mut self) -> Box<dyn ParallelVisitor + 's> {
        Box::new(FolderSearchVisitor {
            ctx: self.ctx,
            collected: self.collected,
            scratch: FileSearchScratch::new(self.ctx.multiline),
            local_results: Vec::new(),
        })
    }
}

struct FolderSearchVisitor<'s> {
    ctx: &'s FastSearchContext<'s>,
    collected: &'s Mutex<Vec<FileSearchResult>>,
    scratch: FileSearchScratch,
    local_results: Vec<FileSearchResult>,
}

impl ParallelVisitor for FolderSearchVisitor<'_> {
    fn visit(&mut self, entry: Result<DirEntry, ignore::Error>) -> WalkState {
        if self.ctx.is_cancelled() {
            return WalkState::Quit;
        }
        let remaining = self.ctx.remaining_budget();
        if remaining == 0 {
            return WalkState::Quit;
        }
        let Ok(entry) = entry else {
            return WalkState::Continue;
        };
        if !entry.file_type().is_some_and(|ft| ft.is_file()) {
            return WalkState::Continue;
        }
        // On Windows `ignore::DirEntry::metadata()` reads cached `WIN32_FIND_DATAW` (0 syscalls).
        #[cfg(windows)]
        let known_size = entry.metadata().ok().map(|m| m.len());
        #[cfg(not(windows))]
        let known_size = None;

        let path = entry.into_path();
        if self.ctx.is_dirty_disk_path(&path) {
            return WalkState::Continue;
        }
        if !should_include_workspace_path(
            &self.ctx.folder.path,
            &path,
            self.ctx.file_exclude_overrides,
            self.ctx.include_overrides,
        ) {
            return WalkState::Continue;
        }

        let mut file_matches = Vec::new();
        let Ok(context_populated) =
            self.scratch
                .search_path_fast(self.ctx, &path, known_size, remaining, &mut file_matches)
        else {
            // Skip unreadable or invalid-UTF-8 files cleanly without aborting the workspace search.
            return WalkState::Continue;
        };

        if file_matches.is_empty() {
            return WalkState::Continue;
        }

        let relative_path = self.ctx.folder.relative_path(&path).unwrap_or_else(|| {
            path.file_name()
                .map(PathBuf::from)
                .unwrap_or_default()
        });
        self.ctx.record_file_matches(
            path,
            relative_path,
            file_matches,
            context_populated,
            &mut self.local_results,
        );

        WalkState::Continue
    }
}

impl Drop for FolderSearchVisitor<'_> {
    fn drop(&mut self) {
        if !self.local_results.is_empty() {
            let mut guard = self.collected.lock().unwrap_or_else(|e| e.into_inner());
            guard.append(&mut self.local_results);
        }
    }
}

#[cfg(any(windows, unix))]
struct DirQueueState<D> {
    queue: Vec<D>,
    active: usize,
    done: bool,
}

#[cfg(any(windows, unix))]
struct DirQueue<D> {
    state: Mutex<DirQueueState<D>>,
    cvar: Condvar,
}

#[cfg(any(windows, unix))]
impl<D> DirQueue<D> {
    fn new(root: D) -> Self {
        Self {
            state: Mutex::new(DirQueueState {
                queue: vec![root],
                active: 0,
                done: false,
            }),
            cvar: Condvar::new(),
        }
    }

    fn pop(&self, ctx: &FastSearchContext<'_>) -> Option<(D, ActiveDirGuard<'_, D>)> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if ctx.should_stop() {
                state.queue.clear();
                state.done = true;
                self.cvar.notify_all();
                return None;
            }
            if let Some(dir) = state.queue.pop() {
                state.active += 1;
                return Some((dir, ActiveDirGuard { queue: self }));
            }
            if state.active == 0 || state.done {
                state.done = true;
                self.cvar.notify_all();
                return None;
            }
            state = self.cvar.wait(state).unwrap_or_else(|e| e.into_inner());
        }
    }

    fn push_batch(&self, items: &mut Vec<D>, ctx: &FastSearchContext<'_>) {
        if items.is_empty() || ctx.should_stop() {
            items.clear();
            return;
        }
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.done {
            items.clear();
            return;
        }
        let count = items.len();
        state.queue.append(items);
        if count == 1 {
            self.cvar.notify_one();
        } else {
            self.cvar.notify_all();
        }
    }
}

#[cfg(any(windows, unix))]
struct ActiveDirGuard<'a, D> {
    queue: &'a DirQueue<D>,
}

#[cfg(any(windows, unix))]
impl<D> Drop for ActiveDirGuard<'_, D> {
    fn drop(&mut self) {
        let mut state = self.queue.state.lock().unwrap_or_else(|e| e.into_inner());
        state.active = state.active.saturating_sub(1);
        if state.queue.is_empty() && state.active == 0 {
            state.done = true;
            self.queue.cvar.notify_all();
        }
    }
}

#[cfg(any(windows, unix))]
fn is_dir_excluded_by_override(rel_dir: &Path, walk_exclude_overrides: Option<&Override>) -> bool {
    let Some(exc) = walk_exclude_overrides else {
        return false;
    };
    let norm = normalize_rel_path_for_glob(rel_dir);
    exc.matched(norm.as_ref(), true).is_ignore()
}

#[cfg(any(windows, test))]
const WIN_FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
#[cfg(any(windows, test))]
const WIN_IO_REPARSE_TAG_MOUNT_POINT: u32 = 0xA000_0003;
#[cfg(any(windows, test))]
const WIN_IO_REPARSE_TAG_SYMLINK: u32 = 0xA000_000C;

/// Returns `true` only for Windows symlink or junction/mount-point reparse points, matching
/// `std`/`ignore` `follow_links(false)` semantics so non-symlink reparse points (OneDrive
/// Files On-Demand, NTFS dedup, ProjFS / Dev Drive overlays) remain searchable.
#[cfg(any(windows, test))]
#[inline]
fn is_windows_symlink_or_mount_reparse(attrs: u32, reparse_tag: u32) -> bool {
    (attrs & WIN_FILE_ATTRIBUTE_REPARSE_POINT) != 0
        && matches!(
            reparse_tag,
            WIN_IO_REPARSE_TAG_SYMLINK | WIN_IO_REPARSE_TAG_MOUNT_POINT
        )
}

/// Directory-sharded parallel search for Windows using `FindFirstFileExW`
/// (`FindExInfoBasic | FIND_FIRST_EX_LARGE_FETCH`), reused `\\?\` UTF-16 path buffers
/// (zero per-file heap allocation or UTF-8/UTF-16 conversion on non-matching files), and
/// single-`ReadFile` reads driven by the exact file size from `WIN32_FIND_DATAW`.
#[cfg(windows)]
fn walk_and_search_folder_fast(
    ctx: &FastSearchContext<'_>,
    walk_exclude_overrides: Option<&Override>,
    collected: &Mutex<Vec<FileSearchResult>>,
) {
    use std::ffi::OsString;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FindClose, FindExInfoBasic, FindExSearchNameMatch, FindFirstFileExW,
        FindNextFileW, ReadFile, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_HIDDEN,
        FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_SEQUENTIAL_SCAN,
        FILE_READ_DATA, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
        FIND_FIRST_EX_LARGE_FETCH, OPEN_EXISTING, SYNCHRONIZE, WIN32_FIND_DATAW,
    };

    const _: () = assert!(WIN_FILE_ATTRIBUTE_REPARSE_POINT == FILE_ATTRIBUTE_REPARSE_POINT);

    struct WinFindHandle(HANDLE);
    impl Drop for WinFindHandle {
        fn drop(&mut self) {
            // SAFETY: Handle was returned by `FindFirstFileExW` and is valid.
            unsafe {
                FindClose(self.0);
            }
        }
    }

    struct WinFileHandle(HANDLE);
    impl Drop for WinFileHandle {
        fn drop(&mut self) {
            // SAFETY: Handle was returned by `CreateFileW` and is valid.
            unsafe {
                CloseHandle(self.0);
            }
        }
    }

    struct WinDirWork {
        io_prefix: Vec<u16>,
        rel_path: PathBuf,
    }

    let io_root = fs::canonicalize(&ctx.folder.path).unwrap_or_else(|_| ctx.folder.path.clone());
    let mut root_prefix: Vec<u16> = io_root.as_os_str().encode_wide().collect();
    if root_prefix.last() != Some(&(b'\\' as u16)) {
        root_prefix.push(b'\\' as u16);
    }

    let queue = DirQueue::new(WinDirWork {
        io_prefix: root_prefix,
        rel_path: PathBuf::new(),
    });
    let num_threads = search_worker_threads();
    let min_match_bytes = ctx.prefilter.min_match_bytes() as u64;
    let has_filters = ctx.has_path_filters();
    let has_dirty = !ctx.dirty_disk_paths.is_empty();

    std::thread::scope(|scope| {
        for _ in 0..num_threads {
            let queue_ref = &queue;
            scope.spawn(move || {
                let mut scratch = FileSearchScratch::new(ctx.multiline);
                let mut local_results = Vec::new();
                let mut local_subdirs = Vec::new();
                let mut io_path: Vec<u16> = Vec::with_capacity(512);
                let mut find_data = WIN32_FIND_DATAW::default();

                while let Some((dir, _guard)) = queue_ref.pop(ctx) {
                    io_path.clear();
                    io_path.extend_from_slice(&dir.io_prefix);
                    let dir_prefix_len = io_path.len();
                    io_path.push(b'*' as u16);
                    io_path.push(0);

                    // SAFETY: `io_path` is NUL-terminated UTF-16 and `find_data` is writable.
                    let raw_find = unsafe {
                        FindFirstFileExW(
                            io_path.as_ptr(),
                            FindExInfoBasic,
                            (&mut find_data as *mut WIN32_FIND_DATAW).cast(),
                            FindExSearchNameMatch,
                            std::ptr::null(),
                            FIND_FIRST_EX_LARGE_FETCH,
                        )
                    };
                    if raw_find == INVALID_HANDLE_VALUE {
                        continue;
                    }
                    let _find_guard = WinFindHandle(raw_find);
                    let is_root_dir = dir.rel_path.as_os_str().is_empty();

                    loop {
                        if ctx.should_stop() {
                            break;
                        }
                        let name_len = find_data
                            .cFileName
                            .iter()
                            .position(|&c| c == 0)
                            .unwrap_or(find_data.cFileName.len());
                        let name = &find_data.cFileName[..name_len];
                        let is_dot = name.is_empty()
                            || (name_len == 1 && name[0] == b'.' as u16)
                            || (name_len == 2
                                && name[0] == b'.' as u16
                                && name[1] == b'.' as u16);

                        if !is_dot {
                            let attrs = find_data.dwFileAttributes;
                            let is_hidden =
                                (attrs & FILE_ATTRIBUTE_HIDDEN) != 0 || name[0] == b'.' as u16;
                            let is_symlink_reparse =
                                is_windows_symlink_or_mount_reparse(attrs, find_data.dwReserved0);

                            if (ctx.include_hidden || !is_hidden) && !is_symlink_reparse {
                                if (attrs & FILE_ATTRIBUTE_DIRECTORY) != 0 {
                                    let sub_name = OsString::from_wide(name);
                                    let sub_rel = dir.rel_path.join(sub_name);
                                    if !is_dir_excluded_by_override(
                                        &sub_rel,
                                        walk_exclude_overrides,
                                    ) {
                                        let mut sub_io =
                                            Vec::with_capacity(dir_prefix_len + name_len + 1);
                                        sub_io.extend_from_slice(&dir.io_prefix);
                                        sub_io.extend_from_slice(name);
                                        sub_io.push(b'\\' as u16);
                                        local_subdirs.push(WinDirWork {
                                            io_prefix: sub_io,
                                            rel_path: sub_rel,
                                        });
                                        if is_root_dir && local_subdirs.len() >= 16 {
                                            queue_ref.push_batch(&mut local_subdirs, ctx);
                                        }
                                    }
                                } else {
                                    if is_root_dir && !local_subdirs.is_empty() {
                                        queue_ref.push_batch(&mut local_subdirs, ctx);
                                    }
                                    let file_size = (u64::from(find_data.nFileSizeHigh) << 32)
                                        | u64::from(find_data.nFileSizeLow);
                                    if file_size > 0 && file_size >= min_match_bytes {
                                        let mut cached_rel: Option<PathBuf> = None;
                                        let mut cached_full: Option<PathBuf> = None;
                                        let mut skip = false;

                                        if has_filters || has_dirty {
                                            let rel =
                                                dir.rel_path.join(OsString::from_wide(name));
                                            if has_filters
                                                && !should_include_relative_path(
                                                    &rel,
                                                    ctx.file_exclude_overrides,
                                                    ctx.include_overrides,
                                                )
                                            {
                                                skip = true;
                                            } else if has_dirty {
                                                let full = ctx.folder.path.join(&rel);
                                                if ctx.is_dirty_disk_path(&full) {
                                                    skip = true;
                                                } else {
                                                    cached_full = Some(full);
                                                }
                                            }
                                            if !skip {
                                                cached_rel = Some(rel);
                                            }
                                        }

                                        let remaining = if skip {
                                            0
                                        } else {
                                            ctx.remaining_budget()
                                        };
                                        if !skip && remaining > 0 {
                                            io_path.truncate(dir_prefix_len);
                                            io_path.extend_from_slice(name);
                                            io_path.push(0);

                                            let mut file_matches = Vec::new();
                                            let outcome = if file_size < SMALL_FILE_BUF_LEN as u64
                                            {
                                                // SAFETY: `io_path` is NUL-terminated UTF-16.
                                                let handle = unsafe {
                                                    CreateFileW(
                                                        io_path.as_ptr(),
                                                        FILE_READ_DATA | SYNCHRONIZE,
                                                        FILE_SHARE_READ
                                                            | FILE_SHARE_WRITE
                                                            | FILE_SHARE_DELETE,
                                                        std::ptr::null(),
                                                        OPEN_EXISTING,
                                                        FILE_ATTRIBUTE_NORMAL
                                                            | FILE_FLAG_SEQUENTIAL_SCAN,
                                                        std::ptr::null_mut(),
                                                    )
                                                };
                                                if handle == INVALID_HANDLE_VALUE {
                                                    Err(())
                                                } else {
                                                    let file_guard = WinFileHandle(handle);
                                                    let expected = file_size as usize;
                                                    let mut total = 0usize;
                                                    let mut read_ok = true;
                                                    while total < SMALL_FILE_BUF_LEN {
                                                        let mut read_n: u32 = 0;
                                                        let cap =
                                                            (SMALL_FILE_BUF_LEN - total) as u32;
                                                        // SAFETY: `read_buf[total..]` has `cap` writable bytes.
                                                        let ok = unsafe {
                                                            ReadFile(
                                                                file_guard.0,
                                                                scratch
                                                                    .read_buf
                                                                    .as_mut_ptr()
                                                                    .add(total),
                                                                cap,
                                                                &mut read_n,
                                                                std::ptr::null_mut(),
                                                            )
                                                        };
                                                        if ok == 0 {
                                                            read_ok = false;
                                                            break;
                                                        }
                                                        if read_n == 0 {
                                                            break;
                                                        }
                                                        total += read_n as usize;
                                                        if total == expected {
                                                            break;
                                                        }
                                                    }
                                                    drop(file_guard);
                                                    if !read_ok {
                                                        Err(())
                                                    } else if total == SMALL_FILE_BUF_LEN {
                                                        // File grew concurrently past 64 KiB; stream it.
                                                        let verbatim = PathBuf::from(
                                                            OsString::from_wide(
                                                                &io_path[..io_path.len() - 1],
                                                            ),
                                                        );
                                                        fs::File::open(&verbatim)
                                                            .map_err(|_| ())
                                                            .and_then(|f| {
                                                                scratch.search_large_file(
                                                                    ctx,
                                                                    &f,
                                                                    remaining,
                                                                    &mut file_matches,
                                                                )
                                                            })
                                                    } else {
                                                        search_complete_slice_inner(
                                                            &mut scratch.fast_searcher,
                                                            &mut scratch.bom_searcher,
                                                            ctx,
                                                            &scratch.read_buf[..total],
                                                            remaining,
                                                            &mut file_matches,
                                                        )
                                                    }
                                                }
                                            } else {
                                                let verbatim = PathBuf::from(OsString::from_wide(
                                                    &io_path[..io_path.len() - 1],
                                                ));
                                                fs::File::open(&verbatim)
                                                    .map_err(|_| ())
                                                    .and_then(|f| {
                                                        scratch.search_large_file(
                                                            ctx,
                                                            &f,
                                                            remaining,
                                                            &mut file_matches,
                                                        )
                                                    })
                                            };

                                            if let Ok(ctx_done) = outcome {
                                                if !file_matches.is_empty() {
                                                    let rel = cached_rel.unwrap_or_else(|| {
                                                        dir.rel_path
                                                            .join(OsString::from_wide(name))
                                                    });
                                                    let full = cached_full.unwrap_or_else(|| {
                                                        ctx.folder.path.join(&rel)
                                                    });
                                                    ctx.record_file_matches(
                                                        full,
                                                        rel,
                                                        file_matches,
                                                        ctx_done,
                                                        &mut local_results,
                                                    );
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }

                        // SAFETY: `_find_guard.0` is valid and `find_data` is writable.
                        if unsafe { FindNextFileW(_find_guard.0, &mut find_data) } == 0 {
                            break;
                        }
                    }

                    queue_ref.push_batch(&mut local_subdirs, ctx);
                }

                if !local_results.is_empty() {
                    let mut guard = collected.lock().unwrap_or_else(|e| e.into_inner());
                    guard.append(&mut local_results);
                }
            });
        }
    });
}

#[cfg(any(target_os = "macos", test))]
const DARWIN_ATTR_CMN_NAME: u32 = 0x0000_0001;
#[cfg(any(target_os = "macos", test))]
const DARWIN_ATTR_CMN_OBJTYPE: u32 = 0x0000_0008;
#[cfg(any(target_os = "macos", test))]
const DARWIN_ATTR_FILE_DATALENGTH: u32 = 0x0000_0200;
#[cfg(any(target_os = "macos", test))]
const DARWIN_VREG: u32 = 1;
#[cfg(any(target_os = "macos", test))]
const DARWIN_VDIR: u32 = 2;

#[cfg(any(target_os = "macos", test))]
#[derive(Debug, PartialEq, Eq)]
struct BulkDirEntry<'a> {
    next_offset: usize,
    name: &'a [u8],
    name_with_nul: &'a [u8],
    obj_type: u32,
    file_size: Option<u64>,
}

/// Safe parser for a single 4-byte-packed Darwin `getattrlistbulk(2)` entry requesting
/// `ATTR_CMN_RETURNED_ATTRS | ATTR_CMN_NAME | ATTR_CMN_OBJTYPE` and `ATTR_FILE_DATALENGTH`.
/// Uses byte-slice `from_ne_bytes` so 64-bit `off_t` values on 4-byte boundaries never trigger
/// unaligned pointer dereferences on `aarch64-apple-darwin` or `x86_64-apple-darwin`.
#[cfg(any(target_os = "macos", test))]
fn parse_getattrlistbulk_entry(buf: &[u8], entry_off: usize) -> Option<BulkDirEntry<'_>> {
    let len_end = entry_off.checked_add(4)?;
    let len_bytes: [u8; 4] = buf.get(entry_off..len_end)?.try_into().ok()?;
    let entry_len = u32::from_ne_bytes(len_bytes) as usize;
    // Header is 4-byte length + 20-byte `attribute_set_t`.
    if entry_len < 24 {
        return None;
    }
    let entry_end = entry_off.checked_add(entry_len)?;
    if entry_end > buf.len() {
        return None;
    }
    let commonattr = u32::from_ne_bytes(buf[entry_off + 4..entry_off + 8].try_into().ok()?);
    let fileattr = u32::from_ne_bytes(buf[entry_off + 16..entry_off + 20].try_into().ok()?);
    let mut cursor = entry_off + 24;

    let mut name: &[u8] = &[];
    let mut name_with_nul: &[u8] = &[];
    if (commonattr & DARWIN_ATTR_CMN_NAME) != 0 {
        if cursor + 8 > entry_end {
            return None;
        }
        let data_offset = i32::from_ne_bytes(buf[cursor..cursor + 4].try_into().ok()?);
        let attr_length = u32::from_ne_bytes(buf[cursor + 4..cursor + 8].try_into().ok()?) as usize;
        let name_start = cursor.checked_add_signed(data_offset as isize)?;
        let name_end = name_start.checked_add(attr_length)?;
        if name_start < entry_off || name_end > entry_end {
            return None;
        }
        let raw_name = &buf[name_start..name_end];
        let nul_pos = memchr::memchr(0, raw_name)?;
        name = &raw_name[..nul_pos];
        name_with_nul = &raw_name[..=nul_pos];
        cursor += 8;
    }

    let mut obj_type = 0u32;
    if (commonattr & DARWIN_ATTR_CMN_OBJTYPE) != 0 {
        if cursor + 4 > entry_end {
            return None;
        }
        obj_type = u32::from_ne_bytes(buf[cursor..cursor + 4].try_into().ok()?);
        cursor += 4;
    }

    let mut file_size = None;
    if (fileattr & DARWIN_ATTR_FILE_DATALENGTH) != 0 {
        if cursor + 8 > entry_end {
            return None;
        }
        let raw_size = i64::from_ne_bytes(buf[cursor..cursor + 8].try_into().ok()?);
        if raw_size >= 0 {
            file_size = Some(raw_size as u64);
        }
    }

    Some(BulkDirEntry {
        next_offset: entry_end,
        name,
        name_with_nul,
        obj_type,
        file_size,
    })
}

/// Directory-sharded parallel search for Unix using `openat(dirfd, name, O_RDONLY | O_CLOEXEC)`
/// (eliminating ancestor path resolution / vnode lock contention and per-file `PathBuf`
/// allocations). On macOS, `getattrlistbulk` fetches `(name, obj_type, file_size)` in bulk
/// so small files complete with a single `read()` syscall instead of three.
#[cfg(unix)]
fn walk_and_search_folder_fast(
    ctx: &FastSearchContext<'_>,
    walk_exclude_overrides: Option<&Override>,
    collected: &Mutex<Vec<FileSearchResult>>,
) {
    use std::ffi::{CStr, CString, OsStr};
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;

    struct UnixDirWork {
        io_path: PathBuf,
        rel_path: PathBuf,
    }

    struct DirStreamGuard(*mut libc::DIR);
    impl Drop for DirStreamGuard {
        fn drop(&mut self) {
            // SAFETY: Pointer was returned by `fdopendir` and is non-null.
            unsafe {
                libc::closedir(self.0);
            }
        }
    }

    struct UnixWorkerState {
        scratch: FileSearchScratch,
        local_subdirs: Vec<UnixDirWork>,
        local_results: Vec<FileSearchResult>,
    }

    struct UnixFileEntry<'a> {
        name_ptr: *const libc::c_char,
        name: &'a [u8],
        known_size: Option<u64>,
    }

    fn open_and_search_at(
        dir_fd: libc::c_int,
        entry: UnixFileEntry<'_>,
        dir: &UnixDirWork,
        ctx: &FastSearchContext<'_>,
        worker: &mut UnixWorkerState,
    ) {
        if entry
            .known_size
            .is_some_and(|size| size == 0 || size < ctx.prefilter.min_match_bytes() as u64)
        {
            return;
        }
        let has_filters = ctx.has_path_filters();
        let has_dirty = !ctx.dirty_disk_paths.is_empty();
        let mut cached_rel: Option<PathBuf> = None;
        let mut cached_full: Option<PathBuf> = None;
        if has_filters || has_dirty {
            let rel = dir.rel_path.join(OsStr::from_bytes(entry.name));
            if has_filters
                && !should_include_relative_path(
                    &rel,
                    ctx.file_exclude_overrides,
                    ctx.include_overrides,
                )
            {
                return;
            }
            if has_dirty {
                let full = ctx.folder.path.join(&rel);
                if ctx.is_dirty_disk_path(&full) {
                    return;
                }
                cached_full = Some(full);
            }
            cached_rel = Some(rel);
        }

        let remaining = ctx.remaining_budget();
        if remaining == 0 {
            return;
        }

        let raw_fd = loop {
            // SAFETY: `dir_fd` is an open directory fd and `entry.name_ptr` is NUL-terminated.
            let fd = unsafe {
                libc::openat(
                    dir_fd,
                    entry.name_ptr,
                    libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NOFOLLOW,
                )
            };
            if fd >= 0 {
                break fd;
            }
            if std::io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
                return;
            }
        };
        // SAFETY: `raw_fd >= 0` is a freshly opened owned file descriptor.
        let owned_fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };
        let mut file_matches = Vec::new();
        let scratch = &mut worker.scratch;

        let outcome = if entry
            .known_size
            .is_some_and(|s| s >= SMALL_FILE_BUF_LEN as u64)
        {
            let file = fs::File::from(owned_fd);
            scratch.search_large_file(ctx, &file, remaining, &mut file_matches)
        } else {
            let expected = entry.known_size.map(|s| s as usize);
            let mut total = 0usize;
            let mut read_ok = true;
            while total < SMALL_FILE_BUF_LEN {
                // SAFETY: `read_buf[total..]` has `SMALL_FILE_BUF_LEN - total` writable bytes.
                let n = unsafe {
                    libc::read(
                        owned_fd.as_raw_fd(),
                        scratch.read_buf.as_mut_ptr().add(total).cast(),
                        SMALL_FILE_BUF_LEN - total,
                    )
                };
                if n < 0 {
                    if std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                        continue;
                    }
                    read_ok = false;
                    break;
                }
                if n == 0 {
                    break;
                }
                total += n as usize;
                if expected == Some(total) {
                    break;
                }
            }
            if !read_ok {
                Err(())
            } else if total == SMALL_FILE_BUF_LEN {
                // SAFETY: `owned_fd` is a valid regular file fd; rewind before streaming.
                let rewound = unsafe { libc::lseek(owned_fd.as_raw_fd(), 0, libc::SEEK_SET) };
                if rewound < 0 {
                    Err(())
                } else {
                    let file = fs::File::from(owned_fd);
                    scratch.search_large_file(ctx, &file, remaining, &mut file_matches)
                }
            } else {
                drop(owned_fd);
                search_complete_slice_inner(
                    &mut scratch.fast_searcher,
                    &mut scratch.bom_searcher,
                    ctx,
                    &scratch.read_buf[..total],
                    remaining,
                    &mut file_matches,
                )
            }
        };

        if let Ok(ctx_done) = outcome {
            if !file_matches.is_empty() {
                let rel = cached_rel
                    .unwrap_or_else(|| dir.rel_path.join(OsStr::from_bytes(entry.name)));
                let full = cached_full.unwrap_or_else(|| ctx.folder.path.join(&rel));
                ctx.record_file_matches(
                    full,
                    rel,
                    file_matches,
                    ctx_done,
                    &mut worker.local_results,
                );
            }
        }
    }

    fn scan_unix_dir_readdir(
        dir_fd: OwnedFd,
        dir: &UnixDirWork,
        queue: &DirQueue<UnixDirWork>,
        ctx: &FastSearchContext<'_>,
        walk_exclude_overrides: Option<&Override>,
        worker: &mut UnixWorkerState,
    ) {
        use std::os::fd::IntoRawFd;

        let raw_dir_fd = dir_fd.into_raw_fd();
        // SAFETY: `raw_dir_fd` is an open directory descriptor; ownership transfers on success.
        let dirp = unsafe { libc::fdopendir(raw_dir_fd) };
        if dirp.is_null() {
            // SAFETY: `fdopendir` failed, so we still own `raw_dir_fd`.
            unsafe {
                libc::close(raw_dir_fd);
            }
            return;
        }
        let _dir_guard = DirStreamGuard(dirp);
        let is_root_dir = dir.rel_path.as_os_str().is_empty();

        loop {
            if ctx.should_stop() {
                break;
            }
            // SAFETY: `dirp` is a live `DIR*` exclusively owned by this worker thread.
            let dent = unsafe { libc::readdir(dirp) };
            if dent.is_null() {
                break;
            }
            // SAFETY: `d_name` is a NUL-terminated string inside the valid `dirent`.
            let name_cstr = unsafe { CStr::from_ptr((*dent).d_name.as_ptr()) };
            let name_bytes = name_cstr.to_bytes();
            if name_bytes.is_empty() || name_bytes == b"." || name_bytes == b".." {
                continue;
            }
            if !ctx.include_hidden && name_bytes[0] == b'.' {
                continue;
            }
            // SAFETY: `dent` is non-null and valid until the next `readdir` call.
            let d_type = unsafe { (*dent).d_type };
            let (is_reg, is_dir, known_size) = if d_type == libc::DT_REG {
                (true, false, None)
            } else if d_type == libc::DT_DIR {
                (false, true, None)
            } else if d_type == libc::DT_UNKNOWN {
                let mut st = std::mem::MaybeUninit::<libc::stat>::zeroed();
                // SAFETY: `raw_dir_fd` is open and `name_cstr` is NUL-terminated.
                let rc = unsafe {
                    libc::fstatat(
                        raw_dir_fd,
                        name_cstr.as_ptr(),
                        st.as_mut_ptr(),
                        libc::AT_SYMLINK_NOFOLLOW,
                    )
                };
                if rc != 0 {
                    continue;
                }
                // SAFETY: `fstatat` succeeded and populated `st`.
                let st = unsafe { st.assume_init() };
                let mode_type = st.st_mode & libc::S_IFMT;
                let size = if st.st_size >= 0 {
                    Some(st.st_size as u64)
                } else {
                    None
                };
                (mode_type == libc::S_IFREG, mode_type == libc::S_IFDIR, size)
            } else {
                continue;
            };

            if is_dir {
                let name_os = OsStr::from_bytes(name_bytes);
                let sub_rel = dir.rel_path.join(name_os);
                if !is_dir_excluded_by_override(&sub_rel, walk_exclude_overrides) {
                    worker.local_subdirs.push(UnixDirWork {
                        io_path: dir.io_path.join(name_os),
                        rel_path: sub_rel,
                    });
                    if is_root_dir && worker.local_subdirs.len() >= 16 {
                        queue.push_batch(&mut worker.local_subdirs, ctx);
                    }
                }
            } else if is_reg {
                if is_root_dir && !worker.local_subdirs.is_empty() {
                    queue.push_batch(&mut worker.local_subdirs, ctx);
                }
                open_and_search_at(
                    raw_dir_fd,
                    UnixFileEntry {
                        name_ptr: name_cstr.as_ptr(),
                        name: name_bytes,
                        known_size,
                    },
                    dir,
                    ctx,
                    worker,
                );
            }
        }
    }

    #[cfg(target_os = "macos")]
    fn scan_macos_dir_bulk(
        dir_fd: libc::c_int,
        dir: &UnixDirWork,
        attr_buf: &mut [u32],
        queue: &DirQueue<UnixDirWork>,
        ctx: &FastSearchContext<'_>,
        walk_exclude_overrides: Option<&Override>,
        worker: &mut UnixWorkerState,
    ) -> Result<(), ()> {
        debug_assert_eq!(DARWIN_ATTR_CMN_NAME, libc::ATTR_CMN_NAME);
        debug_assert_eq!(DARWIN_ATTR_CMN_OBJTYPE, libc::ATTR_CMN_OBJTYPE);
        debug_assert_eq!(DARWIN_ATTR_FILE_DATALENGTH, libc::ATTR_FILE_DATALENGTH);

        let mut attr_list = libc::attrlist {
            bitmapcount: libc::ATTR_BIT_MAP_COUNT,
            reserved: 0,
            commonattr: libc::ATTR_CMN_RETURNED_ATTRS
                | libc::ATTR_CMN_NAME
                | libc::ATTR_CMN_OBJTYPE,
            volattr: 0,
            dirattr: 0,
            fileattr: libc::ATTR_FILE_DATALENGTH,
            forkattr: 0,
        };
        let buf_bytes_len = std::mem::size_of_val(attr_buf);
        let is_root_dir = dir.rel_path.as_os_str().is_empty();
        let mut saw_any_batch = false;

        loop {
            if ctx.should_stop() {
                return Ok(());
            }
            // SAFETY: `dir_fd` is an open directory fd; `attr_buf` is 4-byte aligned and writable.
            let count = unsafe {
                libc::getattrlistbulk(
                    dir_fd,
                    (&mut attr_list as *mut libc::attrlist).cast(),
                    attr_buf.as_mut_ptr().cast(),
                    buf_bytes_len,
                    0,
                )
            };
            if count < 0 {
                if std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                    continue;
                }
                return if saw_any_batch { Ok(()) } else { Err(()) };
            }
            if count == 0 {
                return Ok(());
            }
            saw_any_batch = true;

            // SAFETY: `attr_buf` contains initialized `u32` words spanning `buf_bytes_len` bytes.
            let bytes =
                unsafe { std::slice::from_raw_parts(attr_buf.as_ptr().cast::<u8>(), buf_bytes_len) };
            let mut offset = 0usize;
            for _ in 0..count {
                if ctx.should_stop() {
                    return Ok(());
                }
                let Some(entry) = parse_getattrlistbulk_entry(bytes, offset) else {
                    break;
                };
                offset = entry.next_offset;
                if entry.name.is_empty() || entry.name == b"." || entry.name == b".." {
                    continue;
                }
                if !ctx.include_hidden && entry.name[0] == b'.' {
                    continue;
                }
                if entry.obj_type == DARWIN_VDIR {
                    let name_os = OsStr::from_bytes(entry.name);
                    let sub_rel = dir.rel_path.join(name_os);
                    if !is_dir_excluded_by_override(&sub_rel, walk_exclude_overrides) {
                        worker.local_subdirs.push(UnixDirWork {
                            io_path: dir.io_path.join(name_os),
                            rel_path: sub_rel,
                        });
                        if is_root_dir && worker.local_subdirs.len() >= 16 {
                            queue.push_batch(&mut worker.local_subdirs, ctx);
                        }
                    }
                } else if entry.obj_type == DARWIN_VREG {
                    if is_root_dir && !worker.local_subdirs.is_empty() {
                        queue.push_batch(&mut worker.local_subdirs, ctx);
                    }
                    open_and_search_at(
                        dir_fd,
                        UnixFileEntry {
                            name_ptr: entry.name_with_nul.as_ptr().cast::<libc::c_char>(),
                            name: entry.name,
                            known_size: entry.file_size,
                        },
                        dir,
                        ctx,
                        worker,
                    );
                }
            }
        }
    }

    let queue = DirQueue::new(UnixDirWork {
        io_path: ctx.folder.path.clone(),
        rel_path: PathBuf::new(),
    });
    let num_threads = search_worker_threads();

    std::thread::scope(|scope| {
        for _ in 0..num_threads {
            let queue_ref = &queue;
            scope.spawn(move || {
                let mut worker = UnixWorkerState {
                    scratch: FileSearchScratch::new(ctx.multiline),
                    local_subdirs: Vec::new(),
                    local_results: Vec::new(),
                };
                #[cfg(target_os = "macos")]
                let mut attr_buf = vec![0u32; 8 * 1024];

                while let Some((dir, _guard)) = queue_ref.pop(ctx) {
                    let Ok(dir_cstr) = CString::new(dir.io_path.as_os_str().as_bytes()) else {
                        continue;
                    };
                    let raw_dir_fd = loop {
                        // SAFETY: `dir_cstr` is a NUL-terminated path string.
                        let fd = unsafe {
                            libc::open(
                                dir_cstr.as_ptr(),
                                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
                            )
                        };
                        if fd >= 0 {
                            break fd;
                        }
                        if std::io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
                            break -1;
                        }
                    };
                    if raw_dir_fd < 0 {
                        continue;
                    }
                    // SAFETY: `raw_dir_fd >= 0` is a freshly opened directory descriptor.
                    let dir_fd = unsafe { OwnedFd::from_raw_fd(raw_dir_fd) };

                    #[cfg(target_os = "macos")]
                    {
                        if scan_macos_dir_bulk(
                            dir_fd.as_raw_fd(),
                            &dir,
                            &mut attr_buf,
                            queue_ref,
                            ctx,
                            walk_exclude_overrides,
                            &mut worker,
                        )
                        .is_err()
                        {
                            // SAFETY: Rewind directory before falling back to `fdopendir`/`readdir`.
                            let _ = unsafe { libc::lseek(dir_fd.as_raw_fd(), 0, libc::SEEK_SET) };
                            scan_unix_dir_readdir(
                                dir_fd,
                                &dir,
                                queue_ref,
                                ctx,
                                walk_exclude_overrides,
                                &mut worker,
                            );
                        }
                    }
                    #[cfg(not(target_os = "macos"))]
                    {
                        scan_unix_dir_readdir(
                            dir_fd,
                            &dir,
                            queue_ref,
                            ctx,
                            walk_exclude_overrides,
                            &mut worker,
                        );
                    }

                    queue_ref.push_batch(&mut worker.local_subdirs, ctx);
                }

                if !worker.local_results.is_empty() {
                    let mut guard = collected.lock().unwrap_or_else(|e| e.into_inner());
                    guard.append(&mut worker.local_results);
                }
            });
        }
    });
}

fn walk_and_search_folder(
    folder: &WorkspaceFolder,
    query: &SearchQuery,
    matcher: &grep_regex::RegexMatcher,
    dirty_disk_paths: &[PathBuf],
    cancelled: Option<&AtomicBool>,
    results: &mut SearchResults,
) -> Result<(), String> {
    let budget = query.max_results.saturating_sub(results.total_matches);
    if budget == 0 {
        return Ok(());
    }

    let (walk_exclude_overrides, file_exclude_overrides) =
        build_exclude_overrides(&folder.path, &query.files_to_exclude)?;
    let include_overrides = build_include_overrides(&folder.path, &query.files_to_include)?;

    let multiline = query_is_multiline(query);
    let prefilter = LiteralPrefilter::from_query(query, multiline);
    let ctx = FastSearchContext {
        folder,
        matcher,
        prefilter: &prefilter,
        multiline,
        #[cfg(any(windows, unix))]
        include_hidden: query.include_hidden,
        context_before: query.context_lines_before,
        context_after: query.context_lines_after,
        file_exclude_overrides: file_exclude_overrides.as_ref(),
        include_overrides: include_overrides.as_ref(),
        dirty_disk_paths,
        budget,
        approx_matches: AtomicUsize::new(0),
        cancelled,
    };
    let collected = Mutex::new(Vec::new());

    #[cfg(any(windows, unix))]
    let use_fast_dir_walk = !query.use_gitignore && folder.path.is_dir();
    #[cfg(not(any(windows, unix)))]
    let use_fast_dir_walk = false;

    if use_fast_dir_walk {
        #[cfg(any(windows, unix))]
        walk_and_search_folder_fast(&ctx, walk_exclude_overrides.as_ref(), &collected);
    } else {
        let walk_parallel = build_workspace_walker(
            &folder.path,
            query.include_hidden,
            query.use_gitignore,
            walk_exclude_overrides,
        )
        .threads(search_worker_threads())
        .build_parallel();

        let mut builder = FolderSearchVisitorBuilder {
            ctx: &ctx,
            collected: &collected,
        };
        walk_parallel.visit(&mut builder);
    }

    let mut folder_results = collected.into_inner().unwrap_or_else(|e| e.into_inner());
    folder_results.sort_by(|a, b| a.relative_path.cmp(&b.relative_path));

    for mut file_res in folder_results {
        if results.total_matches >= query.max_results {
            break;
        }
        let remaining = query.max_results - results.total_matches;
        if file_res.matches.len() > remaining {
            file_res.matches.truncate(remaining);
        }
        if !file_res.matches.is_empty() {
            results.total_matches += file_res.matches.len();
            results.file_results.push(file_res);
        }
    }

    Ok(())
}

#[cfg(test)]
fn matches_glob(path_str: &str, pattern: &str) -> bool {
    let p = pattern.trim().replace('\\', "/");
    let path_str = path_str.replace('\\', "/");
    if p.is_empty() || p == "*" || p == "**" {
        return true;
    }

    if let Some(ext) = p.strip_prefix("*.") {
        return path_str.ends_with(&format!(".{ext}"));
    }

    if p.contains('*') {
        let (prefix, pattern_body) = if p.starts_with('/') {
            ("^", p.as_str())
        } else if let Some(rest) = p.strip_prefix("**/") {
            (r"^(?:^|.*/)", rest)
        } else {
            (r"^(?:^|.*/)", p.as_str())
        };

        let body = regex::escape(pattern_body)
            .replace(r"/\*\*/", r"/(?:.*/)?")
            .replace(r"\*\*", ".*")
            .replace(r"\*", "[^/]*");

        let regex_pat = format!("{prefix}{body}$");
        if let Ok(re) = regex::Regex::new(&regex_pat) {
            return re.is_match(&path_str);
        }
    }

    path_str.contains(&p)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_search_engine_basic_and_options() {
        let temp_dir =
            std::env::temp_dir().join(format!("rustcode_search_test_{}", uuid::Uuid::new_v4()));
        let folder_a = temp_dir.join("folder_a");
        let folder_b = temp_dir.join("folder_b");
        fs::create_dir_all(&folder_a).unwrap();
        fs::create_dir_all(&folder_b).unwrap();

        fs::write(
            folder_a.join("alpha.rs"),
            "fn hello_world() {\n    println!(\"Hello World\");\n}\n",
        )
        .unwrap();
        fs::write(
            folder_b.join("beta.js"),
            "function helloWorld() {\n  console.log('hello world');\n}\n",
        )
        .unwrap();

        let folders = vec![
            WorkspaceFolder::new(folder_a.clone(), Some("FolderA".to_string()), 0),
            WorkspaceFolder::new(folder_b.clone(), Some("FolderB".to_string()), 1),
        ];

        // 1. Case-insensitive search across folders
        let query = SearchQuery {
            query: "hello".to_string(),
            match_case: false,
            ..Default::default()
        };
        let results = search_text(&folders, &query);
        assert_eq!(results.file_results.len(), 2);
        assert!(results.total_matches >= 3);

        // 2. Case-sensitive search
        let query_case = SearchQuery {
            query: "Hello".to_string(),
            match_case: true,
            ..Default::default()
        };
        let results_case = search_text(&folders, &query_case);
        assert_eq!(results_case.file_results.len(), 1);
        assert_eq!(results_case.file_results[0].folder_name, "FolderA");

        // 3. Whole word search
        let query_word = SearchQuery {
            query: "hello_world".to_string(),
            match_whole_word: true,
            ..Default::default()
        };
        let results_word = search_text(&folders, &query_word);
        assert_eq!(results_word.file_results.len(), 1);

        // 4. File search
        let matched_files = search_files(&folders, "alpha", 10);
        assert_eq!(matched_files.len(), 1);
        assert!(matched_files[0].ends_with("alpha.rs"));

        // Cleanup
        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_search_engine_relative_directory_globs() {
        // Direct matches_glob unit tests for relative patterns across directory depths
        assert!(matches_glob("/workspace/project/src/main.rs", "src/**/*.rs"));
        assert!(matches_glob(
            "/workspace/project/src/handlers/auth.rs",
            "src/**/*.rs"
        ));
        assert!(matches_glob(
            "/workspace/project/src/handlers/sub/deep.rs",
            "src/**/*.rs"
        ));
        assert!(!matches_glob(
            "/workspace/project/tests/test_main.rs",
            "src/**/*.rs"
        ));
        assert!(!matches_glob("/workspace/project/src/main.js", "src/**/*.rs"));

        assert!(matches_glob(
            "/workspace/project/src/handlers/auth.rs",
            "handlers/*"
        ));
        assert!(matches_glob(
            "/workspace/project/src/handlers/data.rs",
            "handlers/*"
        ));
        assert!(!matches_glob(
            "/workspace/project/src/handlers/sub/deep.rs",
            "handlers/*"
        ));
        assert!(!matches_glob(
            "/workspace/project/src/main.rs",
            "handlers/*"
        ));

        assert!(matches_glob("/workspace/project/src/main.rs", "src/*"));
        assert!(matches_glob("/workspace/project/src/lib.rs", "src/*"));
        assert!(!matches_glob(
            "/workspace/project/src/handlers/auth.rs",
            "src/*"
        ));

        // Full search_text integration test across nested directory structure
        let temp_dir =
            std::env::temp_dir().join(format!("rustcode_glob_test_{}", uuid::Uuid::new_v4()));
        let src_dir = temp_dir.join("src");
        let handlers_dir = src_dir.join("handlers");
        let sub_dir = handlers_dir.join("sub");
        let tests_dir = temp_dir.join("tests");
        let docs_dir = temp_dir.join("docs");

        fs::create_dir_all(&sub_dir).unwrap();
        fs::create_dir_all(&tests_dir).unwrap();
        fs::create_dir_all(&docs_dir).unwrap();

        let code = "fn target_fn() {\n    println!(\"found\");\n}\n";
        fs::write(src_dir.join("main.rs"), code).unwrap();
        fs::write(src_dir.join("lib.rs"), code).unwrap();
        fs::write(handlers_dir.join("auth.rs"), code).unwrap();
        fs::write(handlers_dir.join("data.rs"), code).unwrap();
        fs::write(sub_dir.join("deep.rs"), code).unwrap();
        fs::write(tests_dir.join("test_main.rs"), code).unwrap();
        fs::write(docs_dir.join("readme.txt"), "target_fn doc reference\n").unwrap();

        let folders = vec![WorkspaceFolder::new(
            temp_dir.clone(),
            Some("Root".to_string()),
            0,
        )];

        // 1. Relative recursive glob: src/**/*.rs -> matches all 5 files in src tree
        let query_recursive = SearchQuery {
            query: "target_fn".to_string(),
            files_to_include: vec!["src/**/*.rs".to_string()],
            ..Default::default()
        };
        let res_recursive = search_text(&folders, &query_recursive);
        assert_eq!(res_recursive.file_results.len(), 5);
        assert_eq!(res_recursive.total_matches, 5);

        // 2. Relative single-directory glob: handlers/* -> matches auth.rs and data.rs only (not sub/deep.rs)
        let query_handlers = SearchQuery {
            query: "target_fn".to_string(),
            files_to_include: vec!["handlers/*".to_string()],
            ..Default::default()
        };
        let res_handlers = search_text(&folders, &query_handlers);
        assert_eq!(res_handlers.file_results.len(), 2);
        assert_eq!(res_handlers.total_matches, 2);

        // 3. Relative direct child glob: src/* -> matches main.rs and lib.rs only
        let query_src_direct = SearchQuery {
            query: "target_fn".to_string(),
            files_to_include: vec!["src/*".to_string()],
            ..Default::default()
        };
        let res_src_direct = search_text(&folders, &query_src_direct);
        assert_eq!(res_src_direct.file_results.len(), 2);
        assert_eq!(res_src_direct.total_matches, 2);

        // 4. Relative directory exclude: exclude handlers/*
        let query_exclude = SearchQuery {
            query: "target_fn".to_string(),
            files_to_include: vec!["src/**/*.rs".to_string()],
            files_to_exclude: vec!["handlers/*".to_string()],
            ..Default::default()
        };
        let res_exclude = search_text(&folders, &query_exclude);
        assert_eq!(res_exclude.file_results.len(), 3); // main.rs, lib.rs, deep.rs
        assert_eq!(res_exclude.total_matches, 3);

        // Cleanup
        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_ripgrep_gitignore_hidden_regex_smart_case_and_errors() {
        let temp_dir =
            std::env::temp_dir().join(format!("rustcode_rg_m3_12_{}", uuid::Uuid::new_v4()));
        let src_dir = temp_dir.join("src");
        let target_dir = temp_dir.join("target");
        let hidden_dir = temp_dir.join(".hidden_cfg");
        fs::create_dir_all(&src_dir).unwrap();
        fs::create_dir_all(&target_dir).unwrap();
        fs::create_dir_all(&hidden_dir).unwrap();

        fs::write(temp_dir.join(".gitignore"), "ignored.rs\nignored_dir/\n").unwrap();
        fs::create_dir_all(temp_dir.join("ignored_dir")).unwrap();
        fs::write(temp_dir.join("ignored_dir/skip.rs"), "needle_token\n").unwrap();
        fs::write(src_dir.join("ignored.rs"), "needle_token\n").unwrap();
        fs::write(src_dir.join("visible.rs"), "needle_token foo[0].bar() 🚀needle\n").unwrap();
        fs::write(src_dir.join("notes.md"), "Needle_Token\n").unwrap();
        fs::write(target_dir.join("artifact.rs"), "needle_token\n").unwrap();
        fs::write(temp_dir.join(".env"), "needle_token\n").unwrap();
        fs::write(hidden_dir.join("cfg.rs"), "needle_token\n").unwrap();

        let folders = vec![WorkspaceFolder::new(
            temp_dir.clone(),
            Some("Workspace".to_string()),
            0,
        )];

        // 1. Honors .gitignore & hidden files by default, plus files_to_exclude = ["target/**"]
        let q_default = SearchQuery {
            query: "needle_token".to_string(),
            files_to_exclude: vec!["target/**".to_string()],
            ..Default::default()
        };
        let r_default = try_search_text(&folders, &q_default).unwrap();
        assert_eq!(r_default.file_results.len(), 2); // visible.rs and notes.md only
        assert!(r_default
            .file_results
            .iter()
            .all(|f| !f.file_path.ends_with("ignored.rs")
                && !f.file_path.ends_with("skip.rs")
                && !f.file_path.ends_with(".env")));

        // 2. files_to_include = ["*.rs"] narrows to visible.rs while still honoring .gitignore
        let q_include = SearchQuery {
            query: "needle_token".to_string(),
            files_to_include: vec!["*.rs".to_string()],
            files_to_exclude: vec!["target/**".to_string()],
            ..Default::default()
        };
        let r_include = try_search_text(&folders, &q_include).unwrap();
        assert_eq!(r_include.file_results.len(), 1);
        assert!(r_include.file_results[0].file_path.ends_with("visible.rs"));

        // 3. include_hidden = true surfaces .env and .hidden_cfg/cfg.rs
        let q_hidden = SearchQuery {
            query: "needle_token".to_string(),
            include_hidden: true,
            files_to_exclude: vec!["target/**".to_string()],
            ..Default::default()
        };
        let r_hidden = try_search_text(&folders, &q_hidden).unwrap();
        assert_eq!(r_hidden.file_results.len(), 4);

        // 4. Literal mode escapes regex metacharacters like foo[0].bar()
        let q_literal = SearchQuery {
            query: "foo[0].bar()".to_string(),
            is_regex: false,
            files_to_include: vec!["*.rs".to_string()],
            files_to_exclude: vec!["target/**".to_string()],
            ..Default::default()
        };
        let r_literal = try_search_text(&folders, &q_literal).unwrap();
        assert_eq!(r_literal.total_matches, 1);

        // 5. Smart-case: lowercase matches both, uppercase is case-sensitive
        let q_smart_lower = SearchQuery {
            query: "needle_token".to_string(),
            smart_case: true,
            files_to_exclude: vec!["target/**".to_string()],
            ..Default::default()
        };
        assert_eq!(try_search_text(&folders, &q_smart_lower).unwrap().file_results.len(), 2);

        let q_smart_upper = SearchQuery {
            query: "Needle_Token".to_string(),
            smart_case: true,
            files_to_exclude: vec!["target/**".to_string()],
            ..Default::default()
        };
        let r_smart_upper = try_search_text(&folders, &q_smart_upper).unwrap();
        assert_eq!(r_smart_upper.file_results.len(), 1);
        assert!(r_smart_upper.file_results[0].file_path.ends_with("notes.md"));

        // 6. UTF-16 & byte offsets for Unicode matches
        let q_emoji = SearchQuery {
            query: "needle".to_string(),
            match_case: true,
            files_to_include: vec!["*.rs".to_string()],
            files_to_exclude: vec!["target/**".to_string()],
            ..Default::default()
        };
        let r_emoji = try_search_text(&folders, &q_emoji).unwrap();
        let last_match = r_emoji.file_results[0].matches.last().unwrap();
        let (b_start, b_end) = last_match.byte_col_range();
        let (u16_start, u16_end) = last_match.utf16_col_range();
        assert_eq!(&last_match.line_content[b_start..b_end], "needle");
        assert!(u16_start > last_match.start_col); // 🚀 is 1 char (4 UTF-8 bytes, 2 UTF-16 units)
        assert_eq!(u16_end - u16_start, "needle".len());

        // 7. Invalid regex returns Err gracefully without panicking
        let q_bad = SearchQuery {
            query: "[unclosed(".to_string(),
            is_regex: true,
            ..Default::default()
        };
        assert!(try_search_text(&folders, &q_bad).is_err());
        assert_eq!(search_text(&folders, &q_bad).total_matches, 0);

        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_replace_in_workspace_literal_and_regex_capture_groups() {
        let temp_dir =
            std::env::temp_dir().join(format!("rustcode_replace_m3_13_{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&temp_dir).unwrap();

        fs::write(temp_dir.join(".gitignore"), "ignored.rs\n").unwrap();
        let file_a = temp_dir.join("a.rs");
        let file_b = temp_dir.join("b.rs");
        let file_ignored = temp_dir.join("ignored.rs");

        fs::write(&file_a, "fn old_alpha() {}\r\nfn old_beta() {}\r\n").unwrap();
        fs::write(&file_b, "fn old_gamma() {}\n").unwrap();
        fs::write(&file_ignored, "fn old_secret() {}\n").unwrap();

        let folders = vec![WorkspaceFolder::new(
            temp_dir.clone(),
            Some("ReplaceRoot".to_string()),
            0,
        )];

        // 1. Regex capture group $1 replacement across multiple files (preserving CRLF & .gitignore)
        let regex_query = SearchQuery {
            query: r"fn old_(\w+)".to_string(),
            is_regex: true,
            ..Default::default()
        };
        let res = replace_in_workspace(&folders, &regex_query, "fn new_$1").unwrap();
        assert_eq!(res.files_modified, 2);
        assert_eq!(res.total_replacements, 3);
        assert_eq!(
            fs::read_to_string(&file_a).unwrap(),
            "fn new_alpha() {}\r\nfn new_beta() {}\r\n"
        );
        assert_eq!(
            fs::read_to_string(&file_b).unwrap(),
            "fn new_gamma() {}\n"
        );
        assert_eq!(
            fs::read_to_string(&file_ignored).unwrap(),
            "fn old_secret() {}\n"
        );

        // 2. Literal replacement treats $1 literally
        let lit_query = SearchQuery {
            query: "new_alpha".to_string(),
            is_regex: false,
            ..Default::default()
        };
        let res_lit = replace_in_workspace(&folders, &lit_query, "$1_alpha").unwrap();
        assert_eq!(res_lit.files_modified, 1);
        assert_eq!(res_lit.total_replacements, 1);
        assert_eq!(
            fs::read_to_string(&file_a).unwrap(),
            "fn $1_alpha() {}\r\nfn new_beta() {}\r\n"
        );

        // 3. Invalid regex returns Err and leaves disk untouched
        let bad_query = SearchQuery {
            query: "(unclosed".to_string(),
            is_regex: true,
            ..Default::default()
        };
        assert!(replace_in_workspace(&folders, &bad_query, "x").is_err());

        // 4. Open buffer helper parity
        let (buf_out, count) = replace_in_text("let old_v = 1;", &regex_query, "let $1").unwrap();
        assert_eq!(count, 0);
        assert_eq!(buf_out, "let old_v = 1;");

        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_search_files_nucleo_ranking() {
        let temp_dir =
            std::env::temp_dir().join(format!("rustcode_files_nucleo_{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(temp_dir.join("src")).unwrap();
        fs::write(temp_dir.join("src/s_e_a_r_c_h.rs"), "").unwrap();
        fs::write(temp_dir.join("src/globalSearchEngine.rs"), "").unwrap();
        fs::write(temp_dir.join("src/search_files.rs"), "").unwrap();

        let folders = vec![WorkspaceFolder::new(
            temp_dir.clone(),
            Some("Root".to_string()),
            0,
        )];

        let ranked = search_files(&folders, "search", 10);
        assert_eq!(ranked.len(), 3);
        assert!(ranked[0].ends_with("search_files.rs"));
        assert!(ranked[1].ends_with("globalSearchEngine.rs"));
        assert!(ranked[2].ends_with("s_e_a_r_c_h.rs"));

        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_preserve_case_and_single_match_replace() {
        assert_eq!(apply_preserve_case("ESP32", "esp8266"), "ESP8266");
        assert_eq!(apply_preserve_case("esp32", "ESP8266"), "esp8266");
        assert_eq!(apply_preserve_case("Camera", "sensor"), "Sensor");
        assert_eq!(apply_preserve_case("Camera", "SENSOR"), "Sensor");
        assert_eq!(apply_preserve_case("camelCase", "NewName"), "newName");
        assert_eq!(apply_preserve_case("PascalCase", "newName"), "NewName");

        let q = SearchQuery {
            query: "foo".to_string(),
            match_case: false,
            ..Default::default()
        };
        let (out, count) =
            replace_in_text_with_options("FOO foo Foo\n", &q, "bar", true).unwrap();
        assert_eq!(count, 3);
        assert_eq!(out, "BAR bar Bar\n");

        // Replace only the second occurrence on line 1 (start_col=4, end_col=7)
        let (single_out, replaced) =
            replace_single_match_in_text("FOO foo Foo\n", &q, 1, 4, 7, "baz", true).unwrap();
        assert!(replaced);
        assert_eq!(single_out, "FOO baz Foo\n");

        // Stale offsets do not corrupt text
        let (stale_out, stale_replaced) =
            replace_single_match_in_text("FOO baz Foo\n", &q, 1, 4, 7, "qux", true).unwrap();
        assert!(!stale_replaced);
        assert_eq!(stale_out, "FOO baz Foo\n");
    }

    #[test]
    fn test_parse_glob_list_and_cancellable_search() {
        assert_eq!(
            parse_glob_list("src/**/*.rs, *.{ts,tsx},  dist/** "),
            vec!["src/**/*.rs", "*.{ts,tsx}", "dist/**"]
        );
        assert!(parse_glob_list("  , , ").is_empty());

        let temp_dir =
            std::env::temp_dir().join(format!("rustcode_cancel_{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&temp_dir).unwrap();
        fs::write(temp_dir.join("a.rs"), "needle\n").unwrap();
        let folders = vec![WorkspaceFolder::new(temp_dir.clone(), None, 0)];
        let q = SearchQuery {
            query: "needle".to_string(),
            ..Default::default()
        };

        let cancelled = AtomicBool::new(true);
        let res = try_search_text_cancellable(&folders, &q, Some(&cancelled)).unwrap();
        assert_eq!(res.total_matches, 0);

        let not_cancelled = AtomicBool::new(false);
        let res2 = try_search_text_cancellable(&folders, &q, Some(&not_cancelled)).unwrap();
        assert_eq!(res2.total_matches, 1);

        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_merge_files_and_search_excludes_with_false_override() {
        let cfg = ConfigurationService::new();
        cfg.load_user_settings(
            r#"{
                "files.exclude": {
                    "**/vendor": true,
                    "**/generated": true
                },
                "search.exclude": {
                    "**/target": false,
                    "**/generated": false,
                    "**/dist": true
                },
                "search.useIgnoreFiles": false
            }"#,
        )
        .unwrap();

        let (excludes, use_ignore) = resolve_search_config_excludes(&cfg, None);
        assert!(!use_ignore);
        assert!(excludes.contains(&"**/vendor".to_string()));
        assert!(excludes.contains(&"**/dist".to_string()));
        assert!(excludes.contains(&"**/node_modules".to_string()));
        assert!(
            !excludes.contains(&"**/target".to_string()),
            "search.exclude false must override default target exclusion"
        );
        assert!(
            !excludes.contains(&"**/generated".to_string()),
            "search.exclude false must override files.exclude generated exclusion"
        );

        let temp_dir =
            std::env::temp_dir().join(format!("rustcode_cfg_exc_{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(temp_dir.join("vendor")).unwrap();
        fs::create_dir_all(temp_dir.join("generated")).unwrap();
        fs::create_dir_all(temp_dir.join("target")).unwrap();
        fs::create_dir_all(temp_dir.join("dist")).unwrap();
        fs::write(temp_dir.join("vendor/a.rs"), "probe_token\n").unwrap();
        fs::write(temp_dir.join("generated/b.rs"), "probe_token\n").unwrap();
        fs::write(temp_dir.join("target/c.rs"), "probe_token\n").unwrap();
        fs::write(temp_dir.join("dist/d.rs"), "probe_token\n").unwrap();

        let folders = vec![WorkspaceFolder::new(temp_dir.clone(), None, 0)];
        let mut q = SearchQuery {
            query: "probe_token".to_string(),
            ..Default::default()
        };
        q.apply_config(&cfg, Some(&temp_dir));

        let res = try_search_text(&folders, &q).unwrap();
        let names: Vec<String> = res
            .file_results
            .iter()
            .map(|f| f.relative_path.to_string_lossy().replace('\\', "/"))
            .collect();
        assert!(names.contains(&"generated/b.rs".to_string()));
        assert!(names.contains(&"target/c.rs".to_string()));
        assert!(!names.contains(&"vendor/a.rs".to_string()));
        assert!(!names.contains(&"dist/d.rs".to_string()));

        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_multiline_literal_and_regex_search_and_context_lines() {
        let temp_dir =
            std::env::temp_dir().join(format!("rustcode_multiline_{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&temp_dir).unwrap();
        let file = temp_dir.join("sample.rs");
        fs::write(
            &file,
            "line_one\r\nfn alpha(\r\n    arg: i32\r\n) {\r\n    body();\r\n}\r\nline_seven\r\n",
        )
        .unwrap();

        let folders = vec![WorkspaceFolder::new(temp_dir.clone(), None, 0)];

        // Literal multiline search with \n matches CRLF file + populates context lines
        let q_lit = SearchQuery {
            query: "fn alpha(\n    arg: i32".to_string(),
            is_regex: false,
            context_lines_before: 1,
            context_lines_after: 2,
            ..Default::default()
        };
        let res_lit = try_search_text(&folders, &q_lit).unwrap();
        assert_eq!(res_lit.total_matches, 1);
        let m = &res_lit.file_results[0].matches[0];
        assert_eq!(m.line_number, 2);
        assert_eq!(m.end_line_number, 3);
        assert!(m.is_multiline());
        assert_eq!(m.context_before, vec![(1, "line_one".to_string())]);
        assert_eq!(
            m.context_after,
            vec![(4, ") {".to_string()), (5, "    body();".to_string())]
        );

        // Regex multiline search
        let q_re = SearchQuery {
            query: r"fn alpha\(\r?\n\s+arg: (\w+)".to_string(),
            is_regex: true,
            ..Default::default()
        };
        let res_re = try_search_text(&folders, &q_re).unwrap();
        assert_eq!(res_re.total_matches, 1);
        assert_eq!(res_re.file_results[0].matches[0].line_number, 2);
        assert_eq!(res_re.file_results[0].matches[0].end_line_number, 3);

        // Multiline replace
        let (replaced, count) = replace_in_text(
            "fn alpha(\n    arg: i32\n) {}\n",
            &q_re,
            "fn beta(\n    val: $1",
        )
        .unwrap();
        assert_eq!(count, 1);
        assert!(replaced.contains("fn beta(\n    val: i32"));

        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_open_editors_and_dirty_untitled_buffer_deduplication() {
        let temp_dir =
            std::env::temp_dir().join(format!("rustcode_open_bufs_{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&temp_dir).unwrap();
        let disk_file = temp_dir.join("main.rs");
        let clean_file = temp_dir.join("other.rs");
        fs::write(&disk_file, "let stale_token = 1;\n").unwrap();
        fs::write(&clean_file, "let shared_token = 2;\n").unwrap();

        let folders = vec![WorkspaceFolder::new(temp_dir.clone(), Some("Ws".into()), 0)];
        let buffers = vec![
            OpenEditorBuffer {
                uri: rustcode_platform::path_to_file_uri(&disk_file),
                title: "main.rs".to_string(),
                path: Some(disk_file.clone()),
                content: "let live_unsaved_token = 99;\nlet shared_token = 3;\n".to_string(),
                is_dirty: true,
            },
            OpenEditorBuffer {
                uri: "untitled:Untitled-1".to_string(),
                title: "Untitled-1".to_string(),
                path: None,
                content: "let shared_token = 4;\n".to_string(),
                is_dirty: true,
            },
        ];

        // 1. Stale disk content in dirty file must NOT match
        let q_stale = SearchQuery {
            query: "stale_token".to_string(),
            ..Default::default()
        };
        let r_stale = try_search_text_with_open_buffers(&folders, &q_stale, &buffers, None).unwrap();
        assert_eq!(r_stale.total_matches, 0);

        // 2. Live unsaved edit matches once
        let q_live = SearchQuery {
            query: "live_unsaved_token".to_string(),
            ..Default::default()
        };
        let r_live = try_search_text_with_open_buffers(&folders, &q_live, &buffers, None).unwrap();
        assert_eq!(r_live.total_matches, 1);
        assert_eq!(r_live.file_results[0].file_path, disk_file);

        // 3. Shared token matches disk clean file + dirty main.rs (once, deduplicated) + Untitled-1
        let q_shared = SearchQuery {
            query: "shared_token".to_string(),
            ..Default::default()
        };
        let r_shared =
            try_search_text_with_open_buffers(&folders, &q_shared, &buffers, None).unwrap();
        assert_eq!(r_shared.file_results.len(), 3);
        assert_eq!(r_shared.total_matches, 3);

        // 4. only_open_editors skips clean_file on disk
        let q_open_only = SearchQuery {
            query: "shared_token".to_string(),
            only_open_editors: true,
            ..Default::default()
        };
        let r_open_only =
            try_search_text_with_open_buffers(&folders, &q_open_only, &buffers, None).unwrap();
        assert_eq!(r_open_only.file_results.len(), 2);
        assert!(r_open_only
            .file_results
            .iter()
            .all(|f| f.file_path != clean_file));

        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_replace_in_workspace_excludes_dismissed_matches_and_files() {
        let temp_dir =
            std::env::temp_dir().join(format!("rustcode_dismiss_rep_{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&temp_dir).unwrap();
        let file_a = temp_dir.join("a.rs");
        let file_b = temp_dir.join("b.rs");
        fs::write(&file_a, "foo alpha\nfoo beta\nfoo gamma\n").unwrap();
        fs::write(&file_b, "foo delta\n").unwrap();

        let folders = vec![WorkspaceFolder::new(temp_dir.clone(), None, 0)];
        let q = SearchQuery {
            query: "foo".to_string(),
            ..Default::default()
        };
        let mut skipped_files = HashSet::new();
        skipped_files.insert(file_b.clone());
        let mut dismissed_matches = HashSet::new();
        dismissed_matches.insert(DismissedMatch {
            file_path: file_a.clone(),
            line_number: 2,
            start_col: 0,
            end_col: 3,
        });

        let outcome = replace_in_workspace_with_dismissals(
            &folders,
            &q,
            "bar",
            false,
            &skipped_files,
            &dismissed_matches,
        )
        .unwrap();
        assert_eq!(outcome.files_modified, 1);
        assert_eq!(outcome.total_replacements, 2);
        assert_eq!(
            fs::read_to_string(&file_a).unwrap(),
            "bar alpha\nfoo beta\nbar gamma\n"
        );
        assert_eq!(fs::read_to_string(&file_b).unwrap(), "foo delta\n");

        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_replace_single_match_multiline_literal_and_regex_and_utf8_offset() {
        // Multibyte UTF-8 offset flooring inside byte_offset_to_line_and_col must never panic.
        let utf8 = "αβ\nγδ";
        let (ln, col) = byte_offset_to_line_and_col(utf8, 1);
        assert_eq!((ln, col), (1, 0));
        let (ln2, col2) = byte_offset_to_line_and_col(utf8, 6); // inside 'γ' (bytes 5..7)
        assert_eq!((ln2, col2), (2, 0));

        // Multiline literal single-match replace replaces ONLY the targeted occurrence.
        let src = "alpha\nbeta\nkeep\nalpha\nbeta\n";
        let q_lit = SearchQuery {
            query: "alpha\nbeta".to_string(),
            ..Default::default()
        };
        let found = search_in_buffer(src, &q_lit, 100).unwrap();
        assert_eq!(found.len(), 2);
        let second = &found[1];
        let (updated, replaced) = replace_single_match_in_text(
            src,
            &q_lit,
            second.line_number,
            second.start_col,
            second.end_col,
            "REPLACED",
            false,
        )
        .unwrap();
        assert!(replaced);
        assert_eq!(updated, "alpha\nbeta\nkeep\nREPLACED\n");

        // Multiline regex single-match replace expands capture groups cleanly.
        let q_re = SearchQuery {
            query: r"(\w+)\n(beta)".to_string(),
            is_regex: true,
            ..Default::default()
        };
        let found_re = search_in_buffer(src, &q_re, 100).unwrap();
        assert_eq!(found_re.len(), 2);
        let first = &found_re[0];
        let (updated_re, replaced_re) = replace_single_match_in_text(
            src,
            &q_re,
            first.line_number,
            first.start_col,
            first.end_col,
            "$2::$1",
            false,
        )
        .unwrap();
        assert!(replaced_re);
        assert_eq!(updated_re, "beta::alpha\nkeep\nalpha\nbeta\n");
    }

    #[test]
    fn test_fast_walker_and_gitignore_parity_binary_bom_unicode_large_and_limits() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::create_dir_all(root.join("shard_00/sub")).unwrap();
        fs::create_dir_all(root.join("shard_01")).unwrap();
        fs::create_dir_all(root.join("excluded_dir")).unwrap();
        fs::create_dir_all(root.join(".hidden_dir")).unwrap();

        // Standard matches, multiple lines, case variations
        fs::write(
            root.join("shard_00/a.rs"),
            "line 1 ok\nlet x = \"RUSTCODE_PERF_NEEDLE_100K\";\nlet y = \"rustcode_perf_needle_100k\";\nline 4\n",
        )
        .unwrap();
        fs::write(
            root.join("shard_00/sub/deep.rs"),
            "pub fn f() { /* Needle_Hit_100K */ }\n",
        )
        .unwrap();
        // Empty file and file shorter than needle
        fs::write(root.join("shard_00/empty.rs"), b"").unwrap();
        fs::write(root.join("shard_00/tiny.rs"), b"short\n").unwrap();
        // Binary file with NUL byte must be skipped even when containing the literal
        fs::write(
            root.join("shard_01/bin.dat"),
            b"prefix\x00RUSTCODE_PERF_NEEDLE_100K\n",
        )
        .unwrap();
        // Invalid UTF-8 on matching line must be skipped without aborting search
        fs::write(
            root.join("shard_01/bad_utf8.rs"),
            b"\x80\x81 bad RUSTCODE_PERF_NEEDLE_100K\n",
        )
        .unwrap();
        // UTF-8 BOM file
        fs::write(
            root.join("shard_01/bom_utf8.rs"),
            b"\xEF\xBB\xBFRUSTCODE_PERF_NEEDLE_100K\n",
        )
        .unwrap();
        // UTF-16 LE BOM file
        let mut utf16 = vec![0xFFu8, 0xFEu8];
        for unit in "RUSTCODE_PERF_NEEDLE_100K\n".encode_utf16() {
            utf16.extend_from_slice(&unit.to_le_bytes());
        }
        fs::write(root.join("shard_01/bom_utf16.rs"), &utf16).unwrap();
        // Unicode simple case folding (`ſ` U+017F <-> `s`, `K` U+212A <-> `k`)
        fs::write(
            root.join("shard_01/unicode_fold.rs"),
            "ru\u{017F}tcode_perf_needle_100\u{212A}\n",
        )
        .unwrap();
        // Large file (> 64 KiB SMALL_FILE_BUF_LEN) with match near the end
        let mut large = "filler line without any target text here\n".repeat(2000);
        assert!(large.len() > SMALL_FILE_BUF_LEN);
        large.push_str("tail RUSTCODE_PERF_NEEDLE_100K end\n");
        fs::write(root.join("shard_01/large.rs"), &large).unwrap();
        // Excluded & hidden files
        fs::write(
            root.join("excluded_dir/skip.rs"),
            "RUSTCODE_PERF_NEEDLE_100K\n",
        )
        .unwrap();
        fs::write(
            root.join(".hidden_dir/secret.rs"),
            "RUSTCODE_PERF_NEEDLE_100K\n",
        )
        .unwrap();
        fs::write(root.join(".dotfile.rs"), "RUSTCODE_PERF_NEEDLE_100K\n").unwrap();
        // `.gitignore` file (only honored when `use_gitignore == true`)
        fs::write(root.join(".gitignore"), "git_ignored.rs\n").unwrap();
        fs::write(
            root.join("shard_01/git_ignored.rs"),
            "RUSTCODE_PERF_NEEDLE_100K\n",
        )
        .unwrap();

        let folders = vec![WorkspaceFolder::new(
            root.to_path_buf(),
            Some("TestWs".to_string()),
            0,
        )];

        // 1. Literal case-insensitive vs regex parity when `use_gitignore == false` (fast walker)
        let q_fast_lit = SearchQuery {
            query: "RUSTCODE_PERF_NEEDLE_100K".to_string(),
            use_gitignore: false,
            files_to_exclude: vec!["excluded_dir".to_string()],
            context_lines_before: 1,
            context_lines_after: 1,
            ..Default::default()
        };
        let q_fast_re = SearchQuery {
            is_regex: true,
            ..q_fast_lit.clone()
        };
        let res_lit = try_search_text(&folders, &q_fast_lit).unwrap();
        let res_re = try_search_text(&folders, &q_fast_re).unwrap();
        assert_eq!(res_lit.file_results, res_re.file_results);
        assert_eq!(res_lit.total_matches, res_re.total_matches);

        let matched_rels: Vec<String> = res_lit
            .file_results
            .iter()
            .map(|f| f.relative_path.to_string_lossy().replace('\\', "/"))
            .collect();
        assert_eq!(
            matched_rels,
            vec![
                "shard_00/a.rs",
                "shard_01/bom_utf16.rs",
                "shard_01/bom_utf8.rs",
                "shard_01/git_ignored.rs",
                "shard_01/large.rs",
                "shard_01/unicode_fold.rs",
            ]
        );
        // Verify exact line numbers, offsets, and context lines on shard_00/a.rs
        let a_res = &res_lit.file_results[0];
        assert_eq!(a_res.file_path, root.join("shard_00").join("a.rs"));
        assert_eq!(a_res.matches.len(), 2);
        assert_eq!(a_res.matches[0].line_number, 2);
        assert_eq!(a_res.matches[0].start_col, 9);
        assert_eq!(a_res.matches[0].end_col, 34);
        assert_eq!(
            a_res.matches[0].context_before,
            vec![(1, "line 1 ok".to_string())]
        );
        assert_eq!(a_res.matches[1].line_number, 3);
        assert_eq!(
            a_res.matches[1].context_after,
            vec![(4, "line 4".to_string())]
        );
        // Verify line number in >64 KiB streaming file
        let large_res = res_lit
            .file_results
            .iter()
            .find(|f| f.relative_path.ends_with("large.rs"))
            .unwrap();
        assert_eq!(large_res.matches.len(), 1);
        assert_eq!(large_res.matches[0].line_number, 2001);
        assert_eq!(large_res.matches[0].start_col, 5);

        // 2. `use_gitignore == true` excludes `git_ignored.rs` and matches regex parity
        let q_gi = SearchQuery {
            use_gitignore: true,
            ..q_fast_lit.clone()
        };
        let res_gi = try_search_text(&folders, &q_gi).unwrap();
        let gi_rels: Vec<String> = res_gi
            .file_results
            .iter()
            .map(|f| f.relative_path.to_string_lossy().replace('\\', "/"))
            .collect();
        assert!(!gi_rels.contains(&"shard_01/git_ignored.rs".to_string()));
        assert_eq!(gi_rels.len(), 5);

        // 3. `include_hidden == true` on fast walker surfaces `.dotfile.rs` and `.hidden_dir/secret.rs`
        let q_hidden = SearchQuery {
            include_hidden: true,
            ..q_fast_lit.clone()
        };
        let res_hidden = try_search_text(&folders, &q_hidden).unwrap();
        let hidden_rels: Vec<String> = res_hidden
            .file_results
            .iter()
            .map(|f| f.relative_path.to_string_lossy().replace('\\', "/"))
            .collect();
        assert!(hidden_rels.contains(&".dotfile.rs".to_string()));
        assert!(hidden_rels.contains(&".hidden_dir/secret.rs".to_string()));

        // 4. Case-sensitive literal query skips lowercase and Unicode-folded entries
        let q_exact = SearchQuery {
            match_case: true,
            context_lines_before: 0,
            context_lines_after: 0,
            ..q_fast_lit.clone()
        };
        let res_exact = try_search_text(&folders, &q_exact).unwrap();
        assert_eq!(res_exact.file_results[0].matches.len(), 1);
        assert!(res_exact
            .file_results
            .iter()
            .all(|f| !f.relative_path.ends_with("unicode_fold.rs")));

        // 5. `max_results` truncation and cancellation on fast walker
        let q_limited = SearchQuery {
            max_results: 2,
            ..q_fast_lit.clone()
        };
        let res_limited = try_search_text(&folders, &q_limited).unwrap();
        assert_eq!(res_limited.total_matches, 2);

        let cancelled = AtomicBool::new(true);
        let res_cancel =
            try_search_text_cancellable(&folders, &q_fast_lit, Some(&cancelled)).unwrap();
        assert_eq!(res_cancel.total_matches, 0);

        // 6. Include glob on fast walker
        let q_inc = SearchQuery {
            query: "needle_hit_100k".to_string(),
            use_gitignore: false,
            files_to_include: vec!["**/sub/*.rs".to_string()],
            ..Default::default()
        };
        let res_inc = try_search_text(&folders, &q_inc).unwrap();
        assert_eq!(res_inc.total_matches, 1);
        assert_eq!(
            res_inc.file_results[0]
                .relative_path
                .to_string_lossy()
                .replace('\\', "/"),
            "shard_00/sub/deep.rs"
        );
    }

    #[test]
    fn test_literal_prefilter_anchor_and_darwin_bulk_entry_parser() {
        // Query composed exclusively of special-fold letters (`i`/`k`/`s`) safely disables anchor.
        let q_special = SearchQuery {
            query: "kiss".to_string(),
            match_case: false,
            ..Default::default()
        };
        let pf_special = LiteralPrefilter::from_query(&q_special, false);
        assert!(matches!(pf_special, LiteralPrefilter::None));
        assert!(pf_special.may_match(b"\xE2\x84\xAAi\xC5\xBFs"));

        // Verify Darwin `getattrlistbulk` 4-byte-packed entry parsing (including unaligned i64 size).
        let mut buf = Vec::new();
        // Entry 1: regular file "a.rs\0" with 4-byte-aligned (non-8-byte-aligned) off_t = 42 at +36.
        let file_name = b"a.rs\0";
        let file_entry_len: u32 = 44 + 8; // 52 bytes (padded to 4-byte boundary)
        buf.extend_from_slice(&file_entry_len.to_ne_bytes());
        buf.extend_from_slice(
            &(DARWIN_ATTR_CMN_NAME | DARWIN_ATTR_CMN_OBJTYPE).to_ne_bytes(),
        );
        buf.extend_from_slice(&0u32.to_ne_bytes()); // volattr
        buf.extend_from_slice(&0u32.to_ne_bytes()); // dirattr
        buf.extend_from_slice(&DARWIN_ATTR_FILE_DATALENGTH.to_ne_bytes()); // fileattr
        buf.extend_from_slice(&0u32.to_ne_bytes()); // forkattr
        // attrreference_t at offset 24 pointing to offset 44 => relative offset +20
        buf.extend_from_slice(&20i32.to_ne_bytes());
        buf.extend_from_slice(&(file_name.len() as u32).to_ne_bytes());
        buf.extend_from_slice(&DARWIN_VREG.to_ne_bytes()); // offset 32
        buf.extend_from_slice(&42i64.to_ne_bytes()); // offset 36 (mod 8 == 4!)
        buf.extend_from_slice(file_name); // offset 44..49
        buf.extend_from_slice(&[0u8; 3]); // pad to 52

        // Entry 2: directory "sub\0" with NO ATTR_FILE_DATALENGTH bit set.
        let dir_name = b"sub\0";
        let dir_entry_len: u32 = 36 + 4;
        buf.extend_from_slice(&dir_entry_len.to_ne_bytes());
        buf.extend_from_slice(
            &(DARWIN_ATTR_CMN_NAME | DARWIN_ATTR_CMN_OBJTYPE).to_ne_bytes(),
        );
        buf.extend_from_slice(&0u32.to_ne_bytes());
        buf.extend_from_slice(&0u32.to_ne_bytes());
        buf.extend_from_slice(&0u32.to_ne_bytes());
        buf.extend_from_slice(&0u32.to_ne_bytes());
        buf.extend_from_slice(&12i32.to_ne_bytes()); // 24 + 12 = 36
        buf.extend_from_slice(&(dir_name.len() as u32).to_ne_bytes());
        buf.extend_from_slice(&DARWIN_VDIR.to_ne_bytes());
        buf.extend_from_slice(dir_name);

        let e1 = parse_getattrlistbulk_entry(&buf, 0).unwrap();
        assert_eq!(e1.name, b"a.rs");
        assert_eq!(e1.name_with_nul, b"a.rs\0");
        assert_eq!(e1.obj_type, DARWIN_VREG);
        assert_eq!(e1.file_size, Some(42));
        assert_eq!(e1.next_offset, 52);

        let e2 = parse_getattrlistbulk_entry(&buf, e1.next_offset).unwrap();
        assert_eq!(e2.name, b"sub");
        assert_eq!(e2.obj_type, DARWIN_VDIR);
        assert_eq!(e2.file_size, None);
        assert_eq!(e2.next_offset, buf.len());

        // Malformed entry length returns None safely.
        assert!(parse_getattrlistbulk_entry(&[0u8; 24], 0).is_none());

        // Non-ASCII 3-byte UTF-8 exact literal ("日本語": 9 UTF-8 bytes vs 8-byte UTF-16 LE + BOM)
        // must not skip matching UTF-16 files via `min_match_bytes()`.
        let q_cjk = SearchQuery {
            query: "日本語".to_string(),
            match_case: true,
            use_gitignore: false,
            ..Default::default()
        };
        let pf_cjk = LiteralPrefilter::from_query(&q_cjk, false);
        assert_eq!(pf_cjk.min_match_bytes(), 8);

        let tmp = tempfile::tempdir().unwrap();
        let mut cjk_utf16 = vec![0xFFu8, 0xFEu8];
        for unit in "日本語".encode_utf16() {
            cjk_utf16.extend_from_slice(&unit.to_le_bytes());
        }
        assert_eq!(cjk_utf16.len(), 8);
        fs::write(tmp.path().join("cjk_utf16.txt"), &cjk_utf16).unwrap();
        let folders = vec![WorkspaceFolder::new(tmp.path().to_path_buf(), None, 0)];
        let res_fast = try_search_text(&folders, &q_cjk).unwrap();
        assert_eq!(res_fast.total_matches, 1);
        let q_cjk_gi = SearchQuery {
            use_gitignore: true,
            ..q_cjk
        };
        let res_gi = try_search_text(&folders, &q_cjk_gi).unwrap();
        assert_eq!(res_gi.total_matches, 1);

        // Windows reparse-point classification skips symlinks/mount points only, not cloud/dedup.
        assert!(is_windows_symlink_or_mount_reparse(
            WIN_FILE_ATTRIBUTE_REPARSE_POINT,
            WIN_IO_REPARSE_TAG_SYMLINK
        ));
        assert!(is_windows_symlink_or_mount_reparse(
            WIN_FILE_ATTRIBUTE_REPARSE_POINT,
            WIN_IO_REPARSE_TAG_MOUNT_POINT
        ));
        assert!(!is_windows_symlink_or_mount_reparse(
            WIN_FILE_ATTRIBUTE_REPARSE_POINT,
            0x9000_001A // IO_REPARSE_TAG_CLOUD (OneDrive Files On-Demand)
        ));
        assert!(!is_windows_symlink_or_mount_reparse(
            WIN_FILE_ATTRIBUTE_REPARSE_POINT,
            0x8000_0013 // IO_REPARSE_TAG_DEDUP
        ));
        assert!(!is_windows_symlink_or_mount_reparse(
            0,
            WIN_IO_REPARSE_TAG_SYMLINK
        ));
    }
}
